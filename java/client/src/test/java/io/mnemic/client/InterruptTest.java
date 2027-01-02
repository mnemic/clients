// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.internal.protocol.Frames;
import io.mnemic.client.testing.FakeEngine;
import io.mnemic.client.testing.FakeServer;
import java.time.Duration;
import java.util.concurrent.atomic.AtomicReference;
import org.junit.jupiter.api.Test;

/**
 * An interrupt, Java's own cancellation and the one structured concurrency sends, cancels what the thread waits for and
 * never skips a cleanup the client owes the server: the rollback of a transaction, the reset of a lease given back and
 * the {@code UNSUBSCRIBE} of a subscription closed run with the interrupt set aside, which stays set afterwards.
 */
class InterruptTest {
    @Test
    void anInterruptedTransactionFunctionStillRollsBackAndKeepsItsConnection() throws Exception {
        FakeEngine engine = new FakeEngine();
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            IllegalStateException stopped = assertThrows(
                    IllegalStateException.class,
                    () -> connection.runTransaction(transaction -> {
                        transaction.execute("INSERT INTO [S].[T] ([Id]: 1)");
                        Thread.currentThread().interrupt();
                        throw new IllegalStateException("stop");
                    }));
            assertEquals("stop", stopped.getMessage());
            assertTrue(Thread.interrupted(), "the interrupt stays set");
            assertEquals("ROLLBACK", engine.statements.get(engine.statements.size() - 1));
            assertTrue(connection.isOpen(), "the rollback ran, so the connection is kept");
            assertTrue(connection.sessionState().isEmpty());
        }
    }

    /** Also when the policy waits for nothing between two attempts. */
    @Test
    void aFunctionInterruptedBetweenTwoAttemptsBeginsNoOther() throws Exception {
        FakeEngine engine = new FakeEngine();
        TransactionOptions atOnce = TransactionOptions.defaults()
                .retry(new RetryPolicy(3, Duration.ZERO, Duration.ZERO, RetryPolicy.DEFAULT.errorClasses()));
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            CancelledException cancelled = assertThrows(
                    CancelledException.class,
                    () -> connection.runTransaction(atOnce, transaction -> {
                        try {
                            return transaction.execute("FAIL Conflict TX_CONFLICT_FWW");
                        } catch (ServerException conflict) {
                            Thread.currentThread().interrupt();
                            throw conflict;
                        }
                    }));
            assertTrue(Thread.interrupted(), "the interrupt stays set");
            assertEquals("TX_CONFLICT_FWW", ((ServerException) cancelled.getSuppressed()[0]).code());
            assertEquals(
                    1,
                    engine.statements.stream()
                            .filter(statement -> statement.startsWith("BEGIN"))
                            .count());
            assertTrue(connection.isOpen(), "the rollback ran, so the connection is kept");
        }
    }

    /**
     * An interrupt that reaches the thread while it already runs an owed cleanup, as one another thread sends can,
     * cancels none of it: a statement the cleanup sends after it is sent, and one the cleanup waits for is answered
     * without a CancelRequest, and the interrupt is set again once the cleanup ended.
     */
    @Test
    void anInterruptThatArrivesDuringACleanupCancelsNoneOfIt() throws Exception {
        FakeEngine engine = new FakeEngine();
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            WireConnection wire = (WireConnection) connection;
            try {
                Outcome sent = WireConnection.withInterruptSetAside(() -> {
                    Thread.currentThread().interrupt();
                    return wire.execute(Statement.of("INSERT INTO [S].[T] ([Id]: 1)"));
                });
                assertEquals(1, sent.affectedCount());
            } finally {
                assertTrue(Thread.interrupted(), "the interrupt is set again after the cleanup");
            }
            interruptOnceRun(engine, "LATE 300");
            try {
                Outcome late = WireConnection.withInterruptSetAside(() -> wire.execute(Statement.of("LATE 300")));
                assertEquals(1, late.affectedCount());
            } finally {
                assertTrue(Thread.interrupted(), "the interrupt is set again after the cleanup");
            }
            assertEquals(0, engine.cancelRequests.get(), "no cleanup's statement was cancelled");
            assertTrue(connection.isOpen());
        }
    }

    /**
     * A rollback the transaction owes runs to its end when an interrupt reaches the thread while it waits for the
     * {@code ROLLBACK}'s answer: the {@code ROLLBACK} is not cancelled, the connection is kept, and the interrupt stays
     * set afterwards.
     */
    @Test
    void aRollbackInterruptedWhileItWaitsForItsAnswerRunsToItsEnd() throws Exception {
        FakeEngine engine = new FakeEngine();
        engine.rollbackDelayMillis = 300;
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            Transaction transaction = connection.begin();
            transaction.execute("INSERT INTO [S].[T] ([Id]: 1)");
            interruptOnceRun(engine, "ROLLBACK");
            try {
                transaction.rollback();
            } finally {
                assertTrue(Thread.interrupted(), "the interrupt stays set");
            }
            assertEquals(0, engine.cancelRequests.get(), "the ROLLBACK was not cancelled");
            assertTrue(connection.isOpen(), "the rollback ran, so the connection is kept");
            assertTrue(connection.sessionState().isEmpty());
        }
    }

    /**
     * An interrupt another thread sends at any moment of a transaction function's rollback, as a coroutine's
     * cancellation or a scope's shutdown does, before its {@code ROLLBACK} is sent, while it waits for the answer or
     * after it: over many schedules the {@code ROLLBACK} always runs uncancelled, the connection is kept and the
     * interrupt stays set.
     */
    @Test
    void anInterruptRacingARollbackNeverCancelsIt() throws Exception {
        FakeEngine engine = new FakeEngine();
        java.util.Random random = new java.util.Random(7);
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            for (int round = 0; round < 300; round++) {
                long spin = random.nextInt(1_500_000);
                Thread worker = Thread.currentThread();
                java.util.concurrent.CountDownLatch failing = new java.util.concurrent.CountDownLatch(1);
                java.util.concurrent.CountDownLatch sent = new java.util.concurrent.CountDownLatch(1);
                Thread.ofPlatform().start(() -> {
                    try {
                        failing.await();
                    } catch (InterruptedException ignored) {
                        return;
                    }
                    long until = System.nanoTime() + spin;
                    while (System.nanoTime() < until) {
                        Thread.onSpinWait();
                    }
                    worker.interrupt();
                    sent.countDown();
                });
                String called = "round " + round + ", interrupt after " + spin + " ns";
                IllegalStateException stopped = assertThrows(
                        IllegalStateException.class,
                        () -> connection.runTransaction(transaction -> {
                            transaction.execute("INSERT INTO [S].[T] ([Id]: 1)");
                            failing.countDown();
                            throw new IllegalStateException("stop");
                        }),
                        called);
                assertEquals(0, stopped.getSuppressed().length, called);
                // The interrupt may come before this wait, as one kept after the rollback, or during it.
                while (sent.getCount() > 0) {
                    try {
                        sent.await();
                    } catch (InterruptedException expected) {
                        // The interrupt this round sends.
                    }
                }
                Thread.interrupted();
                assertEquals("ROLLBACK", engine.statements.get(engine.statements.size() - 1), called);
                assertTrue(connection.isOpen(), called);
                assertTrue(connection.sessionState().isEmpty(), called);
            }
            assertEquals(0, engine.cancelRequests.get(), "no ROLLBACK was cancelled");
        }
    }

    /** Interrupts the calling thread from another once the engine ran the statement. */
    private static void interruptOnceRun(FakeEngine engine, String statement) {
        Thread waiting = Thread.currentThread();
        Thread.ofVirtual().start(() -> {
            try {
                while (!engine.statements.contains(statement)) {
                    Thread.sleep(5);
                }
            } catch (InterruptedException ignored) {
                Thread.currentThread().interrupt();
            }
            waiting.interrupt();
        });
    }

    @Test
    void anInterruptedBatchIsCancelledAndRolledBackOnItsConnection() throws Exception {
        FakeEngine engine = new FakeEngine();
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            Thread batch = Thread.currentThread();
            Thread.ofVirtual().start(() -> {
                try {
                    while (!engine.statements.contains("HANG")) {
                        Thread.sleep(5);
                    }
                } catch (InterruptedException ignored) {
                    Thread.currentThread().interrupt();
                }
                batch.interrupt();
            });
            try {
                assertThrows(
                        CancelledException.class,
                        () -> connection.batch(java.util.List.of(
                                Statement.of("INSERT INTO [S].[T] ([Id]: 1)"), Statement.of("HANG"))));
            } finally {
                assertTrue(Thread.interrupted(), "the interrupt stays set");
            }
            assertEquals("ROLLBACK", engine.statements.get(engine.statements.size() - 1));
            assertTrue(connection.isOpen());
            assertTrue(connection.sessionState().isEmpty());
        }
    }

    @Test
    void aLeaseGivenBackOnAnInterruptedThreadIsResetAndKept() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine());
                ConnectionPool pool = Mnemic.pool(server.url("shop"))) {
            Connection lease = pool.acquire();
            lease.execute("SET STATEMENT TIMEOUT '30s'");
            Thread.currentThread().interrupt();
            try {
                lease.close();
            } finally {
                assertTrue(Thread.interrupted(), "the interrupt stays set");
            }
            server.next(Frames.RESET_SESSION);
            assertEquals(new PoolStatistics(1, 0, 0, 16), pool.statistics());
            try (Connection next = pool.acquire()) {
                assertTrue(next.sessionState().isEmpty());
            }
            assertEquals(1, server.sessionsAccepted());
        }
    }

    @Test
    void aSubscriptionClosedOnAnInterruptedThreadUnsubscribes() throws Exception {
        FakeEngine engine = new FakeEngine();
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            Subscription subscription = connection.subscribe("SUBSCRIBE TO [Shop].[Orders]");
            Thread.currentThread().interrupt();
            try {
                subscription.close();
            } finally {
                assertTrue(Thread.interrupted(), "the interrupt stays set");
            }
            assertTrue(engine.statements.contains("UNSUBSCRIBE @id"));
            assertTrue(connection.isOpen());
            assertTrue(connection.sessionState().isEmpty());
        }
    }

    @Test
    void anInterruptedConnectClosesItsConnectionAndSaysSo() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine())) {
            server.answerConnect = false;
            AtomicReference<Throwable> ended = new AtomicReference<>();
            Thread connecting = Thread.ofVirtual().start(() -> {
                try (Connection connection = Mnemic.connect(server.url("shop"))) {
                    ended.set(new AssertionError("connected to " + connection));
                } catch (RuntimeException failure) {
                    ended.set(failure);
                }
            });
            while (server.received.isEmpty()
                    || (connecting.getState() != Thread.State.WAITING
                            && connecting.getState() != Thread.State.TIMED_WAITING)) {
                Thread.sleep(5);
            }
            connecting.interrupt();
            assertTrue(connecting.join(java.time.Duration.ofSeconds(20)));
            CancelledException cancelled = assertInstanceOf(CancelledException.class, ended.get());
            assertTrue(cancelled.getMessage().contains("interrupted"), cancelled.getMessage());
        }
    }

    @Test
    void aConnectOnAnInterruptedVirtualThreadOpensNothing() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine())) {
            AtomicReference<Throwable> ended = new AtomicReference<>();
            Thread connecting = Thread.ofVirtual().unstarted(() -> {
                Thread.currentThread().interrupt();
                try (Connection connection = Mnemic.connect(server.url("shop"))) {
                    ended.set(new AssertionError("connected to " + connection));
                } catch (RuntimeException failure) {
                    ended.set(failure);
                }
            });
            connecting.start();
            assertTrue(connecting.join(java.time.Duration.ofSeconds(20)));
            assertInstanceOf(CancelledException.class, ended.get());
        }
    }

    @Test
    void aThreadWaitingForANotificationStopsWhenInterrupted() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine());
                Connection connection = Mnemic.connect(server.url("shop"));
                Subscription subscription = connection.subscribe("SUBSCRIBE TO [Shop].[Orders]")) {
            AtomicReference<Throwable> ended = new AtomicReference<>();
            Thread reader = Thread.ofVirtual().start(() -> {
                try {
                    ended.set(new AssertionError(
                            "the wait ended with " + subscription.iterator().hasNext()));
                } catch (RuntimeException failure) {
                    ended.set(failure);
                }
            });
            while (reader.getState() != Thread.State.WAITING) {
                Thread.sleep(5);
            }
            reader.interrupt();
            assertTrue(reader.join(java.time.Duration.ofSeconds(20)), "the interrupt ends the wait");
            assertInstanceOf(CancelledException.class, ended.get());
            assertTrue(subscription.isOpen(), "an interrupted wait leaves the subscription to its owner");
            assertTrue(connection.isOpen());
        }
    }
}
