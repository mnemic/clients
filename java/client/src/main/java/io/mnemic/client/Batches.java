// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import io.mnemic.client.internal.protocol.ClientProtocol;
import io.mnemic.client.internal.protocol.Event;
import io.mnemic.client.internal.protocol.Frames;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.Set;
import java.util.UUID;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.atomic.AtomicReference;
import org.jspecify.annotations.Nullable;

/**
 * Batches, by the requests page's recipe: {@code BEGIN TRANSACTION} and its answer, every statement sent behind it as
 * the pending-request window has room, the answers read in order, and {@code COMMIT} once all succeeded. At the first
 * failure, or when the batch is stopped, the statements not written yet are withdrawn, those written and unanswered
 * cancelled and their answers read, and the transaction rolled back. A batch is one operation for telemetry.
 *
 * <p>A failed read leaves a transaction to commit, so a statement of the list that ends what the session holds or begins
 * another, a boundary, is written only once every statement in front of it succeeded, and nothing behind it before it did.
 * While the session holds no transaction it began, a statement commits by itself and none is written before the one in
 * front of it succeeded. So nothing of a batch ever runs behind a statement of it that failed.
 */
final class Batches {
    private static final Statement COMMIT = Statement.of("COMMIT");
    private static final Statement ROLLBACK = Statement.of("ROLLBACK");

    private Batches() {}

    /** Why a batch was stopped before its {@code COMMIT} was written. */
    private enum Stop {
        CANCELLED,
        TIMED_OUT
    }

    /**
     * The first words of the statements known to do all they do in their transaction. A {@code COMMIT} saves what came before
     * it, what follows a {@code ROLLBACK} commits by itself, and others, such as {@code GRANT} or a server plugin's, commit
     * beside the transaction. No list of those stays complete.
     */
    private static final Set<String> TAKEN_BACK =
            Set.of("FROM", "WITH", "INSERT", "UPDATE", "REPLACE", "DELETE", "SEAL", "UNSEAL");

    /** Whether nothing of the batch can stay when its session ends before its {@code COMMIT}, as far as its texts tell. */
    static boolean leavesNothingBehind(List<Statement> statements) {
        return statements.stream()
                .map(statement -> MqlLexer.leadingKeyword(statement.text()))
                .allMatch(word -> word != null && TAKEN_BACK.contains(word));
    }

    /** What a statement of a batch does to what the session holds, by its first word. */
    private enum Kind {
        /** It works in the transaction, or by itself when there is none. */
        WORK,
        /** {@code BEGIN} and {@code JOIN}: it opens a transaction or a migration. */
        BEGINS,
        /** {@code ROLLBACK} and {@code ABORT}: it ends one, of which nothing stays. */
        ENDS,
        /** {@code COMMIT}: it ends one and saves it. */
        COMMITS;

        static Kind of(Statement statement) {
            return switch (MqlLexer.leadingKeyword(statement.text())) {
                case "BEGIN", "JOIN" -> BEGINS;
                case "ROLLBACK", "ABORT" -> ENDS;
                case "COMMIT" -> COMMITS;
                case null, default -> WORK;
            };
        }
    }

    /** How far the statements of a batch came. */
    private static final class Progress {
        private final List<Kind> kinds;

        /** Whether no statement is a boundary, so that all of them go out behind the {@code BEGIN} at once. */
        final boolean whole;

        /** The statements handed to the connection, which another thread cancels when it stops the batch. */
        final List<Object> submitted = new CopyOnWriteArrayList<>();

        /** The answers of the statements that succeeded, up to the first that did not. */
        final List<Outcome> outcomes = new ArrayList<>();

        /** What the session held by the last of the answers. */
        private SessionState holds = SessionState.of(0);

        /** Whether a {@code COMMIT} of the list, or a statement that commits by itself, succeeded, which stays saved. */
        boolean saved;

        /**
         * Whether the batch began a transaction or a migration that no statement of it ended, by the answer to the last of
         * its boundaries. What a later answer reports may be what another caller of the connection began behind that one.
         */
        private boolean open;

        /** The transaction the batch began last. */
        private @Nullable UUID own;

        Progress(List<Statement> statements) {
            kinds = statements.stream().map(Kind::of).toList();
            whole = kinds.stream().allMatch(Kind.WORK::equals);
        }

        void begun(Outcome begin) {
            holds = begin.sessionState();
            open = true;
            own = begin.transactionId().orElse(null);
        }

        void answered(Outcome outcome) {
            Kind kind = kinds.get(outcomes.size());
            // One inside the batch's transaction that commits beside it, as a GRANT does, is not known by its answer.
            saved |= kind == Kind.COMMITS || (!whole && kind == Kind.WORK && holdsNothing());
            outcomes.add(outcome);
            holds = outcome.sessionState();
            if (kind == Kind.BEGINS) {
                begun(outcome);
            } else if (kind != Kind.WORK) {
                open = !holdsNothing();
            }
        }

        /**
         * Whether what the session holds is the batch's own to roll back. Behind a {@code COMMIT} of the batch another caller
         * of the connection may have begun a transaction.
         *
         * @param held the transaction the session holds by the last answer; {@code null} for none and for a migration
         */
        boolean holdsOwn(@Nullable UUID held) {
            return open && (held == null || held.equals(own));
        }

        private boolean holdsNothing() {
            return !holds.holdsTransaction() && !holds.holdsJoinedTransaction() && !holds.holdsMigration();
        }

        /** Whether the next statement may be written now, with those in front of it answered or not. */
        boolean mayGo() {
            int next = submitted.size();
            return whole
                    || next == outcomes.size()
                    || (open
                            && holds.holdsTransaction()
                            && kinds.get(next) == Kind.WORK
                            && kinds.get(next - 1) == Kind.WORK);
        }

        /**
         * Whether the list itself ended the last that it opened, so that the client has nothing left to commit, also when a
         * statement behind that ran in a transaction another caller began.
         */
        boolean endedItself() {
            return !open;
        }

        /**
         * Whether the statement behind the answers may be saved though it is never answered: it works outside every
         * transaction and migration of the batch's, which the end of the connection would roll back.
         */
        boolean savesWithoutAnswer() {
            return !whole
                    && kinds.get(outcomes.size()) == Kind.WORK
                    && !(open && (holds.holdsTransaction() || holds.holdsMigration()));
        }

        /** Whether the statement at an index is a {@code COMMIT}. */
        boolean commits(int index) {
            return kinds.get(index) == Kind.COMMITS;
        }
    }

    static List<Outcome> run(WireConnection connection, List<Statement> statements, BatchOptions options) {
        return run(connection, statements, options, null);
    }

    /**
     * Runs a batch on a connection, or on the connection of a lease, whose release refuses the statement or the
     * {@code COMMIT} the batch would send next and leaves its {@code ROLLBACK} to the pool's reset.
     */
    static List<Outcome> run(
            WireConnection connection, List<Statement> statements, BatchOptions options, @Nullable Lease lease) {
        if (statements.isEmpty()) {
            // An empty batch sends nothing, not even its BEGIN, yet is reported as a batch of size 0.
            var operation = connection.startBatch(statements);
            if (operation != null) {
                operation.end(null);
            }
            return List.of();
        }
        // A batch the client refuses before sending it is an operation too, which telemetry reports as refused.
        var operation = connection.startBatch(statements);
        try {
            // Every statement is checked before anything is sent, so a batch the client cannot send sends nothing.
            for (int index = 0; index < statements.size(); index++) {
                Statement statement = statements.get(index);
                try {
                    byte[] body =
                            Frames.executeMql(1, statement.text(), statement.parameters(), Frames.ExecuteOptions.NONE);
                    if (body.length + 1L > ClientProtocol.MAX_LENGTH) {
                        throw new IllegalArgumentException("It does not fit a frame.");
                    }
                } catch (IllegalArgumentException refused) {
                    throw new IllegalArgumentException(
                            "Statement " + index + " of the batch: " + refused.getMessage(), refused);
                }
            }
            CancelHandle handle = options.cancelHandle().orElse(null);
            if (handle != null && handle.isCancelled()) {
                throw new CancelledException(
                        "The batch's cancel handle was cancelled before it began; nothing was sent.", null, null);
            }
            if (Thread.currentThread().isInterrupted()) {
                throw new CancelledException(
                        "The thread was interrupted before the batch began; nothing was sent.",
                        null,
                        new InterruptedException());
            }
            List<Outcome> outcomes = batch(connection, statements, options, handle, lease);
            if (operation != null) {
                operation.end(null);
            }
            return outcomes;
        } catch (RuntimeException failure) {
            if (operation != null) {
                operation.end(failure instanceof BatchException stopped ? stopped.failure() : failure);
            }
            throw failure;
        }
    }

    private static List<Outcome> batch(
            WireConnection connection,
            List<Statement> statements,
            BatchOptions options,
            @Nullable CancelHandle handle,
            @Nullable Lease lease) {
        AtomicReference<@Nullable Stop> stopped = new AtomicReference<>();
        Progress progress = new Progress(statements);
        CancelHandle begin = new CancelHandle();
        Runnable stop = () -> {
            begin.cancel();
            connection.cancelSubmitted(List.copyOf(progress.submitted));
        };
        Runnable detach = handle == null
                ? () -> {}
                : handle.attach(() -> {
                    stopped.compareAndSet(null, Stop.CANCELLED);
                    stop.run();
                });
        Thread timer = null;
        Duration timeout = options.timeout().orElse(null);
        if (timeout != null) {
            timer = Thread.ofVirtual().start(() -> {
                try {
                    Thread.sleep(timeout);
                    stopped.compareAndSet(null, Stop.TIMED_OUT);
                    stop.run();
                } catch (InterruptedException finished) {
                    // The batch ended before its timeout.
                }
            });
        }
        try {
            return stages(connection, statements, options, stopped, progress, begin, lease);
        } catch (Lease.GivenBack ended) {
            if (!progress.saved) {
                throw ended;
            }
            int index = progress.outcomes.size();
            throw new BatchException(
                    index,
                    progress.outcomes,
                    new ConnectionException(
                            "The lease was given back while its batch ran.",
                            index < progress.submitted.size() ? RequestOutcome.UNKNOWN : RequestOutcome.NOT_SENT,
                            ended));
        } finally {
            detach.run();
            if (timer != null) {
                timer.interrupt();
            }
        }
    }

    private static List<Outcome> stages(
            WireConnection connection,
            List<Statement> statements,
            BatchOptions options,
            AtomicReference<@Nullable Stop> stopped,
            Progress progress,
            CancelHandle begin,
            @Nullable Lease lease) {
        refuseGivenBack(lease);
        Outcome begun;
        WireConnection.Delivery beginning = new WireConnection.Delivery();
        try {
            begun = connection.executeUntraced(
                    Statement.of(options.beginText()),
                    RequestOptions.builder().cancelHandle(begin).build(),
                    beginning,
                    lease);
        } catch (MnemicException refused) {
            Stop why = stopped.get();
            if (why != null) {
                throw stoppedFailure(why, refused, List.of(), false);
            }
            if (refused instanceof CancelledException) {
                // An interrupt, which stops the batch as its options do.
                throw refused;
            }
            BatchException failed = new BatchException(-1, List.of(), refused);
            boolean unwritten = beginning.refusedOnEnd()
                    || (beginning.terminal() instanceof Event.RequestFailed lost && !lost.written());
            throw unwritten ? failed.withNothingWritten() : failed;
        }
        refuseGivenBack(lease);
        progress.begun(begun);
        List<Object> submitted = progress.submitted;
        List<Outcome> outcomes = progress.outcomes;
        List<WireConnection.Delivery> deliveries = new ArrayList<>();
        int failedAt = -1;
        MnemicException failure = null;
        while (failure == null && outcomes.size() < statements.size()) {
            // The core writes what is sent here as the pending window has room.
            while (submitted.size() < statements.size() && stopped.get() == null && progress.mayGo()) {
                Statement statement = statements.get(submitted.size());
                WireConnection.Delivery delivery = new WireConnection.Delivery();
                try {
                    submitted.add(connection.submitUntraced(statement, delivery, lease));
                    deliveries.add(delivery);
                } catch (MnemicException refused) {
                    failedAt = submitted.size();
                    failure = refused;
                    break;
                }
                if (stopped.get() != null) {
                    // The stop may have looked at the statements sent before this one was among them.
                    connection.cancelSubmitted(List.copyOf(submitted));
                }
            }
            if (outcomes.size() == submitted.size()) {
                break;
            }
            if (failure != null && !WireConnection.endsSession(failure)) {
                break;
            }
            // A session that ends while the batch is sent refuses a statement behind the one it failed first.
            int until = failure == null ? outcomes.size() + 1 : submitted.size();
            while (outcomes.size() < until) {
                try {
                    progress.answered(connection.outcomeOf(submitted.get(outcomes.size())));
                } catch (MnemicException failed) {
                    failedAt = outcomes.size();
                    failure = failed;
                    break;
                }
            }
        }
        Stop why = stopped.get();
        boolean done = failure == null && outcomes.size() == statements.size();
        if (done && progress.endedItself()) {
            return outcomes;
        }
        if (!done || why != null) {
            // A CancelRequest for every statement written and unanswered, the unwritten withdrawn, their answers read.
            List<Object> unanswered = List.copyOf(submitted.subList(outcomes.size(), submitted.size()));
            connection.cancelSubmitted(unanswered);
            for (Object request : unanswered) {
                connection.awaitSettled(request);
            }
            if (failedAt > outcomes.size()) {
                // A statement was refused, as an interrupt refuses one, while those in front of it still ran.
                failedAt = answeredMeanwhile(connection, progress, unanswered);
            }
            MnemicException refusal = rollback(connection, lease, progress);
            ConnectionException lost = null;
            if (failure == null) {
                failedAt = outcomes.size();
            } else if (failedAt < deliveries.size()) {
                lost = neverAnswered(deliveries.get(failedAt));
                if (lost != null && progress.commits(failedAt)) {
                    throw inDoubt(lost, "a COMMIT among the batch's statements");
                }
            }
            if (lost != null && progress.savesWithoutAnswer()) {
                // It may be saved, which a cancellation would hide.
                failure = lost;
            } else if (why != null && !(failure instanceof TransactionOutcomeUnknownException)) {
                // An answer in doubt is told as itself, since a cancellation says that nothing took effect.
                failure = stoppedFailure(why, failure, statements, progress.saved);
            }
            if (failure == null) {
                failure = new ConnectionException(
                        "The batch stopped before every statement was sent.", RequestOutcome.NOT_SENT, null);
            }
            if (failure instanceof CancelledException cancelled && !progress.saved) {
                throw cancelled;
            }
            throw new BatchException(failedAt, outcomes, failure).withRollbackRefused(refusal);
        }
        refuseGivenBack(lease);
        UUID last = connection.heldTransaction();
        try {
            connection.executeUntraced(
                    COMMIT,
                    RequestOptions.builder().cancelHandle(begin).build(),
                    new WireConnection.Delivery(last),
                    lease);
        } catch (MnemicException answered) {
            MnemicException refused =
                    last == null ? answered : TransactionOutcomeUnknownException.ofCommit(answered, last);
            MnemicException refusal = rollback(connection, lease, progress);
            MnemicException unknown = unknown(refused);
            if (unknown != null) {
                throw unknown;
            }
            if (refused instanceof CancelledException) {
                // Without a stop of the options it is an interrupt, before the COMMIT was written or under it.
                Stop late = stopped.get();
                refused = stoppedFailure(late == null ? Stop.CANCELLED : late, refused, statements, progress.saved);
                if (!progress.saved) {
                    throw refused;
                }
            }
            throw new BatchException(statements.size(), outcomes, refused).withRollbackRefused(refusal);
        }
        return outcomes;
    }

    /**
     * Notes the answers of statements that were still unanswered when the one behind them was refused, up to the first that
     * did not succeed, whose index it returns.
     */
    private static int answeredMeanwhile(WireConnection connection, Progress progress, List<Object> settled) {
        try {
            for (Object request : settled) {
                progress.answered(connection.outcomeOf(request));
            }
        } catch (MnemicException failed) {
            // The refusal that stopped the batch is reported; this is where the answers end.
        }
        return progress.outcomes.size();
    }

    /** The connection's failure under a statement that was written and never answered; {@code null} for any other. */
    private static @Nullable ConnectionException neverAnswered(WireConnection.Delivery delivery) {
        return delivery.terminal() instanceof Event.RequestFailed failed
                        && failed.written()
                        && failed.error() instanceof ConnectionException lost
                ? lost
                : null;
    }

    /**
     * Refuses what a batch would send next once the lease it runs on was given back, whose connection may already be
     * the next holder's; the pool's reset rolled the batch's transaction back.
     */
    private static void refuseGivenBack(@Nullable Lease lease) {
        if (lease != null && lease.released()) {
            throw Lease.givenBack();
        }
    }

    /**
     * What a batch throws when its last {@code COMMIT} may have committed, since a batch's exception says that nothing did;
     * {@code null} when its failure says that it did not.
     */
    private static @Nullable MnemicException unknown(MnemicException failure) {
        if (failure instanceof TransactionOutcomeUnknownException) {
            return failure;
        }
        return Transactions.mayHaveCommitted(failure) ? inDoubt(failure, "the batch's COMMIT") : null;
    }

    /**
     * The connection's failure under a batch's {@code COMMIT} or one among its statements, written and never answered, where
     * no transaction is named: the same kind of exception, whose message says what running the batch again may do.
     */
    private static MnemicException inDoubt(MnemicException failure, String commit) {
        String message = "The connection ended before " + commit
                + " was answered, so the outcome of the commit is unknown, and running the batch again may apply it twice: "
                + failure.getMessage();
        return failure instanceof ProtocolException fault
                ? new ProtocolException(message, fault.category(), RequestOutcome.UNKNOWN, fault)
                : new ConnectionException(message, RequestOutcome.UNKNOWN, failure);
    }

    /**
     * The cancellation or the timeout of a batch its caller stopped.
     *
     * @param sent the statements of which some may have been sent
     * @param saved whether one of them is known to have saved something, which the batch's exception then holds
     */
    private static MnemicException stoppedFailure(
            Stop why, @Nullable MnemicException cause, List<Statement> sent, boolean saved) {
        String left = leavesNothingBehind(sent)
                ? "nothing it sent committed"
                : saved
                        ? "what its statements committed before that stays"
                        : "nothing it sent committed but what a statement commits by itself";
        return why == Stop.TIMED_OUT
                ? new RequestTimeoutException("The batch timed out and was stopped; " + left + ".", null, cause)
                : new CancelledException("The batch was cancelled; " + left + ".", null, cause);
    }

    /**
     * Rolls back what the session holds of the batch, a transaction or a migration; a rollback that fails closes the
     * connection, whose end rolls it back. On a lease given back nothing is sent: the pool's reset rolled the transaction
     * back. Nor is anything while the session holds what another caller of the connection began.
     *
     * @return the error the {@code ROLLBACK} was answered with, or {@code null}, also when it was lost with its connection
     */
    private static @Nullable MnemicException rollback(
            WireConnection connection, @Nullable Lease lease, Progress progress) {
        if ((lease != null && lease.released())
                || !connection.isOpen()
                || !progress.holdsOwn(connection.heldTransaction())
                || !(connection.sessionState().holdsTransaction()
                        || connection.sessionState().holdsMigration())) {
            return null;
        }
        try {
            WireConnection.withInterruptSetAside(() ->
                    connection.executeUntraced(ROLLBACK, RequestOptions.none(), new WireConnection.Delivery(), lease));
        } catch (Lease.GivenBack refused) {
            // Given back while the ROLLBACK was on its way: the pool's reset rolled back, on a connection no longer
            // ours.
        } catch (MnemicException failed) {
            connection.close();
            return WireConnection.endsSession(failed) ? null : failed;
        }
        return null;
    }
}
