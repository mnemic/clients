// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import java.io.Serial;
import java.time.Duration;
import java.util.Objects;
import org.jspecify.annotations.Nullable;

/**
 * Transaction functions: attempts of the work, each begun, run, settled and committed or rolled back, and run again as
 * the failure that decides the attempt says. That failure is the first of a statement the transaction sent, an error
 * the server answered or the end of the session under it, caught by the work or not; without one, the attempt's
 * {@code BEGIN}'s, the work's own or its {@code COMMIT}'s. An error of a retryable class runs the attempt again on the
 * same connection, or on another where the connection ended after it; the end of the session before {@code COMMIT} was
 * written runs it again on another connection; nothing else runs it again, nor a {@code COMMIT} whose outcome is
 * unknown, a written {@code ROLLBACK} that failed, or {@code ROLLBACK_CLEANUP_FAILED} from any statement of the attempt.
 * A source without another connection reports the failure where the attempt would need one.
 */
final class Transactions {
    private Transactions() {}

    /** A connection to run attempts on, and how to give it back. */
    interface Held {
        WireConnection connection();

        void release();
    }

    /** Where the attempts' connections come from. */
    interface Source {
        Held acquire();

        /** Whether an attempt whose connection ended runs again on another one. */
        boolean reconnects();

        /**
         * The application's lease the attempts run on, whose release ends the transaction and runs no attempt again,
         * since the lease has no connection to run one on; none for a connection or a pool.
         */
        @Nullable
        Lease lease();
    }

    /** One connection, the connection of every attempt, which runs no attempt again once it ended. */
    static Source on(WireConnection connection) {
        return on(connection, null);
    }

    /**
     * The connection of a lease, or of none, the connection of every attempt, which runs no attempt again once it ended
     * or the lease was given back.
     */
    static Source on(WireConnection connection, @Nullable Lease lease) {
        Held held = new Held() {
            @Override
            public WireConnection connection() {
                return connection;
            }

            @Override
            public void release() {}
        };
        return new Source() {
            @Override
            public Held acquire() {
                return held;
            }

            @Override
            public boolean reconnects() {
                return false;
            }

            @Override
            public @Nullable Lease lease() {
                return lease;
            }
        };
    }

    /** Where a failed attempt runs again, as its deciding failure says. */
    private enum Next {
        /** Nowhere: the failure is reported. */
        NONE,
        /** On the same connection, or on another where the connection ended after the failure. */
        SAME,
        /** On another connection, since the session ended before the {@code COMMIT} was written. */
        ANOTHER
    }

    /** An attempt that failed: what the application receives, and where the attempt runs again. */
    private static final class Failed extends Exception {
        @Serial
        private static final long serialVersionUID = 1L;

        final RuntimeException reported;
        final Next next;

        Failed(RuntimeException reported, Next next) {
            super(null, null, false, false);
            this.reported = reported;
            this.next = next;
        }
    }

    /**
     * Where an attempt runs again after its deciding failure: nowhere when it may have committed or was stopped, on
     * another connection after the end of its session, on the same one after an error of a class the policy retries.
     */
    private static Next next(
            Throwable decisive, boolean endedSession, boolean committedNothing, boolean stopped, RetryPolicy policy) {
        if (!committedNothing || stopped) {
            return Next.NONE;
        }
        if (endedSession) {
            return Next.ANOTHER;
        }
        return policy.retries(decisive) ? Next.SAME : Next.NONE;
    }

    static <T extends @Nullable Object> T run(Source source, TransactionOptions options, TransactionWork<T> work) {
        Objects.requireNonNull(work, "work");
        RetryPolicy policy = options.retry();
        @Nullable Lease lease = source.lease();
        // The connection the attempts run on, kept while it lives; none between a connection that ended and the next.
        @Nullable Held held = source.acquire();
        try {
            for (int attempt = 1; ; attempt++) {
                if (held == null) {
                    held = source.acquire();
                }
                Held current = held;
                Failed failed;
                try {
                    return attempt(current.connection(), lease, options, policy, work);
                } catch (Failed failure) {
                    failed = failure;
                }
                if (lease != null && lease.released()) {
                    // The lease was given back while the work ran: no connection is left to run an attempt on.
                    throw failed.reported;
                }
                boolean switching = failed.next == Next.ANOTHER
                        || (failed.next == Next.SAME && !current.connection().isOpen());
                boolean again = failed.next != Next.NONE && (!switching || source.reconnects());
                if (!again || attempt >= policy.attempts()) {
                    throw failed.reported;
                }
                if (switching) {
                    held = null;
                    current.release();
                }
                backoff(policy.delay(attempt), failed.reported);
            }
        } finally {
            if (held != null) {
                held.release();
            }
        }
    }

    /**
     * One attempt on a connection, or on the connection of a lease, whose release ends its transaction: its
     * {@code BEGIN} and {@code COMMIT} are refused then, and no {@code ROLLBACK} is sent.
     */
    private static <T extends @Nullable Object> T attempt(
            WireConnection connection,
            @Nullable Lease lease,
            TransactionOptions options,
            RetryPolicy policy,
            TransactionWork<T> work)
            throws Failed {
        TransactionHandle transaction;
        try {
            transaction = TransactionHandle.begin(connection, options.beginText(), true, lease);
        } catch (MnemicException refused) {
            boolean stopped = TransactionHandle.requiresRecovery(refused);
            throw new Failed(refused, next(refused, WireConnection.endsSession(refused), true, stopped, policy));
        }
        T result;
        try {
            result = work.run(transaction);
        } catch (RuntimeException thrown) {
            MnemicException failure = transaction.settle();
            if (transaction.endedByWork()) {
                // What the work ended is done, so nothing runs again, whatever failed after it.
                throw new Failed(thrown, Next.NONE);
            }
            throw rolledBack(transaction, thrown, failure, policy);
        } catch (Throwable fatal) {
            MnemicException failed = transaction.rollbackNow();
            if (failed != null) {
                fatal.addSuppressed(failed);
            }
            throw fatal;
        }
        MnemicException statementFailure = transaction.settle();
        if (transaction.endedByWork()) {
            return result;
        }
        if (statementFailure != null) {
            throw rolledBack(transaction, null, statementFailure, policy);
        }
        try {
            transaction.commitNow();
        } catch (MnemicException refused) {
            boolean stopped = transaction.rollbackNow() != null || transaction.recoveryRequired();
            throw new Failed(
                    refused, next(refused, endedBeforeCommit(refused), !mayHaveCommitted(refused), stopped, policy));
        }
        return result;
    }

    /**
     * Rolls back an attempt that failed. The first failure of a statement the transaction sent decides whether it runs
     * again, caught by the work or not: an error the server answered, or the end of the session under it, which rolled
     * the transaction back before its {@code COMMIT} was written. Without one, what the work threw decides: as the end
     * of the session when it is the very refusal the connection made because the session had already ended, and
     * otherwise by its class, so a refusal of the client's own the work catches decides nothing. The application
     * receives what the work threw, or the statement's failure when the work threw nothing, with the failure of a
     * written {@code ROLLBACK} that failed, which stops the retries whatever decided. {@code ROLLBACK_CLEANUP_FAILED}
     * from any statement stops them too: the database refuses ordinary statements until it is reopened.
     */
    private static Failed rolledBack(
            TransactionHandle transaction,
            @Nullable RuntimeException thrown,
            @Nullable MnemicException statementFailure,
            RetryPolicy policy) {
        MnemicException rollbackFailure = transaction.rollbackNow();
        RuntimeException reported = thrown != null ? thrown : Objects.requireNonNull(statementFailure);
        Throwable decisive = statementFailure != null ? statementFailure : reported;
        boolean endedSession = statementFailure != null
                ? WireConnection.endsSession(statementFailure)
                : transaction.reportsEnd(reported);
        if (thrown != null && statementFailure != null && !causes(thrown, statementFailure)) {
            thrown.addSuppressed(statementFailure);
        }
        if (rollbackFailure != null && !causes(reported, rollbackFailure)) {
            reported.addSuppressed(rollbackFailure);
        }
        boolean stopped = rollbackFailure != null || transaction.recoveryRequired() || transaction.stopped();
        return new Failed(reported, next(decisive, endedSession, true, stopped, policy));
    }

    @SuppressWarnings("ReferenceEquality") // The very failure, not an equal one, is looked for in the chain.
    private static boolean causes(Throwable failure, Throwable cause) {
        for (Throwable each = failure; each != null; each = each.getCause()) {
            if (each == cause) {
                return true;
            }
        }
        return false;
    }

    /**
     * Whether a failed {@code COMMIT} may have committed: its outcome is unknown, or it was written and the connection
     * ended before its answer came. Any other Error answering it committed nothing, and so did one the client never wrote, and one a SessionTerminated
     * notice failed: the notice fails only requests the session never started, and a session that ends rolls its
     * transaction back.
     */
    static boolean mayHaveCommitted(MnemicException failure) {
        return failure instanceof TransactionOutcomeUnknownException
                || (failure instanceof ConnectionException lost && lost.outcome() == RequestOutcome.UNKNOWN);
    }

    /**
     * Whether a failed {@code COMMIT} is the end of the session before it was written: the connection refused it
     * unwritten, or a SessionTerminated notice failed it, which the session never started.
     */
    private static boolean endedBeforeCommit(MnemicException failure) {
        return failure instanceof SessionTerminatedException
                || failure instanceof SessionEndedException
                || (failure instanceof ConnectionException lost && lost.outcome() == RequestOutcome.NOT_SENT);
    }

    private static void backoff(Duration delay, @Nullable RuntimeException last) {
        if (delay.isZero()) {
            return;
        }
        try {
            Thread.sleep(delay);
        } catch (InterruptedException interruption) {
            Thread.currentThread().interrupt();
            CancelledException cancelled = new CancelledException(
                    "The transaction function was interrupted while it waited to run its work again.",
                    null,
                    interruption);
            if (last != null) {
                cancelled.addSuppressed(last);
            }
            throw cancelled;
        }
    }
}
