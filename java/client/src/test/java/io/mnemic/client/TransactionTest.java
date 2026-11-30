// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.internal.protocol.Frames;
import io.mnemic.client.testing.FakeEngine;
import io.mnemic.client.testing.FakeServer;
import java.time.Duration;
import java.util.EnumSet;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.atomic.AtomicInteger;
import org.jspecify.annotations.Nullable;
import org.junit.jupiter.api.Test;

/**
 * Transaction functions and handles against the scripted engine: commit only after every statement succeeded, a
 * rollback in place of the commit once one failed and only while the session holds the transaction, and attempts run
 * again as the deciding failure says, by why each statement failed: on the same connection after a retryable error, on
 * a new one only where the source has one and the session ended, never after an unknown COMMIT or a written ROLLBACK
 * that failed.
 */
class TransactionTest {
    private static final TransactionOptions FAST = TransactionOptions.defaults()
            .retry(new RetryPolicy(5, Duration.ofMillis(1), Duration.ofMillis(5), RetryPolicy.DEFAULT.errorClasses()));

    private static List<String> controls(FakeEngine engine) {
        return engine.statements.stream()
                .filter(text -> text.startsWith("BEGIN") || text.equals("COMMIT") || text.equals("ROLLBACK"))
                .toList();
    }

    @Test
    void aTransactionFunctionCommitsAfterEveryStatementSucceeded() throws Exception {
        FakeEngine engine = new FakeEngine();
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            String result = connection.runTransaction(FAST, transaction -> {
                transaction.execute("INSERT INTO [S].[T] ([Id]: 1)");
                try (Rows rows = transaction.query("ROWS 3")) {
                    assertEquals(3, rows.toList().size());
                }
                return "done";
            });
            assertEquals("done", result);
            assertEquals(List.of("BEGIN TRANSACTION", "COMMIT"), controls(engine));
            assertTrue(connection.sessionState().isEmpty());
        }
    }

    @Test
    void theIsolationNamesTheBegin() throws Exception {
        FakeEngine engine = new FakeEngine();
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            connection.runTransaction(FAST.isolation(TransactionOptions.Isolation.SERIALIZABLE), transaction -> 1);
            assertEquals("BEGIN TRANSACTION ISOLATION SERIALIZABLE", engine.statements.get(0));
        }
    }

    @Test
    void aConflictAtCommitRunsTheWorkAgain() throws Exception {
        FakeEngine engine = new FakeEngine();
        engine.commitConflicts.set(2);
        AtomicInteger runs = new AtomicInteger();
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            int attempts = connection.runTransaction(FAST, transaction -> {
                transaction.execute("UPDATE [S].[T] SET ([N]: 1)");
                return runs.incrementAndGet();
            });
            assertEquals(3, attempts);
            assertEquals(
                    List.of(
                            "BEGIN TRANSACTION",
                            "COMMIT",
                            "BEGIN TRANSACTION",
                            "COMMIT",
                            "BEGIN TRANSACTION",
                            "COMMIT"),
                    controls(engine),
                    "a refused COMMIT ended the transaction, so no ROLLBACK follows it");
        }
    }

    @Test
    void aCaughtStatementFailureRollsBackAndItsClassDecidesTheRetry() throws Exception {
        FakeEngine engine = new FakeEngine();
        AtomicInteger runs = new AtomicInteger();
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            ServerException failure = assertThrows(
                    ServerException.class,
                    () -> connection.runTransaction(FAST, tx -> {
                        runs.incrementAndGet();
                        try {
                            tx.execute("FAIL Conflict TX_CONFLICT_FWW");
                        } catch (ServerException caught) {
                            // Caught, yet the transaction rolls back and the conflict decides.
                        }
                        return 0;
                    }));
            assertEquals("TX_CONFLICT_FWW", failure.code());
            assertEquals(5, runs.get(), "a conflict is retried up to the policy's attempts");
            assertFalse(
                    controls(engine).contains("COMMIT"), "a transaction one of whose statements failed never commits");
            assertEquals(
                    5,
                    controls(engine).stream()
                            .filter(text -> text.equals("ROLLBACK"))
                            .count());
        }
    }

    @Test
    void aFailureOfAnotherClassIsNeverRetried() throws Exception {
        for (String failing : List.of("FAIL User TX_ABORTED", "FAIL Validation CHECK_VIOLATION")) {
            FakeEngine engine = new FakeEngine();
            AtomicInteger runs = new AtomicInteger();
            try (FakeServer server = new FakeServer(engine);
                    Connection connection = Mnemic.connect(server.url("shop"))) {
                assertThrows(
                        ServerException.class,
                        () -> connection.runTransaction(FAST, tx -> {
                            runs.incrementAndGet();
                            return tx.execute(failing);
                        }));
                assertEquals(1, runs.get(), failing);
            }
        }
    }

    @Test
    void theWorksOwnExceptionIsThrownAndAStatementsFailureDecidesItsRetry() throws Exception {
        FakeEngine engine = new FakeEngine();
        AtomicInteger runs = new AtomicInteger();
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            IllegalStateException thrown = assertThrows(
                    IllegalStateException.class,
                    () -> connection.runTransaction(FAST.retry(RetryPolicy.attempts(2)), tx -> {
                        runs.incrementAndGet();
                        try {
                            tx.execute("FAIL Transient SERVER_BUSY");
                        } catch (ServerException caught) {
                            throw new IllegalStateException("the work gave up", caught);
                        }
                        return 0;
                    }));
            assertEquals("the work gave up", thrown.getMessage());
            assertEquals(2, runs.get(), "the transient failure inside the work decides the retry");
            IllegalStateException plain = assertThrows(
                    IllegalStateException.class,
                    () -> connection.runTransaction(FAST, tx -> {
                        throw new IllegalStateException("no statement failed");
                    }));
            assertEquals("no statement failed", plain.getMessage());
        }
    }

    @Test
    void aFailureTheClientRaisedItselfAbortsNothingWhenTheWorkCatchesIt() throws Exception {
        FakeEngine engine = new FakeEngine();
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            CancelHandle cancelled = new CancelHandle();
            cancelled.cancel();
            String result = connection.runTransaction(FAST, tx -> {
                assertThrows(
                        CancelledException.class,
                        () -> tx.execute(
                                Statement.of("INSERT INTO [S].[T] ([Id]: 1)"),
                                RequestOptions.builder().cancelHandle(cancelled).build()));
                assertThrows(IllegalArgumentException.class, () -> tx.execute("INSERT INTO [S].[T] -- \uD800"));
                tx.execute("INSERT INTO [S].[T] ([Id]: 2)");
                return "committed";
            });
            assertEquals("committed", result, "neither failure reached the session");
            assertEquals(List.of("BEGIN TRANSACTION", "COMMIT"), controls(engine));
            AtomicInteger runs = new AtomicInteger();
            assertThrows(
                    IllegalArgumentException.class,
                    () -> connection.runTransaction(FAST, tx -> {
                        runs.incrementAndGet();
                        return tx.execute("INSERT INTO [S].[T] -- \uD800");
                    }));
            assertEquals(1, runs.get(), "a refusal the work throws is its own failure, never retried");
        }
    }

    @Test
    void aConnectionThatEndedFailsTheConnectionsFunctionWithoutAnotherAttempt() throws Exception {
        FakeEngine engine = new FakeEngine();
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            ConnectionException lost = assertThrows(
                    ConnectionException.class, () -> connection.runTransaction(FAST, tx -> tx.execute("DROP")));
            assertEquals(RequestOutcome.UNKNOWN, lost.outcome());
            assertEquals(1, server.sessionsAccepted());
        }
    }

    @Test
    void aPoolRunsTheWorkAgainOnANewConnectionWhenTheConnectionEndedBeforeCommit() throws Exception {
        FakeEngine engine = new FakeEngine();
        AtomicInteger runs = new AtomicInteger();
        try (FakeServer server = new FakeServer(engine);
                ConnectionPool pool = Mnemic.pool(server.url("shop"))) {
            String result = pool.runTransaction(FAST, tx -> {
                if (runs.incrementAndGet() == 1) {
                    tx.execute("DROP");
                }
                tx.execute("INSERT INTO [S].[T] ([Id]: 1)");
                return "committed";
            });
            assertEquals("committed", result);
            assertEquals(2, runs.get());
            assertEquals(2, server.sessionsAccepted());
        }
    }

    @Test
    void aCommitWrittenAndUnansweredIsNeverRetried() throws Exception {
        FakeEngine engine = new FakeEngine();
        engine.dropOnCommit = true;
        AtomicInteger runs = new AtomicInteger();
        try (FakeServer server = new FakeServer(engine);
                ConnectionPool pool = Mnemic.pool(server.url("shop"))) {
            ConnectionException unknown = assertThrows(
                    ConnectionException.class,
                    () -> pool.runTransaction(FAST, tx -> {
                        runs.incrementAndGet();
                        return tx.execute("INSERT INTO [S].[T] ([Id]: 1)");
                    }));
            assertEquals(RequestOutcome.UNKNOWN, unknown.outcome());
            assertEquals(1, runs.get(), "a COMMIT that may have committed runs no attempt again");
        }
    }

    @Test
    void aPoolRunsTheWorkAgainWhenTheServerEndedTheSessionInPlaceOfTheCommit() throws Exception {
        FakeEngine engine = new FakeEngine();
        engine.terminatedCommits.set(1);
        AtomicInteger runs = new AtomicInteger();
        try (FakeServer server = new FakeServer(engine);
                ConnectionPool pool = Mnemic.pool(server.url("shop"))) {
            String result = pool.runTransaction(FAST, tx -> {
                runs.incrementAndGet();
                tx.execute("INSERT INTO [S].[T] ([Id]: 1)");
                return "committed";
            });
            assertEquals("committed", result);
            assertEquals(2, runs.get(), "a COMMIT the SessionTerminated notice failed never started");
            assertEquals(2, server.sessionsAccepted());
        }
        FakeEngine alone = new FakeEngine();
        alone.terminatedCommits.set(1);
        try (FakeServer server = new FakeServer(alone);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            assertThrows(
                    SessionTerminatedException.class,
                    () -> connection.runTransaction(FAST, tx -> tx.execute("INSERT INTO [S].[T] ([Id]: 1)")));
            assertEquals(1, server.sessionsAccepted());
        }
    }

    /**
     * A ROLLBACK that was written and then failed in any way stops the retries, whatever failure decided: answered with
     * an error, which may leave the session holding the transaction, or cut off by the end of the connection or by a
     * SessionTerminated notice before its answer, since it may have run and failed unseen. The attempt's failure is
     * thrown with the rollback's suppressed in it.
     */
    @Test
    void aRollbackThatFailedStopsTheRetriesAndIsReportedWithTheAttemptsFailure() throws Exception {
        for (String failing : List.of("refused", "DROP", "TERMINATE")) {
            FakeEngine ending = new FakeEngine();
            if (failing.equals("refused")) {
                ending.rollbackFailure = "Internal ROLLBACK_REFUSED";
            } else {
                ending.rollbackEnd = failing;
            }
            AtomicInteger runs = new AtomicInteger();
            try (FakeServer server = new FakeServer(ending);
                    ConnectionPool pool = Mnemic.pool(server.url("shop"))) {
                ServerException failure = assertThrows(
                        ServerException.class,
                        () -> pool.runTransaction(FAST, tx -> {
                            runs.incrementAndGet();
                            return tx.execute("FAIL Conflict TX_CONFLICT_FWW");
                        }));
                assertEquals("TX_CONFLICT_FWW", failure.code(), failing);
                assertEquals(1, runs.get(), failing + ": the retries stop at a written ROLLBACK that failed");
                assertEquals(1, server.sessionsAccepted(), failing);
                assertEquals(1, failure.getSuppressed().length, failing);
                Throwable rollback = failure.getSuppressed()[0];
                switch (failing) {
                    case "refused" ->
                        assertEquals(
                                "ROLLBACK_REFUSED",
                                assertInstanceOf(ServerException.class, rollback)
                                        .code());
                    case "DROP" ->
                        assertEquals(
                                RequestOutcome.UNKNOWN,
                                assertInstanceOf(ConnectionException.class, rollback)
                                        .outcome());
                    default -> assertInstanceOf(SessionTerminatedException.class, rollback);
                }
            }
        }
        FakeEngine engine = new FakeEngine();
        engine.rollbackFailure = "Internal ROLLBACK_REFUSED";
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            Transaction transaction = connection.begin();
            transaction.execute("INSERT INTO [S].[T] ([Id]: 1)");
            ServerException rollback = assertThrows(ServerException.class, transaction::rollback);
            assertEquals("ROLLBACK_REFUSED", rollback.code());
            assertFalse(connection.isOpen(), "a session whose ROLLBACK failed is never used again");
        }
    }

    @Test
    void rollbackCleanupFailedFromAnyStatementStopsTheRetries() throws Exception {
        RetryPolicy everything =
                new RetryPolicy(5, Duration.ofMillis(1), Duration.ofMillis(5), EnumSet.allOf(ErrorClass.class));
        FakeEngine engine = new FakeEngine();
        AtomicInteger runs = new AtomicInteger();
        try (FakeServer server = new FakeServer(engine);
                ConnectionPool pool = Mnemic.pool(server.url("shop"))) {
            ServerException failure = assertThrows(
                    ServerException.class,
                    () -> pool.runTransaction(FAST.retry(everything), tx -> {
                        runs.incrementAndGet();
                        try {
                            tx.execute("FAIL Conflict TX_CONFLICT_FWW");
                        } catch (ServerException caught) {
                            // The conflict decides the retry, and the cleanup failure behind it stops it.
                        }
                        return tx.execute("FAIL Internal ROLLBACK_CLEANUP_FAILED");
                    }));
            assertEquals("ROLLBACK_CLEANUP_FAILED", failure.code());
            assertEquals(1, runs.get(), "the database refuses ordinary statements until it is reopened");
        }
    }

    @Test
    void aHandleCommitsByHandAndCloseRollsBackWhatWasNotCommitted() throws Exception {
        FakeEngine engine = new FakeEngine();
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            try (Transaction transaction = connection.begin()) {
                transaction.execute("INSERT INTO [S].[T] ([Id]: 1)");
                transaction.commit();
                assertFalse(transaction.isOpen());
            }
            try (Transaction transaction = connection.begin()) {
                transaction.execute("INSERT INTO [S].[T] ([Id]: 2)");
            }
            assertEquals(List.of("BEGIN TRANSACTION", "COMMIT", "BEGIN TRANSACTION", "ROLLBACK"), controls(engine));
            Transaction failing = connection.begin();
            ServerException refused =
                    assertThrows(ServerException.class, () -> failing.execute("FAIL User UNIQUE_VIOLATION"));
            assertSame(refused, failing.failure().orElseThrow());
            assertSame(refused, assertThrows(ServerException.class, failing::commit));
            assertEquals("ROLLBACK", engine.statements.get(engine.statements.size() - 1));
            assertTrue(connection.sessionState().isEmpty());
        }
    }

    @Test
    void aFunctionsHandleIsCommittedByTheFunctionAlone() throws Exception {
        FakeEngine engine = new FakeEngine();
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            assertThrows(
                    IllegalStateException.class,
                    () -> connection.runTransaction(FAST, tx -> {
                        tx.commit();
                        return 0;
                    }));
            assertFalse(controls(engine).contains("COMMIT"));
        }
    }

    @Test
    void rowsTheWorkLeftUnreadAreSettledBeforeCommitAndStayReadable() throws Exception {
        FakeEngine engine = new FakeEngine();
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(
                        server.url("shop"),
                        ConnectionOptions.builder().rowBuffer(2, 1 << 20).build())) {
            Rows left = connection.runTransaction(FAST, tx -> tx.query("ROWS 50"));
            assertEquals("COMMIT", controls(engine).get(1));
            assertEquals(50, left.toList().size());
        }
    }

    private static final Duration LIMIT = Duration.ofSeconds(20);

    /**
     * Where each attempt's connection comes from as a pool's does, a new connection to the server for every attempt
     * that needs one, each of them the test can watch end.
     */
    private static final class Opening implements Transactions.Source {
        final String url;
        final List<WireConnection> opened = new CopyOnWriteArrayList<>();

        Opening(String url) {
            this.url = url;
        }

        @Override
        public Transactions.Held acquire() {
            WireConnection connection = (WireConnection) Mnemic.connect(url);
            opened.add(connection);
            return new Transactions.Held() {
                @Override
                public WireConnection connection() {
                    return connection;
                }

                @Override
                public void release() {
                    connection.close();
                }
            };
        }

        @Override
        public boolean reconnects() {
            return true;
        }

        @Override
        public @Nullable Lease lease() {
            return null;
        }

        /** The connection of the attempt running. */
        WireConnection current() {
            return opened.get(opened.size() - 1);
        }

        /** Waits, bounded, until the connection of the attempt running read the end of its session. */
        void awaitEnd() {
            awaitClosed(opened.get(opened.size() - 1));
        }
    }

    private static void awaitClosed(Connection connection) {
        long deadline = System.nanoTime() + LIMIT.toNanos();
        while (connection.isOpen()) {
            assertTrue(System.nanoTime() < deadline, "the connection read the end of its session");
            try {
                Thread.sleep(1);
            } catch (InterruptedException interrupted) {
                Thread.currentThread().interrupt();
                throw new AssertionError(interrupted);
            }
        }
    }

    /** How the work of a test ends its attempt's session: the server ends it, or the application closes it. */
    private interface SessionEnd {
        void end(Transaction transaction, Connection connection);
    }

    /** A way a session ends under a transaction's work, named. */
    private record Ending(String what, SessionEnd end) {}

    /**
     * The server's SessionTerminated notice behind an answer, the stream's end behind one, and the application closing
     * the connection itself, each read before the work goes on.
     */
    private static final List<Ending> ENDINGS = List.of(
            new Ending("TERMINATE AFTER", (transaction, connection) -> {
                transaction.execute("TERMINATE AFTER");
                awaitClosed(connection);
            }),
            new Ending("DROP AFTER", (transaction, connection) -> {
                transaction.execute("DROP AFTER");
                awaitClosed(connection);
            }),
            new Ending("the application closes the connection", (transaction, connection) -> connection.close()));

    /**
     * A statement the client refused because the session had already ended, with the termination notice's error or as
     * a closed connection, the application's own close included, was never written and aborted nothing: it reports
     * that end, which decides as the connection's end when the work throws the refusal and decides nothing when the
     * work catches it, so the work's own failure, or the COMMIT the ended session refuses in turn, decides. One refused
     * for what it holds, a value strict UTF-8 cannot carry, is the work's own failure also once the session ended, since
     * why the client refused it decides, never whether the connection had ended.
     */
    @Test
    void aStatementRefusedOnAnEndedSessionDecidesOnlyWhenTheWorkThrowsTheRefusal() throws Exception {
        for (Ending ending : ENDINGS) {
            String end = ending.what();
            FakeEngine engine = new FakeEngine();
            try (FakeServer server = new FakeServer(engine)) {
                Opening source = new Opening(server.url("shop"));
                AtomicInteger runs = new AtomicInteger();
                IllegalStateException own = assertThrows(
                        IllegalStateException.class,
                        () -> Transactions.run(source, FAST, tx -> {
                            runs.incrementAndGet();
                            ending.end().end(tx, source.current());
                            MnemicException refused = assertThrows(
                                    MnemicException.class, () -> tx.execute("INSERT INTO [S].[T] ([Id]: 1)"));
                            assertTrue(
                                    refused instanceof SessionTerminatedException
                                            || (refused instanceof ConnectionException lost
                                                    && lost.outcome() == RequestOutcome.NOT_SENT),
                                    end + ": " + refused);
                            assertTrue(tx.failure().isEmpty(), end + ": a refusal is no statement's failure");
                            throw new IllegalStateException("the work gave up");
                        }));
                assertEquals("the work gave up", own.getMessage());
                assertEquals(1, runs.get(), end + ": the work's own failure decides, and runs nothing again");
                assertEquals(1, server.sessionsAccepted(), end);
            }
            for (boolean thrown : List.of(true, false)) {
                FakeEngine again = new FakeEngine();
                try (FakeServer server = new FakeServer(again)) {
                    Opening source = new Opening(server.url("shop"));
                    AtomicInteger runs = new AtomicInteger();
                    String result = Transactions.run(source, FAST, tx -> {
                        if (runs.incrementAndGet() == 1) {
                            ending.end().end(tx, source.current());
                            if (thrown) {
                                tx.execute("INSERT INTO [S].[T] ([Id]: 1)");
                            } else {
                                assertThrows(MnemicException.class, () -> tx.execute("INSERT INTO [S].[T] ([Id]: 1)"));
                            }
                        }
                        tx.execute("INSERT INTO [S].[T] ([Id]: 2)");
                        return "committed";
                    });
                    String called = end + ", thrown " + thrown;
                    assertEquals("committed", result, called);
                    assertEquals(
                            2, runs.get(), called + ": the refusal thrown, or the COMMIT refused, reports the end");
                    assertEquals(2, server.sessionsAccepted(), called);
                    assertEquals(
                            List.of("BEGIN TRANSACTION", "BEGIN TRANSACTION", "COMMIT"),
                            controls(again),
                            called + ": no ROLLBACK is sent to a session that ended, and no COMMIT was written to it");
                }
            }
            for (boolean pooled : List.of(true, false)) {
                for (boolean rows : List.of(true, false)) {
                    FakeEngine held = new FakeEngine();
                    try (FakeServer server = new FakeServer(held);
                            Connection alone = Mnemic.connect(server.url("shop"))) {
                        Opening source = new Opening(server.url("shop"));
                        AtomicInteger runs = new AtomicInteger();
                        TransactionWork<Object> work = tx -> {
                            runs.incrementAndGet();
                            ending.end().end(tx, pooled ? source.current() : alone);
                            Statement lone = Statement.of("INSERT INTO [S].[T] ([Id]: @v)", Map.of("v", "\uD800"));
                            return rows ? tx.query(lone) : tx.execute(lone);
                        };
                        String called = end + (pooled ? ", pooled" : ", alone") + (rows ? ", rows" : ", outcome");
                        assertThrows(
                                IllegalArgumentException.class,
                                () -> {
                                    if (pooled) {
                                        Transactions.run(source, FAST, work);
                                    } else {
                                        alone.runTransaction(FAST, work);
                                    }
                                },
                                called + ": refused for what it holds, also once the session ended");
                        assertEquals(1, runs.get(), called + ": the work's own failure runs nothing again");
                        assertEquals(pooled ? 2 : 1, server.sessionsAccepted(), called);
                    }
                }
            }
        }
    }

    /**
     * A statement the client wrote whose session ended under it, before its answer or while its rows arrived, a
     * SessionTerminated notice that failed it included, decides as the session's end even when the work caught it:
     * the end rolled the transaction back before its COMMIT was written, so a pool runs the work again on a new
     * connection, whatever the work threw after it.
     */
    @Test
    void aStatementWhoseSessionEndedUnderItDecidesEvenWhenTheWorkCaughtIt() throws Exception {
        for (String ending : List.of("TERMINATE", "DROP", "ROWS 3 DROP")) {
            FakeEngine engine = new FakeEngine();
            AtomicInteger runs = new AtomicInteger();
            try (FakeServer server = new FakeServer(engine);
                    ConnectionPool pool = Mnemic.pool(server.url("shop"))) {
                String result = pool.runTransaction(FAST, tx -> {
                    if (runs.incrementAndGet() == 1) {
                        try (Rows rows = tx.query(ending)) {
                            rows.toList();
                        } catch (MnemicException caught) {
                            throw new IllegalStateException("the work gave up", caught);
                        }
                    }
                    tx.execute("INSERT INTO [S].[T] ([Id]: 1)");
                    return "committed";
                });
                assertEquals("committed", result, ending);
                assertEquals(2, runs.get(), ending);
                assertEquals(2, server.sessionsAccepted(), ending);
            }
        }
    }

    /**
     * A failure the work read from its rows, the connection ending under them or an error ending their answer, is the
     * one failure the attempt reports: the rows hand the work and the transaction's settle the same failure, so the
     * report carries no copy of itself.
     */
    @Test
    void aFailureTheWorkReadFromItsRowsIsReportedOnce() throws Exception {
        for (String failing : List.of("ROWS 3 DROP", "ROWS 3 FAIL Validation CHECK_VIOLATION")) {
            FakeEngine engine = new FakeEngine();
            try (FakeServer server = new FakeServer(engine);
                    Connection connection = Mnemic.connect(server.url("shop"))) {
                AtomicInteger runs = new AtomicInteger();
                MnemicException reported = assertThrows(
                        MnemicException.class,
                        () -> connection.runTransaction(FAST, tx -> {
                            runs.incrementAndGet();
                            try (Rows rows = tx.query(failing)) {
                                return rows.toList();
                            }
                        }));
                assertEquals(1, runs.get(), failing);
                assertEquals(List.of(), List.of(reported.getSuppressed()), failing + ": " + reported);
            }
        }
    }

    /**
     * The work's own failure decides by what it is, never by its type: a connection failure of the work's own, of
     * another connection, is no end of the transaction's session and runs nothing again, while an error of a retryable
     * class the work throws runs it again.
     */
    @Test
    void aFailureTheWorkThrowsDecidesByWhatItIsNotByItsType() throws Exception {
        FakeEngine engine = new FakeEngine();
        try (FakeServer server = new FakeServer(engine);
                ConnectionPool pool = Mnemic.pool(server.url("shop"))) {
            AtomicInteger runs = new AtomicInteger();
            ConnectionException elsewhere =
                    new ConnectionException("another connection failed", RequestOutcome.NOT_SENT, null);
            assertSame(
                    elsewhere,
                    assertThrows(
                            ConnectionException.class,
                            () -> pool.runTransaction(FAST, tx -> {
                                runs.incrementAndGet();
                                throw elsewhere;
                            })));
            assertEquals(1, runs.get(), "the transaction's session did not end");
            assertEquals(1, server.sessionsAccepted());
            AtomicInteger retried = new AtomicInteger();
            assertThrows(
                    ServerException.class,
                    () -> pool.runTransaction(FAST, tx -> {
                        retried.incrementAndGet();
                        throw new ServerException(
                                ErrorClass.CONFLICT, "TX_CONFLICT_FWW", "a conflict of the work's own", null);
                    }));
            assertEquals(5, retried.get(), "an error of a retryable class the work throws runs it again");
        }
    }

    /**
     * An error of a retryable class runs the attempt again on the same connection, its session going on as it was, and
     * on another one where the connection ended after the error, which a client without another connection reports
     * instead; any other failure runs nothing again, also when the connection ended after it. A session that ended
     * before any ROLLBACK was written rolled the transaction back, so no ROLLBACK is sent and none failed.
     */
    @Test
    void theDecidingFailureSaysWhereTheAttemptRunsAgain() throws Exception {
        FakeEngine engine = new FakeEngine();
        try (FakeServer server = new FakeServer(engine);
                ConnectionPool pool = Mnemic.pool(server.url("shop"))) {
            AtomicInteger runs = new AtomicInteger();
            String result = pool.runTransaction(FAST, tx -> {
                if (runs.incrementAndGet() < 3) {
                    tx.execute("SET LANGUAGE [sv]");
                    tx.execute("FAIL Conflict TX_CONFLICT_FWW");
                }
                return "committed";
            });
            assertEquals("committed", result);
            assertEquals(3, runs.get());
            assertEquals(1, server.sessionsAccepted());
            assertEquals(1, server.readSoFar(Frames.RESET_SESSION).size(), "the attempts ran on one session");
        }
        for (boolean another : List.of(true, false)) {
            FakeEngine ended = new FakeEngine();
            try (FakeServer server = new FakeServer(ended);
                    Connection alone = Mnemic.connect(server.url("shop"))) {
                AtomicInteger runs = new AtomicInteger();
                Opening source = new Opening(server.url("shop"));
                TransactionWork<String> work = tx -> {
                    if (runs.incrementAndGet() == 1) {
                        assertThrows(ServerException.class, () -> tx.execute("FAIL Conflict TX_CONFLICT_FWW"));
                        tx.execute("DROP AFTER");
                        if (another) {
                            source.awaitEnd();
                        } else {
                            awaitClosed(alone);
                        }
                    }
                    return "committed";
                };
                if (another) {
                    assertEquals("committed", Transactions.run(source, FAST, work));
                    assertEquals(2, runs.get());
                    assertEquals(2, source.opened.size());
                } else {
                    ServerException reported =
                            assertThrows(ServerException.class, () -> alone.runTransaction(FAST, work));
                    assertEquals("TX_CONFLICT_FWW", reported.code(), "no other connection runs it, so it is reported");
                    assertEquals(0, reported.getSuppressed().length, "no ROLLBACK was written, so none failed");
                    assertEquals(1, runs.get());
                }
                assertFalse(controls(ended).contains("ROLLBACK"), "the session's end rolled the transaction back");
            }
        }
        FakeEngine other = new FakeEngine();
        try (FakeServer server = new FakeServer(other)) {
            AtomicInteger runs = new AtomicInteger();
            Opening source = new Opening(server.url("shop"));
            ServerException reported = assertThrows(
                    ServerException.class,
                    () -> Transactions.run(source, FAST, tx -> {
                        runs.incrementAndGet();
                        assertThrows(ServerException.class, () -> tx.execute("FAIL Validation CHECK_VIOLATION"));
                        tx.execute("DROP AFTER");
                        source.awaitEnd();
                        return "committed";
                    }));
            assertEquals("CHECK_VIOLATION", reported.code());
            assertEquals(1, runs.get(), "another class runs nothing again, the connection's end after it too");
        }
    }

    @Test
    void theRetryDelayIsAFullJitterBelowADoublingCeiling() {
        RetryPolicy policy =
                new RetryPolicy(10, Duration.ofMillis(20), Duration.ofSeconds(1), RetryPolicy.DEFAULT.errorClasses());
        for (int attempt = 1; attempt <= 9; attempt++) {
            long ceiling = Math.min(1000, 20L << (attempt - 1));
            for (int draw = 0; draw < 200; draw++) {
                long delay = policy.delay(attempt).toMillis();
                assertTrue(delay >= 0 && delay < ceiling, "attempt " + attempt + " waited " + delay);
            }
        }
        assertTrue(policy.retries(new ServerException(ErrorClass.CONFLICT, "TX_CONFLICT_FWW", "", null)));
        assertTrue(policy.retries(new ServerException(ErrorClass.TRANSIENT, "X", "", null)));
        assertTrue(policy.retries(new ServerException(ErrorClass.RESOURCE_PRESSURE, "X", "", null)));
        assertFalse(policy.retries(new ServerException(ErrorClass.USER, "TX_ABORTED", "", null)));
        assertFalse(policy.retries(new ConnectionException("lost", RequestOutcome.UNKNOWN, null)));
        assertInstanceOf(RetryPolicy.class, RetryPolicy.NONE);
        assertEquals(1, RetryPolicy.NONE.attempts());
    }
}
