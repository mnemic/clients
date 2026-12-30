// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
import static org.junit.jupiter.api.Assertions.assertNotEquals;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTimeoutPreemptively;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.internal.protocol.ConnectRequest;
import io.mnemic.client.internal.protocol.Frames;
import io.mnemic.client.testing.FakeEngine;
import io.mnemic.client.testing.FakeServer;
import io.mnemic.client.testing.Kit;
import java.io.IOException;
import java.time.Duration;
import java.util.Collections;
import java.util.List;
import java.util.Map;
import java.util.UUID;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicReference;
import java.util.function.BiConsumer;
import java.util.function.Consumer;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.CsvSource;
import org.junit.jupiter.params.provider.ValueSource;

/**
 * What a connection asks its server for and gives it: session parameters from the URL and the options, the features whose
 * answers it reads, and what it makes of those answers.
 */
class SessionFeaturesTest {
    private static ConnectionOptions options(Consumer<ConnectionOptions.Builder> with) {
        ConnectionOptions.Builder builder = ConnectionOptions.builder();
        with.accept(builder);
        return builder.build();
    }

    // Session parameters at connect

    @Test
    void sessionParametersOfTheUrlAndTheOptionsGoTogetherInTheOrderOfTheirNames() throws Exception {
        ConnectionOptions options = options(
                with -> with.sessionParameter("Slow_Query_Threshold", "250ms").optionalSessionParameter("kit.p", "x"));
        try (FakeServer server = new FakeServer(new FakeEngine());
                Connection connection = Mnemic.connect(
                        server.url("kit") + "?set.slow_query_threshold=250ms&set.a=1",
                        options.toBuilder().build())) {
            assertTrue(connection.isOpen());
            ConnectRequest expected = new ConnectRequest(
                    "kit",
                    "app",
                    "s3cret",
                    List.of(
                            new SessionParameter("a", "1", false),
                            new SessionParameter("kit.p", "x", true),
                            new SessionParameter("Slow_Query_Threshold", "250ms", false)));
            assertEquals(
                    Kit.hex(Frames.connect(1, expected)),
                    Kit.hex(server.next(Frames.CONNECT_WITH_SESSION_PARAMETERS).body()));
        }
    }

    @Test
    void sessionParametersNoServerTakesAreRefusedBeforeASocketOpens() throws Exception {
        Map<String, Consumer<ConnectionOptions.Builder>> refused = Map.of(
                "another value than the URL's",
                with -> with.sessionParameter("SLOW_QUERY_THRESHOLD", "1s"),
                "the URL's value as optional",
                with -> with.optionalSessionParameter("slow_query_threshold", "250ms"),
                "a name twice",
                with -> with.sessionParameter("a", "1").sessionParameter("A", "1"),
                "more than fits the Connect",
                with -> List.of("b", "c", "d", "e").forEach(name -> with.sessionParameter(name, "v".repeat(4096))));
        try (FakeServer server = new FakeServer(new FakeEngine())) {
            String url = server.url("kit") + "?set.slow_query_threshold=250ms";
            refused.forEach((what, with) -> {
                assertThrows(IllegalArgumentException.class, () -> Mnemic.connect(url, options(with)), what);
                assertThrows(
                        IllegalArgumentException.class,
                        () -> ConnectionPool.open(
                                url,
                                PoolOptions.builder().connection(options(with)).build()),
                        what);
            });
            assertEquals(0, server.sessionsAccepted());
        }
    }

    // The features a connection asks for

    @Test
    void aConnectionAsksForEveryFeatureItReadsAndForNoneWhereAServerOfTheFirstReleasesRefusesThem() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine())) {
            server.refuseFeatures = true;
            try (Connection connection = Mnemic.connect(server.url("kit"))) {
                assertEquals(1, connection.execute("INSERT").affectedCount());
                ConnectRequest asking = new ConnectRequest("kit", "app", "s3cret", List.of());
                ConnectRequest plain = new ConnectRequest("kit", "app", "s3cret", 0, List.of());
                assertEquals(
                        List.of(Kit.hex(Frames.connect(1, asking)), Kit.hex(Frames.connect(2, plain))),
                        server.readSoFar(Frames.CONNECT).stream()
                                .map(frame -> Kit.hex(frame.body()))
                                .toList());
            }
        }
    }

    @ParameterizedTest
    @ValueSource(strings = {"Transient STATEMENT_DRAINED", "Transient CATALOG_PUBLICATION_RETRY", "END", "TERMINATE"})
    void whatStopsACancelledStatementWithoutAnOutcomeIsItsCancellation(String answer) throws Exception {
        FakeEngine engine = new FakeEngine();
        engine.cancelAnswer = answer;
        Statement hang = Statement.of("HANG");
        RequestOptions soon =
                RequestOptions.builder().timeout(Duration.ofMillis(50)).build();
        try (FakeServer server = new FakeServer(engine)) {
            for (BiConsumer<Connection, Statement> run : List.<BiConsumer<Connection, Statement>>of(
                    (connection, statement) -> connection.execute(statement, soon),
                    (connection, statement) -> connection.query(statement, soon).close())) {
                try (Connection connection = Mnemic.connect(server.url("kit"))) {
                    RequestTimeoutException cancelled =
                            assertThrows(RequestTimeoutException.class, () -> run.accept(connection, hang));
                    assertTrue(cancelled.serverError().isPresent());
                }
            }
        }
    }

    @Test
    void aSessionAPluginEndedNamesItsReasonForTheStatementItMetAndEveryLaterOne() throws Exception {
        FakeEngine engine = new FakeEngine();
        engine.script = SessionFeaturesTest::endSession;
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(server.url("kit"))) {
            for (int met = 0; met < 2; met++) {
                SessionEndedException ended =
                        assertThrows(SessionEndedException.class, () -> connection.execute("INSERT"));
                assertEquals("MAINTENANCE", ended.reason());
                assertEquals(ErrorClass.TRANSIENT, ended.errorClass());
                assertEquals("SESSION_ENDED", ended.code());
                assertTrue(ended.isRetryable());
            }
            assertFalse(connection.isOpen());
            assertEquals(1, engine.statements.size());
        }
    }

    @ParameterizedTest
    @ValueSource(strings = {"INSERT", "COMMIT", "BEGIN TRANSACTION"})
    void aTransactionRunsAgainOnANewConnectionWhereASessionAPluginEndedMetIt(String met) throws Exception {
        FakeEngine engine = new FakeEngine();
        engine.script = (session, request, mql) ->
                session.number() == 1 && mql.equals(met) && endSession(session, request, mql);
        AtomicInteger runs = new AtomicInteger();
        try (FakeServer server = new FakeServer(engine);
                ConnectionPool pool = ConnectionPool.open(server.url("kit"))) {
            pool.runTransaction(transaction -> {
                runs.incrementAndGet();
                return transaction.execute("INSERT");
            });
            assertEquals(met.startsWith("BEGIN") ? 1 : 2, runs.get());
            assertEquals(2, server.sessionsAccepted());
            assertEquals("COMMIT", engine.statements.getLast());
            assertEquals(met.equals("COMMIT") ? 2 : 1, Collections.frequency(engine.statements, "COMMIT"));
        }
    }

    // Statement answers

    /** Options whose handler records each answer it is told of, as text, and then fails. */
    private static ConnectionOptions recording(List<String> seen) {
        return options(with -> with.onStatementAnswered(answer -> {
            seen.add(answer.mql() + " " + answer.succeeded() + " " + answer.annotations());
            throw new IllegalStateException("The handler failed.");
        }));
    }

    /** Throws anything, as a language without checked exceptions does. */
    @SuppressWarnings("unchecked")
    private static <T extends Throwable> void sneak(Throwable thrown) throws T {
        throw (T) thrown;
    }

    @Test
    void aHandlerThatThrowsAnythingEndsNoReadingAndLosesNoAnswer() throws Exception {
        for (Throwable thrown : List.of(new AssertionError("no"), new IOException("no"), new StackOverflowError())) {
            FakeEngine engine = new FakeEngine();
            ConnectionOptions options = options(
                    with -> with.onStatementAnswered(answer -> SessionFeaturesTest.<RuntimeException>sneak(thrown)));
            try (FakeServer server = new FakeServer(engine);
                    Connection connection = Mnemic.connect(server.url("kit"), options)) {
                assertTimeoutPreemptively(Duration.ofSeconds(10), () -> {
                    connection.execute("INSERT 1");
                    connection.execute("INSERT 2");
                    connection.runTransaction(transaction -> transaction.execute("INSERT 3"));
                });
            }
        }
    }

    @Test
    void aHandlerThatBlocksOrUsesItsConnectionHoldsNoCallerPastItsTimeout() throws Exception {
        for (boolean blocks : new boolean[] {false, true}) {
            FakeEngine engine = new FakeEngine();
            AtomicReference<Connection> opened = new AtomicReference<>();
            List<Throwable> refused = new CopyOnWriteArrayList<>();
            CountDownLatch release = new CountDownLatch(1);
            ConnectionOptions options = options(with -> with.cancellationGrace(Duration.ofMillis(500))
                    .onStatementAnswered(answer -> {
                        if (!answer.mql().equals("INSERT 1")) {
                            return;
                        }
                        if (blocks) {
                            awaitUnchecked(release);
                            return;
                        }
                        try {
                            opened.get().execute("INSERT 2");
                        } catch (IllegalStateException failure) {
                            refused.add(failure);
                        }
                    }));
            try (FakeServer server = new FakeServer(engine);
                    Connection connection = Mnemic.connect(server.url("kit"), options)) {
                opened.set(connection);
                RequestOptions limited =
                        RequestOptions.builder().timeout(Duration.ofMillis(300)).build();
                assertTimeoutPreemptively(
                        Duration.ofSeconds(10), () -> connection.execute(Statement.of("INSERT 1"), limited));
                release.countDown();
                connection.execute("INSERT 3");
                assertEquals(blocks ? 0 : 1, refused.size());
                assertFalse(engine.statements.contains("INSERT 2"));
            }
        }
    }

    private static void awaitUnchecked(CountDownLatch latch) {
        try {
            latch.await();
        } catch (InterruptedException interrupted) {
            throw new IllegalStateException(interrupted);
        }
    }

    @Test
    void aStatementsAnswerReachesTheApplicationWithItsValuesBeforeItsCallerSeesItEnd() throws Exception {
        List<String> seen = new CopyOnWriteArrayList<>();
        FakeEngine engine = new FakeEngine();
        engine.script = (session, request, mql) -> {
            long id = request.requestId();
            switch (mql) {
                case "FROM [A].[B]" ->
                    session.send(
                            FakeServer.schema(id), FakeServer.annotated(id, "rows"), FakeServer.resultEnd(id, false));
                case "INSERT 2" ->
                    session.send(
                            FakeServer.annotated(id, "refused"),
                            FakeServer.error(id, ErrorClass.USER, "UNIQUE_VIOLATION"));
                default -> {
                    return false;
                }
            }
            return true;
        };
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(server.url("kit"), recording(seen))) {
            connection.execute("FROM [A].[B]");
            assertEquals(List.of("FROM [A].[B] true {kit.note=rows}"), seen);
            connection.execute("INSERT 1");
            assertEquals("INSERT 1 true {}", seen.getLast());
            assertThrows(ServerException.class, () -> connection.execute("INSERT 2"));
            assertEquals("INSERT 2 false {kit.note=refused}", seen.getLast());
        }
    }

    @Test
    void everyStatementTheClientSendsIsToldOnceAndNeverAResetOneNeverSentOrOneNeverAnswered() throws Exception {
        List<String> seen = new CopyOnWriteArrayList<>();
        try (FakeServer server = new FakeServer(new FakeEngine());
                Connection connection = Mnemic.connect(server.url("kit"), recording(seen))) {
            connection.runTransaction(transaction -> transaction.execute("INSERT"));
            assertThrows(
                    BatchException.class,
                    () -> connection.batch(List.of(Statement.of("UPDATE"), Statement.of("FAIL User X"))));
            connection.subscribe("SUBSCRIBE TO [A].[B]").close();
            connection.reset();
            CancelHandle cancelled = new CancelHandle();
            cancelled.cancel();
            assertThrows(
                    CancelledException.class,
                    () -> connection.execute(
                            Statement.of("NEVER"),
                            RequestOptions.builder().cancelHandle(cancelled).build()));
            assertThrows(ConnectionException.class, () -> connection.execute("DROP"));
            assertThrows(ConnectionException.class, () -> connection.execute("AFTER"));
            assertEquals(
                    List.of(
                            "BEGIN TRANSACTION true {}",
                            "INSERT true {}",
                            "COMMIT true {}",
                            "BEGIN TRANSACTION true {}",
                            "UPDATE true {}",
                            "FAIL User X false {}",
                            "ROLLBACK true {}",
                            "SUBSCRIBE TO [A].[B] true {}",
                            "UNSUBSCRIBE @id true {}"),
                    seen);
        }
    }

    // A commit whose outcome the client cannot know

    private static final UUID TX_ID = UUID.fromString("0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13");

    private static ConnectionOptions asking() {
        return options(with -> with.reportUnknownCommitOutcomes(true));
    }

    /** The flags of each statement the server read. */
    private static List<Integer> flags(FakeServer server) {
        return server.readSoFar(Frames.EXECUTE_MQL).stream()
                .map(FakeServer.Received::flags)
                .toList();
    }

    /** Requires a failure to be the unknown outcome of a transaction's commit, and never one to retry. */
    private static TransactionOutcomeUnknownException unknown(
            Throwable failure, UUID txId, ErrorClass errorClass, String code) {
        TransactionOutcomeUnknownException unknown =
                assertInstanceOf(TransactionOutcomeUnknownException.class, failure);
        assertEquals(txId, unknown.transactionId());
        assertEquals(errorClass, unknown.errorClass());
        assertEquals(code, unknown.code());
        assertFalse(unknown.isRetryable());
        assertFalse(RetryPolicy.DEFAULT.retries(unknown));
        return unknown;
    }

    private static boolean drop(FakeServer.Session session, FakeServer.Received request, String mql) {
        session.endStream();
        return true;
    }

    @Test
    void everyRequestAsksForItsCommitsOutcomeAndAStatementOnItsOwnNamesItsTransaction() throws Exception {
        FakeEngine engine = new FakeEngine();
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(server.url("kit"), asking())) {
            CancelHandle first = new CancelHandle();
            Thread hanging = Thread.ofVirtual()
                    .start(() -> assertThrows(
                            CancelledException.class,
                            () -> connection.execute(
                                    Statement.of("HANG"),
                                    RequestOptions.builder().cancelHandle(first).build())));
            while (engine.statements.isEmpty()) {
                Thread.sleep(1);
            }
            // The second is behind an unanswered request, which could change what the session holds.
            Thread behind = Thread.ofVirtual().start(() -> connection.execute("INSERT 2"));
            while (server.readSoFar(Frames.EXECUTE_MQL).size() < 2) {
                Thread.sleep(1);
            }
            first.cancel();
            hanging.join();
            behind.join();
            connection.execute(
                    Statement.of("INSERT 3"),
                    RequestOptions.builder().includeTotalCount().build());
            connection.execute(
                    Statement.of("INSERT 4"),
                    RequestOptions.builder().transactionId(TX_ID).build());
            connection.runTransaction(transaction -> transaction.execute("INSERT 5"));
            connection.batch(List.of(Statement.of("INSERT 6")));
            List<FakeServer.Received> read = server.readSoFar(Frames.EXECUTE_MQL);
            assertEquals(
                    List.of(0x18, 0x08, 0x19, 0x18, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08), flags(server), "the flags");
            assertEquals(TX_ID, read.get(3).txId());
            assertNotEquals(read.get(0).txId(), read.get(2).txId());
            // A joined transaction and a migration hold the session as a transaction does; a setting does not.
            for (int state : new int[] {0x02, 0x04, 0x08}) {
                engine.extraState = state;
                connection.execute("INSERT 7");
                connection.execute("INSERT 8");
                engine.extraState = 0;
                connection.execute("INSERT 9");
            }
            assertEquals(
                    List.of(0x18, 0x08, 0x08, 0x18, 0x08, 0x08, 0x18, 0x18, 0x18),
                    flags(server).subList(10, 19));
        }
    }

    @Test
    void aConnectionThatDoesNotAskSetsNoFlagAndReportsItsOwnFailure() throws Exception {
        FakeEngine engine = new FakeEngine();
        engine.script = SessionFeaturesTest::drop;
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(server.url("kit"))) {
            ConnectionException lost = assertThrows(ConnectionException.class, () -> connection.execute("INSERT"));
            assertEquals(RequestOutcome.UNKNOWN, lost.outcome());
            assertEquals(List.of(0), flags(server));
        }
    }

    @Test
    void aStatementOnItsOwnWrittenAndNeverAnsweredIsOfUnknownOutcome() throws Exception {
        for (Consumer<Connection> send : List.<Consumer<Connection>>of(
                connection -> connection.execute("INSERT"),
                connection -> connection.query("INSERT").close())) {
            FakeEngine engine = new FakeEngine();
            engine.script = SessionFeaturesTest::drop;
            try (FakeServer server = new FakeServer(engine);
                    Connection connection = Mnemic.connect(server.url("kit"), asking())) {
                MnemicException failure = assertThrows(MnemicException.class, () -> send.accept(connection));
                UUID named = server.next(Frames.EXECUTE_MQL).txId();
                assertInstanceOf(
                        ConnectionException.class,
                        unknown(failure, named, ErrorClass.CANCELLATION, "COMMIT_OUTCOME_UNKNOWN")
                                .getCause());
            }
        }
    }

    @Test
    void aCancelledStatementNeverAnsweredIsOfUnknownOutcomeSinceACancellationSaysThatNothingTookEffect()
            throws Exception {
        ConnectionOptions options =
                asking().toBuilder().cancellationGrace(Duration.ofMillis(20)).build();
        FakeEngine engine = new FakeEngine();
        engine.script = (session, request, mql) -> true;
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(server.url("kit"), options)) {
            RequestOptions soon =
                    RequestOptions.builder().timeout(Duration.ofMillis(20)).build();
            MnemicException failure =
                    assertThrows(MnemicException.class, () -> connection.execute(Statement.of("INSERT"), soon));
            UUID named = server.next(Frames.EXECUTE_MQL).txId();
            unknown(failure, named, ErrorClass.CANCELLATION, "COMMIT_OUTCOME_UNKNOWN");
        }
    }

    @Test
    void aStatementTheSessionsEndFailedIsNeverOfUnknownOutcomeAndRowsThatBreakOffAreHoweverTheyAreRead()
            throws Exception {
        FakeEngine ends = new FakeEngine();
        ends.script = SessionFeaturesTest::endSession;
        try (FakeServer server = new FakeServer(ends);
                Connection connection = Mnemic.connect(server.url("kit"), asking())) {
            assertThrows(SessionEndedException.class, () -> connection.execute("INSERT"));
        }
        FakeEngine cut = new FakeEngine();
        cut.script = (session, request, mql) -> {
            session.send(FakeServer.schema(request.requestId()));
            session.endStream();
            return true;
        };
        try (FakeServer server = new FakeServer(cut)) {
            try (Connection connection = Mnemic.connect(server.url("kit"), asking());
                    Rows rows = connection.query("FROM [A].[B]")) {
                UUID named = server.next(Frames.EXECUTE_MQL).txId();
                TransactionOutcomeUnknownException cutOff =
                        assertThrows(TransactionOutcomeUnknownException.class, () -> rows.toList());
                assertEquals(named, cutOff.transactionId());
                assertInstanceOf(ConnectionException.class, cutOff.getCause());
            }
            try (Connection connection = Mnemic.connect(server.url("kit"), asking())) {
                assertThrows(TransactionOutcomeUnknownException.class, () -> connection.execute("FROM [A].[B]"));
            }
        }
    }

    @ParameterizedTest
    @CsvSource({"TRANSIENT, WAL_FLUSH_FAILED, false", "CANCELLATION, COMMIT_OUTCOME_UNKNOWN, true"})
    void anErrorTheServerMarkedNamesTheTransactionItLeftInDoubt(ErrorClass errorClass, String code, boolean cancel)
            throws Exception {
        FakeEngine engine = new FakeEngine();
        CancelHandle handle = new CancelHandle();
        engine.script = (session, request, mql) -> {
            if (cancel) {
                handle.cancel();
            }
            session.send(FakeServer.errorInDoubt(request.requestId(), errorClass, code, TX_ID));
            return true;
        };
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(server.url("kit"))) {
            RequestOptions options = RequestOptions.builder()
                    .reportCommitOutcome()
                    .cancelHandle(handle)
                    .build();
            MnemicException failure =
                    assertThrows(MnemicException.class, () -> connection.execute(Statement.of("INSERT"), options));
            assertNull(unknown(failure, TX_ID, errorClass, code).getCause());
        }
    }

    @Test
    void aCommitAnsweredInDoubtNamesItsTransactionAlwaysAndOneNeverAnsweredWhenAsked() throws Exception {
        FakeEngine.Script doubt = (session, request, mql) -> {
            session.send(FakeServer.error(request.requestId(), ErrorClass.CANCELLATION, "COMMIT_OUTCOME_UNKNOWN"));
            return true;
        };
        FakeEngine.Script dropped = SessionFeaturesTest::drop;
        Map<String, Consumer<Connection>> commits = Map.of(
                "a transaction",
                connection -> {
                    try (Transaction transaction = connection.begin()) {
                        transaction.commit();
                    }
                },
                "a transaction function",
                connection -> connection.runTransaction(transaction -> transaction.execute("INSERT")),
                "a batch",
                connection -> connection.batch(List.of(Statement.of("INSERT"))));
        for (Map.Entry<String, Consumer<Connection>> each : commits.entrySet()) {
            for (boolean asks : new boolean[] {false, true}) {
                for (boolean answered : new boolean[] {false, true}) {
                    FakeEngine.Script answer = answered ? doubt : dropped;
                    FakeEngine engine = new FakeEngine();
                    engine.script =
                            (session, request, mql) -> mql.equals("COMMIT") && answer.answer(session, request, mql);
                    try (FakeServer server = new FakeServer(engine);
                            Connection connection =
                                    Mnemic.connect(server.url("kit"), asks ? asking() : ConnectionOptions.defaults())) {
                        RuntimeException failure = assertThrows(
                                RuntimeException.class, () -> each.getValue().accept(connection), each.getKey());
                        if (asks || answered) {
                            Throwable cause = unknown(
                                            failure, engine.begun, ErrorClass.CANCELLATION, "COMMIT_OUTCOME_UNKNOWN")
                                    .getCause();
                            assertEquals(answered, cause == null, each.getKey());
                        } else {
                            assertFalse(failure instanceof TransactionOutcomeUnknownException, each.getKey());
                        }
                        assertEquals(1, Collections.frequency(engine.statements, "COMMIT"), each.getKey());
                    }
                }
            }
        }
    }

    /**
     * The statements of a batch may end its transaction and begin another. The last COMMIT in doubt names the one it ends, and
     * one among the statements none, since what stands behind it is not saved.
     */
    @ParameterizedTest
    @CsvSource({"1, false", "1, true", "2, false"})
    void aCommitInDoubtOfABatchWithACommitOfItsOwnNamesATransactionOnlyWhenItIsTheLast(int lost, boolean late)
            throws Exception {
        FakeEngine engine = new FakeEngine();
        AtomicInteger commits = new AtomicInteger();
        AtomicReference<UUID> ends = new AtomicReference<>(TX_ID);
        engine.script = (session, request, mql) -> {
            if (!mql.equals("COMMIT") || commits.incrementAndGet() != lost) {
                return false;
            }
            ends.set(engine.begun);
            return drop(session, request, mql);
        };
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(server.url("kit"), asking())) {
            List<Statement> batch = List.of(
                    Statement.of("INSERT 1"),
                    Statement.of("COMMIT"),
                    Statement.of("BEGIN TRANSACTION"),
                    Statement.of("INSERT 2"));
            // Lost at its own COMMIT, the rest is sent once before the connection ended and once after it did.
            RuntimeException failure = assertThrows(
                    RuntimeException.class,
                    () -> connection.batch(
                            late ? BatchTest.sentAfterTheEnd(connection, engine, "COMMIT", batch) : batch));
            if (lost == 2) {
                unknown(failure, ends.get(), ErrorClass.CANCELLATION, "COMMIT_OUTCOME_UNKNOWN");
                return;
            }
            assertInstanceOf(ConnectionException.class, failure);
            assertTrue(failure.getMessage().contains("outcome of the commit is unknown"), failure.getMessage());
            assertTrue(failure.getMessage().contains("apply it twice"), failure.getMessage());
        }
    }

    @Test
    void aBeginNeverAnsweredIsOfNoUnknownOutcomeAndItsTransactionRunsAgainOnANewConnection() throws Exception {
        FakeEngine engine = new FakeEngine();
        engine.script = (session, request, mql) -> session.number() == 1 && drop(session, request, mql);
        try (FakeServer server = new FakeServer(engine);
                ConnectionPool pool = ConnectionPool.open(
                        server.url("kit"),
                        PoolOptions.builder().connection(asking()).build())) {
            pool.runTransaction(transaction -> transaction.execute("INSERT"));
            assertEquals(List.of("BEGIN TRANSACTION", "BEGIN TRANSACTION", "INSERT", "COMMIT"), engine.statements);
        }
    }

    /** Ends the session for a plugin's reason, in place of the statement's answer, and the stream behind the notice. */
    private static boolean endSession(FakeServer.Session session, FakeServer.Received request, String mql)
            throws IOException {
        session.send(FakeServer.sessionEnded("MAINTENANCE"));
        session.endStream();
        return true;
    }
}
