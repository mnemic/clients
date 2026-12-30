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

    private static boolean commits(Statement statement) {
        return "COMMIT".equals(MqlLexer.leadingKeyword(statement.text()));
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
        List<Object> submitted = new CopyOnWriteArrayList<>();
        CancelHandle begin = new CancelHandle();
        Runnable stop = () -> {
            begin.cancel();
            connection.cancelSubmitted(List.copyOf(submitted));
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
            return stages(connection, statements, options, stopped, submitted, begin, lease);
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
            List<Object> submitted,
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
                throw stoppedFailure(why, refused, true);
            }
            BatchException failed = new BatchException(-1, List.of(), refused);
            boolean unwritten = beginning.refusedOnEnd()
                    || (beginning.terminal() instanceof Event.RequestFailed lost && !lost.written());
            throw unwritten ? failed.withNothingWritten() : failed;
        }
        refuseGivenBack(lease);
        List<WireConnection.Delivery> deliveries = new ArrayList<>();
        int failedAt = -1;
        MnemicException failure = null;
        // Every statement is sent behind the successful BEGIN; the core writes each as the pending window has room.
        for (int index = 0; index < statements.size() && stopped.get() == null; index++) {
            Statement statement = statements.get(index);
            WireConnection.Delivery delivery = new WireConnection.Delivery();
            try {
                submitted.add(connection.submitUntraced(statement, delivery, lease));
                deliveries.add(delivery);
            } catch (MnemicException refused) {
                failedAt = index;
                failure = refused;
                break;
            }
        }
        List<Outcome> outcomes = new ArrayList<>();
        // A session that ends while the batch is sent refuses a statement behind the one it failed first.
        if (failure == null || WireConnection.endsSession(failure)) {
            for (int index = 0; index < submitted.size(); index++) {
                try {
                    outcomes.add(connection.outcomeOf(submitted.get(index)));
                } catch (MnemicException refused) {
                    failedAt = index;
                    failure = refused;
                    break;
                }
            }
        }
        Stop why = stopped.get();
        if (failure != null || why != null || outcomes.size() < statements.size()) {
            // A CancelRequest for every statement written and unanswered, the unwritten withdrawn, their answers read.
            List<Object> unanswered =
                    List.copyOf(submitted.subList(Math.min(outcomes.size(), submitted.size()), submitted.size()));
            connection.cancelSubmitted(unanswered);
            for (Object request : unanswered) {
                connection.awaitSettled(request);
            }
            MnemicException refusal = rollback(connection, lease);
            ConnectionException lost = lostCommit(statements, deliveries, failedAt);
            if (failure != null && lost != null) {
                throw inDoubt(lost, "a COMMIT among the batch's statements");
            }
            // An answer in doubt is told as itself, since a cancellation says that nothing took effect.
            if (why != null && !(failure instanceof TransactionOutcomeUnknownException)) {
                throw stoppedFailure(why, failure, leavesNothingBehind(statements));
            }
            if (failure instanceof CancelledException cancelled) {
                throw cancelled;
            }
            if (failure == null) {
                failure = new ConnectionException(
                        "The batch stopped before every statement was sent.", RequestOutcome.NOT_SENT, null);
                failedAt = outcomes.size();
            }
            throw new BatchException(failedAt, outcomes, failure).withRollbackRefused(refusal);
        }
        refuseGivenBack(lease);
        UUID last = heldAfter(begun, outcomes);
        try {
            connection.executeUntraced(
                    COMMIT,
                    RequestOptions.builder().cancelHandle(begin).build(),
                    new WireConnection.Delivery(last),
                    lease);
        } catch (MnemicException answered) {
            MnemicException refused =
                    last == null ? answered : TransactionOutcomeUnknownException.ofCommit(answered, last);
            MnemicException refusal = rollback(connection, lease);
            MnemicException unknown = unknown(refused);
            if (unknown != null) {
                throw unknown;
            }
            Stop late = stopped.get();
            if (late != null && refused instanceof CancelledException) {
                throw stoppedFailure(late, refused, leavesNothingBehind(statements));
            }
            throw new BatchException(statements.size(), outcomes, refused).withRollbackRefused(refusal);
        }
        return outcomes;
    }

    /**
     * The transaction the session holds once it answered the batch's {@code BEGIN TRANSACTION} and its statements, which the
     * last {@code COMMIT} ends, as the answers report it; {@code null} when it holds none it began, or none they name.
     */
    private static @Nullable UUID heldAfter(Outcome begun, List<Outcome> outcomes) {
        UUID held = begun.transactionId().orElse(null);
        for (Outcome outcome : outcomes) {
            held = outcome.sessionState().holdsTransaction()
                    ? outcome.transactionId().orElse(held)
                    : null;
        }
        return held;
    }

    /**
     * The failure of the first {@code COMMIT} from the statement the batch stopped at on that was written and never answered,
     * or {@code null}. It is {@code null} too when an error the server answered stopped the batch, which aborted its
     * transaction. The server may have run that {@code COMMIT} also when the batch stopped at a statement in front of it,
     * whose answer was lost first or whose rows ended early for its caller's cancellation.
     */
    private static @Nullable ConnectionException lostCommit(
            List<Statement> statements, List<WireConnection.Delivery> deliveries, int failedAt) {
        for (int index = Math.max(failedAt, 0); index < deliveries.size(); index++) {
            Event.Terminal terminal = deliveries.get(index).terminal();
            if (index == failedAt && terminal instanceof Event.ErrorFrame) {
                return null;
            }
            if (commits(statements.get(index))
                    && terminal instanceof Event.RequestFailed failed
                    && failed.written()
                    && failed.error() instanceof ConnectionException lost) {
                return lost;
            }
        }
        return null;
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

    private static MnemicException stoppedFailure(Stop why, @Nullable MnemicException cause, boolean leftNothing) {
        String left = leftNothing
                ? "nothing it sent committed"
                : "nothing it sent committed but what a statement commits by itself";
        return why == Stop.TIMED_OUT
                ? new RequestTimeoutException("The batch timed out and was stopped; " + left + ".", null, cause)
                : new CancelledException("The batch was cancelled; " + left + ".", null, cause);
    }

    /**
     * Rolls back what the session holds; a rollback that fails closes the connection, whose end rolls it back. On a
     * lease given back nothing is sent: the pool's reset rolled the transaction back.
     *
     * @return the error the {@code ROLLBACK} was answered with, or {@code null}, also when it was lost with its connection
     */
    private static @Nullable MnemicException rollback(WireConnection connection, @Nullable Lease lease) {
        if ((lease != null && lease.released())
                || !connection.isOpen()
                || !connection.sessionState().holdsTransaction()) {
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
