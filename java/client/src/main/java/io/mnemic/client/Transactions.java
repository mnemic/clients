// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import io.mnemic.client.internal.groups.SentAgain;
import io.mnemic.client.internal.protocol.Event;
import java.io.Serial;
import java.time.Duration;
import java.util.Objects;
import java.util.UUID;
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
 *
 * <p>On a pool that works with several servers each attempt chooses its server anew, the table of {@link SentAgain} says
 * what follows, and a {@code COMMIT} whose outcome is unknown is asked about.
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

    /** What an attempt noted for the table of several servers. */
    private static final class Tried<T extends @Nullable Object> {
        /** When it began, before its {@code BEGIN} was sent. */
        final PoolCall.Began began = PoolCall.Began.now();

        final WireConnection.Delivery begin = new WireConnection.Delivery();

        /** The request of its {@code COMMIT}, once the work returned. */
        WireConnection.@Nullable Delivery commit;

        @Nullable
        UUID transaction;

        /** What the work returned, once it did. */
        @Nullable
        T value;

        /** The failure that decided the attempt: a statement's, or without one the work's own. */
        @Nullable
        Throwable decisive;

        /** Whether that was the work's own, which says nothing about the server. */
        boolean byItself;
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
        return run(source, options, work, null);
    }

    /**
     * Runs the work, on a pool as the call says once it works with several servers.
     *
     * @param call the call on the pool whose leases the source gives; none for a connection or a lease
     */
    static <T extends @Nullable Object> T run(
            Source source, TransactionOptions options, TransactionWork<T> work, @Nullable PoolCall call) {
        Objects.requireNonNull(work, "work");
        RetryPolicy policy = options.retry();
        @Nullable Lease lease = source.lease();
        // The connection the attempts run on, kept while it lives; none between a connection that ended and the next.
        @Nullable Held held = source.acquire();
        try {
            int attempt = 1;
            while (true) {
                if (held == null) {
                    held = source.acquire();
                }
                Held current = held;
                Failed failed;
                Tried<T> tried = new Tried<>();
                boolean several = call != null && call.following();
                try {
                    return attempt(current.connection(), lease, options, policy, work, tried, several);
                } catch (Failed failure) {
                    failed = failure;
                }
                if (several && call != null && current instanceof Lease leased) {
                    held = null;
                    PoolCall.noteEnd(leased.member());
                    current.release();
                    switch (follows(call, failed, tried, policy, attempt, leased.member())) {
                        case RETURN -> {
                            return returned(tried);
                        }
                        case AGAIN -> attempt++;
                        default -> {
                            // Nothing of the attempt was written, so it counts as none.
                        }
                    }
                    continue;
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
                attempt++;
            }
        } finally {
            if (held != null) {
                held.release();
            }
        }
    }

    @SuppressWarnings("NullAway") // The work's own value, null where it returned null.
    private static <T extends @Nullable Object> T returned(Tried<T> tried) {
        return tried.value;
    }

    /**
     * What follows an attempt that failed on one of several servers, once it paused: another attempt, one that counts or not,
     * or the return of the work's value, since its transaction committed. Any other end is thrown.
     */
    private static SentAgain.Next follows(
            PoolCall call,
            Failed failed,
            Tried<?> tried,
            RetryPolicy policy,
            int attempt,
            ServerConnections.Member member) {
        SentAgain.Attempt ended = ended(failed, tried);
        SentAgain.Next next = ended == null ? SentAgain.Next.FAIL : SentAgain.after(SentAgain.Work.TRANSACTION, ended);
        RuntimeException reported = failed.reported;
        UUID transaction = tried.transaction;
        if (next == SentAgain.Next.SETTLE && transaction != null && reported instanceof MnemicException lost) {
            next = call.settle(transaction, tried.began);
            if (next == SentAgain.Next.RETURN) {
                return next;
            }
            if (next != SentAgain.Next.AGAIN) {
                throw TransactionOutcomeUnknownException.unsettled(lost, transaction);
            }
            reported = TransactionOutcomeUnknownException.notCommitted(lost);
        } else if (next == SentAgain.Next.AGAIN && failed.next == Next.NONE) {
            // The policy retries less than the table, or the attempt was stopped.
            throw reported;
        }
        if (next == SentAgain.Next.UNCOUNTED) {
            call.notWritten(member);
            return next;
        }
        if (next != SentAgain.Next.AGAIN
                || attempt >= policy.attempts()
                || Thread.currentThread().isInterrupted()) {
            throw reported;
        }
        boolean keeps = ended != null && (tried.byItself || SentAgain.keepsServer(ended.errorClass()));
        call.again(reported, keeps ? null : member, policy.delay(attempt).toMillis());
        return next;
    }

    /** How an attempt ended, for the table; {@code null} when it speaks of no such end. */
    private static SentAgain.@Nullable Attempt ended(Failed failed, Tried<?> tried) {
        WireConnection.Delivery commit = tried.commit;
        if (commit != null && commit.terminal() != null) {
            return ended(commit.terminal(), true);
        }
        if (commit != null && commit.refusedOnEnd()) {
            // The session ended before the COMMIT was written, and rolled the transaction back.
            return ended(SentAgain.End.NOT_RUN, null, false);
        }
        if (tried.transaction == null) {
            return tried.begin.refusedOnEnd()
                    ? ended(SentAgain.End.NOT_WRITTEN, null, false)
                    : ended(tried.begin.terminal(), false);
        }
        if (failed.next == Next.ANOTHER) {
            return ended(SentAgain.End.NOT_RUN, null, false);
        }
        return tried.decisive instanceof ServerException answered
                ? ended(SentAgain.End.ANSWERED, answered.errorClass(), false)
                : null;
    }

    private static SentAgain.@Nullable Attempt ended(Event.@Nullable Terminal terminal, boolean commit) {
        return switch (terminal) {
            case Event.RequestFailed lost
            when !lost.written() ->
                // A transaction was written once its BEGIN was.
                ended(commit ? SentAgain.End.NOT_RUN : SentAgain.End.NOT_WRITTEN, null, false);
            case Event.RequestFailed lost ->
                ended(
                        lost.error() instanceof ConnectionException ? SentAgain.End.LOST : SentAgain.End.NOT_RUN,
                        null,
                        commit);
            case Event.ErrorFrame error ->
                new SentAgain.Attempt(
                        SentAgain.End.ANSWERED,
                        error.errorClass(),
                        commit ? error.outcomeUnknown() : Boolean.FALSE,
                        false,
                        false,
                        commit);
            case null, default -> null;
        };
    }

    private static SentAgain.Attempt ended(SentAgain.End how, @Nullable ErrorClass errorClass, boolean commit) {
        return new SentAgain.Attempt(how, errorClass, errorClass == null ? null : false, false, false, commit);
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
            TransactionWork<T> work,
            Tried<T> tried,
            boolean several)
            throws Failed {
        TransactionHandle transaction;
        try {
            transaction = TransactionHandle.begin(connection, options.beginText(), true, lease, tried.begin);
            tried.transaction = transaction.id();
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
            // The attempt is rolled back first, so the work's own failure decides wherever it came from.
            tried.decisive = failure != null ? failure : thrown;
            tried.byItself = failure == null && !transaction.reportsEnd(thrown);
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
            tried.decisive = statementFailure;
            throw rolledBack(transaction, null, statementFailure, policy);
        }
        tried.value = result;
        WireConnection.Delivery commit = several
                ? WireConnection.Delivery.settled(transaction.id())
                : new WireConnection.Delivery(transaction.id());
        tried.commit = commit;
        try {
            transaction.commitNow(commit);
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
