// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTimeoutPreemptively;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.internal.protocol.Frames;
import io.mnemic.client.testing.FakeEngine;
import io.mnemic.client.testing.FakeServer;
import java.io.IOException;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.time.Duration;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.Future;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicReference;
import java.util.function.LongSupplier;
import org.junit.jupiter.api.Test;

/**
 * The blocking connection against a scripted server on loopback: statements and rows, every way of cancelling and the
 * committed-outcome rule, the cancellation grace, the row buffer's bound, the heartbeat, timeouts, termination, faults
 * and pipelining.
 */
class ConnectionTest {
    private static final Duration LIMIT = Duration.ofSeconds(20);

    /** A handler that answers each statement by the first word of its text. */
    private static FakeServer server(Map<Long, FakeServer.Session> sessions, FakeServer.Handler statements)
            throws IOException {
        return new FakeServer((session, opcode, body) -> {
            if (opcode == Frames.EXECUTE_MQL) {
                sessions.put(new FakeServer.Received(opcode, body).requestId(), session);
            }
            statements.handle(session, opcode, body);
        });
    }

    private static long id(byte[] body) {
        return new FakeServer.Received(0, body).requestId();
    }

    @Test
    void aQueryStreamsItsRowsAndAWriteReportsItsCount() throws IOException {
        try (FakeServer server = new FakeServer((session, opcode, body) -> {
                    long id = id(body);
                    String mql = new FakeServer.Received(opcode, body).mql();
                    if (mql.startsWith("FROM")) {
                        session.send(
                                FakeServer.schema(id),
                                FakeServer.row(id, 1, "kettle"),
                                FakeServer.row(id, 2, "teapot"),
                                FakeServer.resultEnd(id, false));
                    } else {
                        session.send(FakeServer.affected(id, 3));
                    }
                });
                Connection connection = Mnemic.connect(server.url("shop"))) {
            assertEquals("1.0.0-test", connection.serverVersion());
            assertEquals("shop", connection.database());
            try (Rows rows = connection.query("FROM [Shop].[Orders]")) {
                assertEquals(List.of("Id", "Text"), rows.columns());
                List<Row> list = rows.toList();
                assertEquals(2, list.size());
                assertEquals(2, list.get(1).get("Id", Integer.class));
                assertEquals("teapot", list.get(1).get("Text"));
                // A row read by a column's name finds the column of exactly that name, as a map looks a key up.
                Row second = list.get(1);
                for (String other : List.of("id", "ID", "text", "TEXT")) {
                    assertThrows(IllegalArgumentException.class, () -> second.get(other), other);
                    assertThrows(IllegalArgumentException.class, () -> second.get(other, Object.class), other);
                    assertThrows(IllegalArgumentException.class, () -> second.isNull(other), other);
                }
                assertFalse(rows.statementOutcome());
                assertTrue(rows.totalCount().isEmpty());
            }
            Outcome outcome = connection.execute("DELETE FROM [Shop].[Orders]");
            assertEquals(Outcome.Kind.AFFECTED, outcome.kind());
            assertEquals(3, outcome.affectedCount());
            Rows written = connection.query("UPDATE [Shop].[Orders] SET ([Qty]: 1)");
            assertEquals(3, written.outcome().orElseThrow().affectedCount());
            assertTrue(written.columns().isEmpty());
        }
    }

    /**
     * A URL whose database is empty or white space alone, framing.md's White_Space, opens a server-level connection,
     * whose database is reported empty, as {@link Connection#database} says; U+001C, which some languages' space tests
     * count, is no white space, so its database is bound and reported as it is.
     */
    @Test
    void aServerLevelConnectionReportsItsDatabaseEmpty() throws IOException {
        Map<String, String> databases = new LinkedHashMap<>();
        databases.put("", "");
        databases.put("%20%09", "");
        databases.put("%C2%A0", "");
        databases.put("%E2%80%AF", "");
        databases.put("%E3%80%80", "");
        databases.put("%1C", "\u001c");
        databases.put("shop", "shop");
        try (FakeServer server = new FakeServer(new FakeEngine())) {
            for (Map.Entry<String, String> each : databases.entrySet()) {
                try (Connection connection = Mnemic.connect(server.url(each.getKey()))) {
                    assertEquals(each.getValue(), connection.database(), each.getKey());
                }
            }
        }
    }

    @Test
    void aTimeoutCancelsAStatementThatDidNotComplete() throws Exception {
        try (FakeServer server = new FakeServer((session, opcode, body) -> {
                    if (opcode == Frames.CANCEL_REQUEST) {
                        session.send(FakeServer.cancelled(id(body)));
                    }
                });
                Connection connection = Mnemic.connect(server.url("shop"))) {
            RequestOptions options =
                    RequestOptions.builder().timeout(Duration.ofMillis(200)).build();
            RequestTimeoutException timedOut = assertTimeoutPreemptively(
                    LIMIT,
                    () -> assertThrows(
                            RequestTimeoutException.class,
                            () -> connection.execute(Statement.of("FROM [Shop].[Slow]"), options)));
            assertInstanceOf(ServerException.class, timedOut.getCause());
            assertEquals(1 + 1, server.next(Frames.CANCEL_REQUEST).requestId());
            assertTrue(connection.isOpen());
        }
    }

    @Test
    void aTimedOutWriteThatCompletedReportsItsOutcome() throws Exception {
        try (FakeServer server = new FakeServer((session, opcode, body) -> {
                    if (opcode == Frames.CANCEL_REQUEST) {
                        session.send(FakeServer.affected(id(body), 1));
                    }
                });
                Connection connection = Mnemic.connect(server.url("shop"))) {
            RequestOptions options =
                    RequestOptions.builder().timeout(Duration.ofMillis(100)).build();
            Outcome outcome = assertTimeoutPreemptively(
                    LIMIT, () -> connection.execute(Statement.of("INSERT INTO [Shop].[Orders] ([Id]: 3)"), options));
            assertEquals(1, outcome.affectedCount());
        }
    }

    @Test
    void aCancelHandleCancelsFromAnotherThread() throws Exception {
        try (FakeServer server = new FakeServer((session, opcode, body) -> {
                    if (opcode == Frames.CANCEL_REQUEST) {
                        session.send(FakeServer.cancelled(id(body)));
                    }
                });
                Connection connection = Mnemic.connect(server.url("shop"))) {
            CancelHandle handle = new CancelHandle();
            Thread.ofVirtual().start(() -> {
                try {
                    server.next(Frames.EXECUTE_MQL);
                    handle.cancel();
                } catch (InterruptedException ignored) {
                    Thread.currentThread().interrupt();
                }
            });
            RequestOptions options =
                    RequestOptions.builder().cancelHandle(handle).build();
            CancelledException cancelled = assertTimeoutPreemptively(
                    LIMIT,
                    () -> assertThrows(
                            CancelledException.class, () -> connection.execute(Statement.of("FROM [S].[T]"), options)));
            assertFalse(cancelled instanceof RequestTimeoutException);
            assertTrue(handle.isCancelled());
            // A request given a cancelled handle is never sent.
            assertThrows(CancelledException.class, () -> connection.execute(Statement.of("FROM [S].[U]"), options));
            assertTrue(connection.ping().toNanos() > 0);
            assertTrue(server.received.stream()
                    .noneMatch(frame ->
                            frame.opcode() == Frames.EXECUTE_MQL && frame.mql().contains("[U]")));
        }
    }

    @Test
    void interruptingTheWaitingThreadCancelsAndKeepsTheInterruptStatus() throws Exception {
        try (FakeServer server = new FakeServer((session, opcode, body) -> {
                    if (opcode == Frames.CANCEL_REQUEST) {
                        session.send(FakeServer.cancelled(id(body)));
                    }
                });
                Connection connection = Mnemic.connect(server.url("shop"))) {
            AtomicReference<Throwable> thrown = new AtomicReference<>();
            AtomicReference<Boolean> flag = new AtomicReference<>();
            Thread waiter = Thread.ofVirtual().start(() -> {
                try {
                    connection.execute("FROM [S].[T]");
                } catch (RuntimeException failure) {
                    thrown.set(failure);
                }
                flag.set(Thread.currentThread().isInterrupted());
            });
            server.next(Frames.EXECUTE_MQL);
            waiter.interrupt();
            assertTrue(waiter.join(LIMIT));
            assertInstanceOf(CancelledException.class, thrown.get());
            assertInstanceOf(InterruptedException.class, thrown.get().getCause());
            assertTrue(flag.get(), "the interrupt status is kept");
            server.next(Frames.CANCEL_REQUEST);
        }
    }

    @Test
    void aCancelledRequestWhoseAnswerNeverComesClosesTheConnectionAfterTheGrace() throws Exception {
        try (FakeServer server = new FakeServer((session, opcode, body) -> {});
                Connection connection = Mnemic.connect(
                        server.url("shop"),
                        ConnectionOptions.builder()
                                .cancellationGrace(Duration.ofMillis(200))
                                .build())) {
            RequestOptions options =
                    RequestOptions.builder().timeout(Duration.ofMillis(100)).build();
            ConnectionException lost = assertTimeoutPreemptively(
                    LIMIT,
                    () -> assertThrows(
                            ConnectionException.class,
                            () -> connection.execute(Statement.of("FROM [S].[T]"), options)));
            assertEquals(RequestOutcome.UNKNOWN, lost.outcome());
            assertFalse(connection.isOpen());
            assertThrows(ConnectionException.class, () -> connection.execute("FROM [S].[T]"));
        }
    }

    @Test
    void closingRowsEarlyCancelsTheRestAndTheConnectionServesOn() throws Exception {
        try (FakeServer server = new FakeServer((session, opcode, body) -> {
                    long id = id(body);
                    if (opcode == Frames.CANCEL_REQUEST) {
                        session.send(FakeServer.row(id, 3, "late"), FakeServer.cancelled(id));
                    } else if (new FakeServer.Received(opcode, body).mql().startsWith("FROM")) {
                        session.send(FakeServer.schema(id), FakeServer.row(id, 1, "a"), FakeServer.row(id, 2, "b"));
                    } else {
                        session.send(FakeServer.affected(id, 0));
                    }
                });
                Connection connection = Mnemic.connect(server.url("shop"))) {
            try (Rows rows = connection.query("FROM [S].[T]")) {
                assertEquals(1, rows.iterator().next().get("Id"));
            }
            assertEquals(2, server.next(Frames.CANCEL_REQUEST).requestId());
            assertEquals(
                    0,
                    assertTimeoutPreemptively(LIMIT, () -> connection.execute("DELETE FROM [S].[T]"))
                            .affectedCount());
        }
    }

    @Test
    void rowsAfterACancelAreTheOutcomeWhenTheStatementCompleted() throws Exception {
        for (boolean completed : new boolean[] {true, false}) {
            try (FakeServer server = new FakeServer((session, opcode, body) -> {
                        long id = id(body);
                        if (opcode == Frames.CANCEL_REQUEST) {
                            session.send(
                                    FakeServer.row(id, 2, "b"),
                                    FakeServer.row(id, 3, "c"),
                                    FakeServer.resultEnd(id, completed));
                        } else {
                            session.send(FakeServer.schema(id), FakeServer.row(id, 1, "a"));
                        }
                    });
                    Connection connection = Mnemic.connect(server.url("shop"))) {
                CancelHandle handle = new CancelHandle();
                try (Rows rows = connection.query(
                        Statement.of("INSERT INTO [S].[T] (([Id]: 1), ([Id]: 2), ([Id]: 3)) RETURNING *"),
                        RequestOptions.builder().cancelHandle(handle).build())) {
                    var iterator = rows.iterator();
                    assertEquals(1, iterator.next().get("Id"));
                    handle.cancel();
                    if (completed) {
                        assertEquals(2, iterator.next().get("Id"));
                        assertEquals(3, iterator.next().get("Id"));
                        assertFalse(iterator.hasNext());
                        assertTrue(rows.statementOutcome());
                    } else {
                        assertThrows(CancelledException.class, iterator::hasNext);
                    }
                }
            }
        }
    }

    @Test
    void theReaderStopsWhileARowBufferIsFull() throws Exception {
        String text = "x".repeat(1000);
        int count = 3000;
        try (FakeServer server = new FakeServer((session, opcode, body) -> {
                    long id = id(body);
                    List<byte[]> frames = new ArrayList<>();
                    frames.add(FakeServer.schema(id));
                    for (int index = 0; index < count; index++) {
                        frames.add(FakeServer.row(id, index, text));
                    }
                    frames.add(FakeServer.resultEnd(id, false));
                    session.send(frames.toArray(byte[][]::new));
                });
                Connection connection = Mnemic.connect(
                        server.url("shop"),
                        ConnectionOptions.builder().rowBuffer(10, 1 << 20).build());
                Rows rows = connection.query("FROM [S].[T]")) {
            int read = 0;
            for (Row row : rows) {
                assertEquals(read++, row.get("Id"));
                if (read % 500 == 0) {
                    Thread.sleep(5);
                }
            }
            assertEquals(count, read);
            int held = ((WireConnection) connection).maxBufferedRows();
            // One read of 64 KiB holds at most 64 rows of a kilobyte beside the 10 the buffer holds.
            assertTrue(held <= 10 + 66, () -> "the connection held " + held + " rows");
        }
    }

    @Test
    void theHeartbeatPingsAnIdleConnection() throws Exception {
        try (FakeServer server = new FakeServer((session, opcode, body) -> {});
                Connection connection = Mnemic.connect(
                        server.url("shop"),
                        ConnectionOptions.builder()
                                .heartbeatInterval(Duration.ofMillis(100))
                                .build())) {
            server.next(Frames.PING);
            server.next(Frames.PING);
            assertTrue(connection.isOpen());
        }
    }

    @Test
    void aPauseOfTheProcessIsNoSilenceOfTheServer() throws Exception {
        try (FakeServer server = new FakeServer((session, opcode, body) -> {})) {
            server.answerPings = false;
            try (Connection connection = Mnemic.connect(server.url("shop"))) {
                AtomicInteger readings = new AtomicInteger();
                // The process stands still for a minute while the Pong comes: the probe holds the connection's lock as
                // it
                // reads the clock, so the reader cannot have handed the Pong over yet.
                LongSupplier clock = () -> {
                    if (readings.incrementAndGet() == 3) {
                        try {
                            FakeServer.Received ping = server.next(Frames.PING);
                            server.sessions().getFirst().send(Frames.frame(Frames.PONG, ping.body()));
                        } catch (IOException | InterruptedException failure) {
                            throw new AssertionError(failure);
                        }
                    }
                    return System.nanoTime() + (readings.get() < 3 ? 0 : TimeUnit.MINUTES.toNanos(1));
                };
                assertTrue(((WireConnection) connection).probe(Duration.ofMillis(500), clock) >= 0);
                assertTrue(connection.isOpen());
            }
        }
    }

    /** The time of a Ping that already waits becomes the shorter one from now on, and no second Ping is sent. */
    @Test
    void aPingThatWaitsCanBeGivenLessTime() throws Exception {
        try (FakeServer server = new FakeServer((session, opcode, body) -> {});
                Connection connection = Mnemic.connect(server.url("kit"))) {
            server.answerPings = false;
            WireConnection wire = (WireConnection) connection;
            assertFalse(wire.hurry(Duration.ofMillis(100)), "nothing waits yet");
            long began = System.nanoTime();
            CompletableFuture<Long> probe = CompletableFuture.supplyAsync(() -> wire.probe(Duration.ofMinutes(1)));
            server.next(Frames.PING);
            assertTrue(wire.hurry(Duration.ofMillis(100)));
            assertEquals(-1, probe.get(20, TimeUnit.SECONDS));
            assertTrue(System.nanoTime() - began >= TimeUnit.MILLISECONDS.toNanos(100));
            assertEquals(List.of(), server.readSoFar(Frames.PING), "no second Ping");
        }
    }

    @Test
    void rowsHeldAfterACancelPastTheirBoundCloseTheConnectionWithAnUnknownOutcome() throws Exception {
        try (FakeServer server = new FakeServer((session, opcode, body) -> {
                    long id = id(body);
                    if (opcode == Frames.CANCEL_REQUEST) {
                        byte[][] rows = new byte[200][];
                        for (int index = 0; index < rows.length; index++) {
                            rows[index] = FakeServer.row(id, 10 + index, "a row held after the cancel " + index);
                        }
                        session.send(rows);
                        session.send(FakeServer.resultEnd(id, true));
                    } else {
                        session.send(FakeServer.schema(id), FakeServer.row(id, 1, "a"));
                    }
                });
                Connection connection = Mnemic.connect(
                        server.url("shop"),
                        ConnectionOptions.builder().cancelledRowLimit(1024).build())) {
            CancelHandle handle = new CancelHandle();
            try (Rows rows = connection.query(
                    Statement.of("INSERT INTO [S].[T] ([Id]: 1) RETURNING *"),
                    RequestOptions.builder().cancelHandle(handle).build())) {
                var iterator = rows.iterator();
                assertEquals(1, iterator.next().get("Id"));
                handle.cancel();
                ConnectionException closed = assertThrows(ConnectionException.class, iterator::hasNext);
                assertEquals(RequestOutcome.UNKNOWN, closed.outcome());
            }
            assertFalse(connection.isOpen(), "the rows passed their bound, so the connection closed");
        }
    }

    @Test
    void rowsReceivedBeforeTheCancelAndNotYetReadCountTowardTheBound() throws Exception {
        try (FakeServer server = new FakeServer((session, opcode, body) -> {
                    long id = id(body);
                    if (opcode == Frames.CANCEL_REQUEST) {
                        session.send(FakeServer.row(id, 99, "the row after the cancel"));
                        session.send(FakeServer.resultEnd(id, true));
                    } else {
                        byte[][] frames = new byte[51][];
                        frames[0] = FakeServer.schema(id);
                        for (int index = 1; index < frames.length; index++) {
                            frames[index] = FakeServer.row(id, index, "a row the application has not read " + index);
                        }
                        session.send(frames);
                    }
                });
                Connection connection = Mnemic.connect(
                        server.url("shop"),
                        ConnectionOptions.builder().cancelledRowLimit(1024).build())) {
            CancelHandle handle = new CancelHandle();
            try (Rows rows = connection.query(
                    Statement.of("INSERT INTO [S].[T] ([Id]: 1) RETURNING *"),
                    RequestOptions.builder().cancelHandle(handle).build())) {
                var iterator = rows.iterator();
                assertEquals(1, iterator.next().get("Id"));
                long deadline = System.nanoTime() + LIMIT.toNanos();
                while (((WireConnection) connection).maxBufferedRows() < 49 && System.nanoTime() < deadline) {
                    Thread.sleep(5);
                }
                handle.cancel();
                ConnectionException closed = assertTimeoutPreemptively(
                        LIMIT,
                        () -> assertThrows(ConnectionException.class, () -> {
                            while (iterator.hasNext()) {
                                iterator.next();
                            }
                        }));
                assertEquals(RequestOutcome.UNKNOWN, closed.outcome());
            }
            assertFalse(connection.isOpen(), "the undelivered rows passed the bound, so the connection closed");
        }
    }

    @Test
    void theDefaultsAreTheConventionsOwn() {
        ConnectionOptions connection = ConnectionOptions.defaults();
        assertEquals(Duration.ofSeconds(5), connection.connectTimeout());
        assertEquals(Duration.ofSeconds(10), connection.handshakeTimeout());
        assertEquals(Duration.ofSeconds(30), connection.connectAnswerTimeout());
        ConnectionOptions custom = ConnectionOptions.builder()
                .connectTimeout(Duration.ofSeconds(1))
                .handshakeTimeout(Duration.ofSeconds(2))
                .connectAnswerTimeout(Duration.ofSeconds(3))
                .cancelledRowLimit(4)
                .build()
                .toBuilder()
                .build();
        assertEquals(
                List.of(Duration.ofSeconds(1), Duration.ofSeconds(2), Duration.ofSeconds(3)),
                List.of(custom.connectTimeout(), custom.handshakeTimeout(), custom.connectAnswerTimeout()),
                "toBuilder keeps every option");
        assertEquals(4, custom.cancelledRowLimit());
        assertEquals(Duration.ofSeconds(20), connection.heartbeatInterval());
        assertEquals(Duration.ofSeconds(5), connection.cancellationGrace());
        assertEquals(1024 * 1024, connection.cancelledRowLimit());
        assertEquals(1024, connection.notificationBuffer());
        PoolOptions pool = PoolOptions.defaults();
        assertEquals(16, pool.maxSize());
        assertEquals(Duration.ofMinutes(5), pool.idleTimeout());
        assertEquals(Duration.ofSeconds(60), pool.evictionInterval());
        assertEquals(Duration.ofSeconds(10), pool.acquireTimeout());
        assertEquals(Duration.ofMillis(500), pool.healthCheckBypass());
        assertEquals(Duration.ofSeconds(2), pool.healthCheckTimeout());
        assertEquals(Duration.ofSeconds(5), pool.resetTimeout());
        assertEquals(
                new RetryPolicy(5, Duration.ofMillis(20), Duration.ofSeconds(1), RetryPolicy.DEFAULT.errorClasses()),
                RetryPolicy.DEFAULT);
    }

    @Test
    void aConnectNobodyAnswersTimesOutWithAnUnknownOutcome() throws Exception {
        try (FakeServer server = new FakeServer((session, opcode, body) -> {})) {
            server.answerConnect = false;
            ConnectionOptions options = ConnectionOptions.builder()
                    .connectAnswerTimeout(Duration.ofMillis(300))
                    .build();
            ConnectionException timedOut = assertTimeoutPreemptively(
                    LIMIT,
                    () -> assertThrows(ConnectionException.class, () -> Mnemic.connect(server.url("shop"), options)));
            assertEquals(RequestOutcome.UNKNOWN, timedOut.outcome());
            assertTrue(
                    timedOut.getMessage().contains("PT0.3S"), "the Connect answer has a bound of its own: " + timedOut);
        }
    }

    @Test
    void resolvingTheHostCountsTowardTheConnectTimeout() {
        ConnectionOptions options = ConnectionOptions.builder()
                .connectTimeout(Duration.ofMillis(300))
                .build();
        long started = System.nanoTime();
        ConnectionException timedOut = assertTimeoutPreemptively(
                LIMIT,
                () -> assertThrows(
                        ConnectionException.class,
                        () -> Mnemic.connect("tcp://a:b@" + TestResolver.slow() + ":5150/shop", options)));
        assertTrue(
                Duration.ofNanos(System.nanoTime() - started).compareTo(TestResolver.SLOW) < 0,
                "the connect timeout bounds resolving the name");
        assertEquals(RequestOutcome.NOT_SENT, timedOut.outcome());
        boolean timeout = false;
        for (Throwable each = timedOut; each != null; each = each.getCause()) {
            timeout |= each instanceof java.net.SocketTimeoutException;
        }
        assertTrue(timeout, "a timeout is among the causes: " + timedOut);
    }

    @Test
    void aPortNobodyListensOnFailsTheConnectAsNotSent() throws Exception {
        ServerSocket closed = new ServerSocket(0, 1, InetAddress.getLoopbackAddress());
        int port = closed.getLocalPort();
        closed.close();
        ConnectionException refused =
                assertThrows(ConnectionException.class, () -> Mnemic.connect("tcp://a:b@127.0.0.1:" + port + "/shop"));
        assertEquals(RequestOutcome.NOT_SENT, refused.outcome());
    }

    @Test
    void sessionTerminatedFailsTheRequestAndEveryLaterOne() throws Exception {
        try (FakeServer server = new FakeServer((session, opcode, body) -> {
                    session.send(FakeServer.sessionTerminated());
                    session.close();
                });
                Connection connection = Mnemic.connect(server.url("shop"))) {
            SessionTerminatedException terminated = assertTimeoutPreemptively(
                    LIMIT,
                    () -> assertThrows(SessionTerminatedException.class, () -> connection.execute("FROM [S].[T]")));
            assertEquals(ErrorClass.CANCELLATION, terminated.errorClass());
            assertEquals("SESSION_TERMINATED", terminated.code());
            assertThrows(SessionTerminatedException.class, () -> connection.execute("FROM [S].[T]"));
            assertFalse(connection.isOpen());
        }
    }

    @Test
    void aFrameOutOfPlaceFaultsTheConnection() throws Exception {
        try (FakeServer server = new FakeServer((session, opcode, body) -> session.send(Frames.frame(0x99, body)));
                Connection connection = Mnemic.connect(server.url("shop"))) {
            ProtocolException fault = assertTimeoutPreemptively(
                    LIMIT, () -> assertThrows(ProtocolException.class, () -> connection.execute("FROM [S].[T]")));
            assertEquals(FaultCategory.OPCODE, fault.category());
            assertEquals(RequestOutcome.UNKNOWN, fault.outcome());
            assertFalse(connection.isOpen());
        }
    }

    @Test
    void threadsSharingAConnectionPipelineTheirStatements() throws Exception {
        Map<Long, FakeServer.Session> sessions = new ConcurrentHashMap<>();
        CountDownLatch all = new CountDownLatch(8);
        try (FakeServer server = server(sessions, (session, opcode, body) -> {
                    all.countDown();
                    if (all.getCount() == 0) {
                        // Every statement was written before the first was answered: answer them in order.
                        List<Long> ids = new ArrayList<>(sessions.keySet());
                        ids.sort(null);
                        for (long id : ids) {
                            session.send(FakeServer.affected(id, id));
                        }
                    }
                });
                Connection connection = Mnemic.connect(server.url("shop"))) {
            List<Future<Outcome>> outcomes = new ArrayList<>();
            try (var executor = java.util.concurrent.Executors.newVirtualThreadPerTaskExecutor()) {
                for (int index = 0; index < 8; index++) {
                    outcomes.add(executor.submit(() -> connection.execute("DELETE FROM [S].[T]")));
                }
                for (Future<Outcome> outcome : outcomes) {
                    assertTrue(outcome.get(20, TimeUnit.SECONDS).affectedCount() >= 2);
                }
            }
        }
    }

    @Test
    void everyAddressAHostResolvesToIsTriedInOrder() throws Exception {
        // The test resolver gives the name an address nobody listens on first, then the server's.
        try (ServerSocket listener = new ServerSocket(0, 50, InetAddress.getByAddress(new byte[] {127, 0, 0, 1}));
                FakeServer server = new FakeServer(listener, (session, opcode, body) -> {});
                Connection connection =
                        Mnemic.connect("tcp://app:pw@" + TestResolver.TWO_ADDRESSES + ":" + server.port() + "/shop")) {
            assertTrue(connection.ping().toNanos() > 0);
            assertEquals(2, InetAddress.getAllByName(TestResolver.TWO_ADDRESSES).length);
        }
    }

    @Test
    void aRequestNotWrittenYetIsWithdrawnWhenCancelled() throws Exception {
        try (FakeServer server = new FakeServer((session, opcode, body) -> {})) {
            Connection connection = Mnemic.connect(server.url("shop"));
            try (var executor = java.util.concurrent.Executors.newVirtualThreadPerTaskExecutor()) {
                try {
                    List<Future<Outcome>> held = new ArrayList<>();
                    for (int index = 0; index < 64; index++) {
                        held.add(executor.submit(() -> connection.execute("FROM [S].[Held]")));
                    }
                    assertEquals(64, held.size());
                    for (int index = 0; index < 64; index++) {
                        server.next(Frames.EXECUTE_MQL);
                    }
                    CancelHandle handle = new CancelHandle();
                    Future<?> waiting = executor.submit(() -> connection.execute(
                            Statement.of("FROM [S].[Withdrawn]"),
                            RequestOptions.builder().cancelHandle(handle).build()));
                    Thread.sleep(100);
                    handle.cancel();
                    var failure = assertThrows(
                            java.util.concurrent.ExecutionException.class, () -> waiting.get(20, TimeUnit.SECONDS));
                    assertInstanceOf(CancelledException.class, failure.getCause());
                    Thread.sleep(100);
                    assertNull(server.received.stream()
                            .filter(frame -> frame.opcode() == Frames.EXECUTE_MQL)
                            .filter(frame -> frame.mql().contains("Withdrawn"))
                            .findFirst()
                            .orElse(null));
                } finally {
                    // Fails the 64 held requests, so the executor's tasks end.
                    connection.close();
                }
            }
        }
    }
}
