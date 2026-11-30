// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTimeoutPreemptively;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.internal.protocol.Frames;
import io.mnemic.client.testing.FakeEngine;
import io.mnemic.client.testing.FakeServer;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.Objects;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.Future;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.stream.Stream;
import org.jspecify.annotations.Nullable;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.Arguments;
import org.junit.jupiter.params.provider.MethodSource;

/** The pool's lease guarantees against the scripted engine, as the conventions page lists them. */
class PoolTest {
    private static final Duration LIMIT = Duration.ofSeconds(20);

    @Test
    void anIdleConnectionIsLeasedAgain() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine());
                ConnectionPool pool = Mnemic.pool(server.url("shop"))) {
            for (int round = 0; round < 3; round++) {
                try (Connection lease = pool.acquire()) {
                    assertEquals(
                            1, lease.execute("INSERT INTO [S].[T] ([Id]: 1)").affectedCount());
                }
            }
            assertEquals(1, server.sessionsAccepted());
            assertEquals(new PoolStatistics(1, 0, 0, 16), pool.statistics());
        }
    }

    @Test
    void aSessionThatReportedStateIsResetBeforeItServesAgain() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine());
                ConnectionPool pool = Mnemic.pool(server.url("shop"))) {
            try (Connection lease = pool.acquire()) {
                lease.execute("SET STATEMENT TIMEOUT '30s'");
            }
            server.next(Frames.RESET_SESSION);
            try (Connection lease = pool.acquire()) {
                assertTrue(lease.sessionState().isEmpty());
                lease.execute("INSERT INTO [S].[T] ([Id]: 1)");
            }
            assertTrue(server.readSoFar(Frames.RESET_SESSION).isEmpty(), "a clean session is not reset");
            assertEquals(1, server.sessionsAccepted());
        }
    }

    @Test
    void aFailedResetClosesTheConnectionAtOnce() throws Exception {
        FakeEngine engine = new FakeEngine();
        engine.failResets = true;
        try (FakeServer server = new FakeServer(engine);
                ConnectionPool pool = Mnemic.pool(server.url("shop"))) {
            try (Connection lease = pool.acquire()) {
                lease.execute("SET STATEMENT TIMEOUT '30s'");
            }
            assertEquals(0, pool.statistics().idle());
            try (Connection lease = pool.acquire()) {
                assertTrue(lease.isOpen());
            }
            assertEquals(2, server.sessionsAccepted());
        }
    }

    @Test
    void aConnectionGivenBackWithARequestInFlightIsClosed() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine());
                ConnectionPool pool = Mnemic.pool(
                        server.url("shop"),
                        PoolOptions.builder()
                                .connection(ConnectionOptions.builder()
                                        .rowBuffer(2, 1 << 20)
                                        .build())
                                .build())) {
            Connection lease = pool.acquire();
            // Far more rows than one read holds, through a buffer of two: the answer is still arriving.
            Rows rows = lease.query("ROWS 20000");
            rows.iterator().next();
            lease.close();
            assertEquals(0, pool.statistics().idle(), "nothing one holder sent reaches the next");
            try (Connection next = pool.acquire()) {
                assertTrue(next.isOpen());
            }
            assertEquals(2, server.sessionsAccepted());
            assertThrows(IllegalStateException.class, () -> lease.execute("FROM [S].[T]"));
        }
    }

    /**
     * A transaction begun on a lease ends with it: the pool's reset rolls it back, and once given back its statements
     * and its {@code COMMIT} are refused and its {@code ROLLBACK} sends nothing, so the next holder's session, on the
     * same connection, sees none of it.
     */
    @Test
    void aTransactionBegunOnALeaseSendsNothingOnceTheLeaseWasGivenBack() throws Exception {
        FakeEngine engine = new FakeEngine();
        try (FakeServer server = new FakeServer(engine);
                ConnectionPool pool = Mnemic.pool(
                        server.url("shop"), PoolOptions.builder().maxSize(1).build())) {
            Connection lease = pool.acquire();
            Transaction transaction = lease.begin();
            transaction.execute("INSERT INTO [S].[T] ([Id]: 1)");
            lease.close();
            try (Connection next = pool.acquire()) {
                next.execute("BEGIN TRANSACTION");
                int sent = engine.statements.size();
                assertThrows(IllegalStateException.class, () -> transaction.execute("INSERT INTO [S].[T] ([Id]: 2)"));
                assertThrows(IllegalStateException.class, () -> transaction.query("ROWS 1"));
                assertFalse(transaction.isOpen(), "a transaction whose lease was given back ended");
                assertThrows(IllegalStateException.class, transaction::commit);
                transaction.rollback();
                transaction.close();
                assertEquals(sent, engine.statements.size(), "the next holder's session saw none of it");
                assertTrue(next.sessionState().holdsTransaction(), "the next holder's transaction runs on");
                next.execute("ROLLBACK");
            }
            assertEquals(1, server.sessionsAccepted());
        }
    }

    /**
     * A lease is the holder's one handle on its connection: it reports the session, whether the pool resets it, the
     * database, the schema level and the server's release, and pings and resets the connection; given back, it refuses
     * each of these with an {@link IllegalStateException}, since its connection may already be the next holder's, and
     * tells only that it is no longer open.
     */
    @Test
    void aLeaseIsTheHoldersOneHandleAndRefusesEveryCallOnceGivenBack() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine());
                ConnectionPool pool = Mnemic.pool(
                        server.url("shop"), PoolOptions.builder().maxSize(1).build())) {
            Connection lease = pool.acquire();
            lease.execute("SET STATEMENT TIMEOUT '30s'");
            assertTrue(lease.sessionState().holdsSettings());
            assertTrue(lease.holdsSessionState());
            assertEquals("shop", lease.database());
            assertEquals(0, lease.schemaLevel());
            assertEquals("1.0.0-test", lease.serverVersion());
            lease.ping();
            lease.reset();
            assertFalse(lease.holdsSessionState(), "the reset cleared the session");
            assertTrue(lease.isOpen());
            lease.close();
            assertFalse(lease.isOpen());
            List<org.junit.jupiter.api.function.Executable> calls = List.of(
                    lease::sessionState,
                    lease::holdsSessionState,
                    lease::database,
                    lease::schemaLevel,
                    lease::serverVersion,
                    lease::ping,
                    lease::reset,
                    () -> lease.execute("INSERT INTO [S].[T] ([Id]: 1)"));
            for (org.junit.jupiter.api.function.Executable call : calls) {
                assertThrows(IllegalStateException.class, call);
            }
            assertEquals(1, server.readSoFar(Frames.RESET_SESSION).size(), "the lease's own reset alone");
        }
    }

    /**
     * A transaction function on a lease given back while its work runs sends nothing more and runs no further attempt:
     * its statements and its {@code COMMIT} are refused, no {@code ROLLBACK} is sent, and it throws the failure that
     * decided the attempt, the {@code COMMIT}'s refusal when no statement failed.
     */
    @Test
    void aTransactionFunctionOnALeaseEndsWithTheLease() throws Exception {
        for (boolean conflict : List.of(false, true)) {
            FakeEngine engine = new FakeEngine();
            try (FakeServer server = new FakeServer(engine);
                    ConnectionPool pool = Mnemic.pool(
                            server.url("shop"), PoolOptions.builder().maxSize(1).build())) {
                Connection lease = pool.acquire();
                List<Integer> attempts = new CopyOnWriteArrayList<>();
                RuntimeException thrown = assertThrows(
                        RuntimeException.class,
                        () -> lease.runTransaction(transaction -> {
                            attempts.add(attempts.size() + 1);
                            if (conflict) {
                                try {
                                    transaction.execute("FAIL Conflict TX_CONFLICT_FWW");
                                } catch (ServerException caught) {
                                    // The work goes on; the statement's failure still decides the attempt.
                                }
                            }
                            lease.close();
                            assertThrows(
                                    IllegalStateException.class,
                                    () -> transaction.execute("INSERT INTO [S].[T] ([Id]: 1)"));
                            return 0;
                        }));
                if (conflict) {
                    assertEquals("TX_CONFLICT_FWW", ((ServerException) thrown).code());
                } else {
                    assertTrue(thrown instanceof IllegalStateException, "the COMMIT's refusal: " + thrown);
                }
                assertEquals(List.of(1), attempts);
                try (Connection next = pool.acquire()) {
                    next.execute("INSERT INTO [S].[T] ([Id]: 3)");
                }
                List<String> sent = new ArrayList<>(List.of("BEGIN TRANSACTION"));
                if (conflict) {
                    sent.add("FAIL Conflict TX_CONFLICT_FWW");
                }
                sent.add("INSERT INTO [S].[T] ([Id]: 3)");
                assertEquals(sent, engine.statements);
                assertEquals(1, server.sessionsAccepted());
            }
        }
    }

    @Test
    void anIdleConnectionIsProbedAndReplacedWhenItsPongIsLate() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine());
                ConnectionPool pool = Mnemic.pool(
                        server.url("shop"),
                        PoolOptions.builder()
                                .healthCheckBypass(Duration.ZERO)
                                .healthCheckTimeout(Duration.ofMillis(200))
                                .build())) {
            try (Connection lease = pool.acquire()) {
                lease.execute("INSERT INTO [S].[T] ([Id]: 1)");
            }
            try (Connection lease = pool.acquire()) {
                lease.execute("INSERT INTO [S].[T] ([Id]: 2)");
            }
            server.next(Frames.PING);
            assertEquals(1, server.sessionsAccepted());
            server.answerPings = false;
            try (Connection lease = assertTimeoutPreemptively(LIMIT, pool::acquire)) {
                assertTrue(lease.isOpen());
            }
            assertEquals(2, server.sessionsAccepted(), "the connection whose Pong was late was replaced");
        }
    }

    @Test
    void anAcquireWaitsInArrivalOrderAndThenFailsAsExhausted() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine());
                ConnectionPool pool = Mnemic.pool(
                        server.url("shop"),
                        PoolOptions.builder()
                                .maxSize(1)
                                .acquireTimeout(Duration.ofSeconds(5))
                                .build())) {
            Connection held = pool.acquire();
            List<Integer> order = new CopyOnWriteArrayList<>();
            List<Future<?>> waiting = new ArrayList<>();
            try (var executor = java.util.concurrent.Executors.newVirtualThreadPerTaskExecutor()) {
                for (int index = 0; index < 3; index++) {
                    int number = index;
                    waiting.add(executor.submit(() -> {
                        try (Connection lease = pool.acquire()) {
                            order.add(number);
                            assertTrue(lease.isOpen());
                        }
                        return null;
                    }));
                    while (pool.statistics().pending() <= index) {
                        Thread.sleep(5);
                    }
                }
                held.close();
                for (Future<?> each : waiting) {
                    each.get(20, TimeUnit.SECONDS);
                }
            }
            assertEquals(List.of(0, 1, 2), order);
        }
        try (FakeServer server = new FakeServer(new FakeEngine());
                ConnectionPool pool = Mnemic.pool(
                        server.url("shop"),
                        PoolOptions.builder()
                                .maxSize(1)
                                .acquireTimeout(Duration.ofMillis(200))
                                .build());
                Connection held = pool.acquire()) {
            PoolExhaustedException exhausted = assertThrows(PoolExhaustedException.class, pool::acquire);
            assertEquals(1, exhausted.maxSize());
            assertTrue(exhausted.getMessage().contains("127.0.0.1:" + server.port() + "/shop"));
            assertTrue(held.isOpen());
        }
    }

    @Test
    void idleConnectionsCloseAfterTheIdleTimeout() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine());
                ConnectionPool pool = Mnemic.pool(
                        server.url("shop"),
                        PoolOptions.builder().idleTimeout(Duration.ofMillis(50)).build())) {
            try (Connection lease = pool.acquire()) {
                lease.execute("INSERT INTO [S].[T] ([Id]: 1)");
            }
            assertEquals(1, pool.statistics().idle());
            Thread.sleep(100);
            pool.evictNow();
            assertEquals(new PoolStatistics(0, 0, 0, 16), pool.statistics());
        }
    }

    @Test
    void aConnectionWhoseSessionEndedIsNeverLeasedAgain() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine());
                ConnectionPool pool = Mnemic.pool(server.url("shop"))) {
            try (Connection lease = pool.acquire()) {
                assertThrows(SessionTerminatedException.class, () -> lease.execute("TERMINATE"));
            }
            try (Connection lease = pool.acquire()) {
                assertEquals(1, lease.execute("INSERT INTO [S].[T] ([Id]: 1)").affectedCount());
            }
            assertEquals(2, server.sessionsAccepted());
        }
    }

    @Test
    void statementsOnThePoolLeaseForTheirCall() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine());
                ConnectionPool pool = Mnemic.pool(server.url("shop"))) {
            assertEquals(1, pool.execute("INSERT INTO [S].[T] ([Id]: 1)").affectedCount());
            try (Rows rows = pool.query("ROWS 5")) {
                assertEquals(1, pool.statistics().used(), "a query holds its lease until its rows end");
                assertEquals(5, rows.toList().size());
            }
            assertEquals(0, pool.statistics().used());
            assertEquals(
                    3,
                    pool.batch(List.of(
                                    Statement.of("INSERT INTO [S].[T] ([Id]: 1)"),
                                    Statement.of("INSERT INTO [S].[T] ([Id]: 2)"),
                                    Statement.of("INSERT INTO [S].[T] ([Id]: 3)")))
                            .size());
            try (Rows rows = pool.query("UPDATE [S].[T] SET ([N]: 1)")) {
                assertTrue(rows.outcome().isPresent());
            }
            assertEquals(new PoolStatistics(1, 0, 0, 16), pool.statistics());
        }
    }

    @Test
    void closingThePoolWaitsForLeasesAndThenClosesTheirConnections() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine())) {
            ConnectionPool pool = Mnemic.pool(server.url("shop"));
            Connection returned = pool.acquire();
            Connection kept = pool.acquire();
            Thread.ofVirtual().start(() -> {
                try {
                    Thread.sleep(100);
                } catch (InterruptedException ignored) {
                    Thread.currentThread().interrupt();
                }
                returned.close();
            });
            long started = System.nanoTime();
            pool.close(Duration.ofMillis(500));
            long waited = System.nanoTime() - started;
            assertTrue(waited >= TimeUnit.MILLISECONDS.toNanos(400), "close waits for the lease that stays out");
            assertFalse(kept.isOpen(), "a lease still out when the timeout passed is closed");
            assertThrows(IllegalStateException.class, pool::acquire);
        }
    }

    /** What a racer made through the lease before the race: a transaction or a subscription. */
    private record Held(
            @Nullable Transaction transaction, @Nullable Subscription subscription) {}

    /** What a racer makes through the lease before the race. */
    private interface Prepare {
        Held on(Connection lease);
    }

    /** A statement a racer sends through the lease, or through what it made, while the lease is given back. */
    private interface Race {
        void run(Connection lease, Held held, String tag);
    }

    private static Held nothing(Connection lease) {
        return new Held(null, null);
    }

    private static Held beginOn(Connection lease) {
        return new Held(lease.begin(), null);
    }

    private static Held subscribeOn(Connection lease) {
        return new Held(null, lease.subscribe("SUBSCRIBE TO [Mark].[Held]"));
    }

    static Stream<Arguments> racers() {
        Race execute = (lease, held, tag) -> lease.execute("MARK " + tag);
        Race query = (lease, held, tag) -> {
            try (Rows rows = lease.query("MARK " + tag)) {
                rows.outcome();
            }
        };
        Race begin = (lease, held, tag) -> lease.begin();
        Race reset = (lease, held, tag) -> lease.reset();
        Race subscribe = (lease, held, tag) -> lease.subscribe("SUBSCRIBE TO [Mark].[" + tag + "]");
        Race batch =
                (lease, held, tag) -> lease.batch(List.of(Statement.of("MARK " + tag), Statement.of("MARK " + tag)));
        Race function = (lease, held, tag) -> lease.runTransaction(transaction -> transaction.execute("MARK " + tag));
        Race transactionExecute =
                (lease, held, tag) -> Objects.requireNonNull(held.transaction()).execute("MARK " + tag);
        Race commit =
                (lease, held, tag) -> Objects.requireNonNull(held.transaction()).commit();
        Race rollback =
                (lease, held, tag) -> Objects.requireNonNull(held.transaction()).rollback();
        Race close = (lease, held, tag) ->
                Objects.requireNonNull(held.subscription()).close();
        Prepare none = PoolTest::nothing;
        Prepare transaction = PoolTest::beginOn;
        return Stream.of(
                Arguments.of("a lease's execute", 8, none, execute),
                Arguments.of("a lease's query", 8, none, query),
                Arguments.of("a lease's begin", 8, none, begin),
                // One racer for a reset, since two resets of the releasing holder's own in a row are what a reset of
                // the next holder's session looks like.
                Arguments.of("a lease's reset", 1, none, reset),
                Arguments.of("a lease's subscribe", 8, none, subscribe),
                Arguments.of("a lease's batch", 8, none, batch),
                Arguments.of("a lease's transaction function", 8, none, function),
                Arguments.of("a transaction's execute", 8, transaction, transactionExecute),
                Arguments.of("a transaction's commit", 8, transaction, commit),
                Arguments.of("a transaction's rollback", 8, transaction, rollback),
                Arguments.of("a subscription's close", 8, (Prepare) PoolTest::subscribeOn, close));
    }

    /** How many times a stress test races: {@code MNEMIC_STRESS_ITERATIONS}, or 300. */
    private static int stressIterations() {
        String configured = System.getenv("MNEMIC_STRESS_ITERATIONS");
        return configured == null || configured.isEmpty() ? 300 : Integer.parseInt(configured);
    }

    /**
     * Gives a lease back while other threads send statements through it, through the lease itself and through a
     * transaction, a transaction function, a batch and a subscription it made: each statement either reached the
     * connection before the lease was given back, and is the releasing holder's, or is refused unsent, so the next
     * holder's session, which begins with the ResetSession that ends the releasing holder's, reads none of them.
     */
    @ParameterizedTest(name = "{0}")
    @MethodSource("racers")
    void aStatementRacingTheLeasesReturnLeavesTheNextHolderNothing(String name, int racers, Prepare prepare, Race race)
            throws Exception {
        FakeEngine engine = new FakeEngine();
        ExecutorService threads = Executors.newFixedThreadPool(racers);
        try (FakeServer server = new FakeServer(engine);
                ConnectionPool pool = Mnemic.pool(
                        server.url("shop"), PoolOptions.builder().maxSize(1).build())) {
            int iterations = stressIterations();
            for (int iteration = 0; iteration < iterations; iteration++) {
                String tag = Integer.toString(iteration);
                Connection lease = pool.acquire();
                // The session holds state, so giving the lease back resets it, and the next holder's session begins
                // with that reset.
                lease.execute("SET " + tag);
                Held held = prepare.on(lease);
                AtomicBoolean start = new AtomicBoolean();
                CountDownLatch ready = new CountDownLatch(racers);
                List<Future<@Nullable Throwable>> raced = new ArrayList<>();
                for (int racer = 0; racer < racers; racer++) {
                    raced.add(threads.submit(() -> {
                        ready.countDown();
                        while (!start.get()) {
                            Thread.onSpinWait();
                        }
                        try {
                            race.run(lease, held, tag);
                            return null;
                        } catch (RuntimeException failure) {
                            return failure;
                        }
                    }));
                }
                ready.await();
                start.set(true);
                // Given back a little later each iteration, so the race meets each racer at every step of its send.
                for (int spin = 0; spin < iteration % 97; spin++) {
                    Thread.onSpinWait();
                }
                lease.close();
                for (Future<@Nullable Throwable> each : raced) {
                    Throwable failure = each.get(20, TimeUnit.SECONDS);
                    Throwable cause = failure instanceof BatchException batch ? batch.failure() : failure;
                    // A BEGIN or a COMMIT of the releasing holder's own that its session refuses, as a second BEGIN of
                    // one session is, reached the session before the return, and is the releasing holder's.
                    boolean ownSession = cause instanceof ServerException refused
                            && refused.code().equals("INVALID_TRANSACTION_STATE");
                    assertTrue(
                            cause == null
                                    || ownSession
                                    || cause instanceof IllegalStateException
                                    || cause instanceof ConnectionException,
                            "iteration " + iteration + ": a statement racing the lease's return failed with "
                                    + failure);
                }
            }
            for (String next : engine.afterResets()) {
                assertTrue(
                        next.startsWith("SET "),
                        "the next holder's session read '" + next + "', which a statement racing the return sent");
            }
        } finally {
            threads.shutdownNow();
        }
    }
}
