// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import io.mnemic.client.internal.protocol.ClientProtocol;
import io.mnemic.client.internal.protocol.Frames;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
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
        try {
            begun = connection.executeUntraced(
                    Statement.of(options.beginText()),
                    RequestOptions.builder().cancelHandle(begin).build(),
                    new WireConnection.Delivery(),
                    lease);
        } catch (MnemicException refused) {
            Stop why = stopped.get();
            if (why != null) {
                throw stoppedFailure(why, refused);
            }
            throw new BatchException(-1, List.of(), refused);
        }
        refuseGivenBack(lease);
        int failedAt = -1;
        MnemicException failure = null;
        // Every statement is sent behind the successful BEGIN; the core writes each as the pending window has room.
        for (int index = 0; index < statements.size() && stopped.get() == null; index++) {
            try {
                submitted.add(connection.submitUntraced(statements.get(index), lease));
            } catch (MnemicException refused) {
                failedAt = index;
                failure = refused;
                break;
            }
        }
        List<Outcome> outcomes = new ArrayList<>();
        if (failure == null) {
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
            if (why != null) {
                throw stoppedFailure(why, failure);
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
        UUID transaction = begun.transactionId().orElse(null);
        try {
            connection.executeUntraced(
                    COMMIT,
                    RequestOptions.builder().cancelHandle(begin).build(),
                    new WireConnection.Delivery(transaction),
                    lease);
        } catch (MnemicException answered) {
            MnemicException refused =
                    transaction == null ? answered : TransactionOutcomeUnknownException.ofCommit(answered, transaction);
            MnemicException refusal = rollback(connection, lease);
            if (refused instanceof TransactionOutcomeUnknownException) {
                // A batch's exception says that nothing committed, which an unknown outcome does not.
                throw refused;
            }
            if (Transactions.mayHaveCommitted(refused)) {
                throw inDoubt(refused);
            }
            Stop late = stopped.get();
            if (late != null && refused instanceof CancelledException) {
                throw stoppedFailure(late, refused);
            }
            throw new BatchException(statements.size(), outcomes, refused).withRollbackRefused(refusal);
        }
        return outcomes;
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
     * The connection's failure under a batch's {@code COMMIT}, written and never answered, on a connection that does not
     * report unknown commit outcomes: the same kind of exception, whose message says what running the batch again may do.
     */
    private static MnemicException inDoubt(MnemicException failure) {
        String message =
                "The connection ended before the batch's COMMIT was answered, so the outcome of the commit is unknown,"
                        + " and running the batch again may apply it twice: " + failure.getMessage();
        return failure instanceof ProtocolException fault
                ? new ProtocolException(message, fault.category(), RequestOutcome.UNKNOWN, fault)
                : new ConnectionException(message, RequestOutcome.UNKNOWN, failure);
    }

    private static MnemicException stoppedFailure(Stop why, @Nullable MnemicException cause) {
        return why == Stop.TIMED_OUT
                ? new RequestTimeoutException(
                        "The batch timed out and was stopped; nothing it sent committed.", null, cause)
                : new CancelledException("The batch was cancelled; nothing it sent committed.", null, cause);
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
