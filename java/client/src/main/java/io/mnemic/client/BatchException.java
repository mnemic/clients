// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import java.io.Serial;
import java.util.List;
import org.jspecify.annotations.Nullable;

/**
 * A batch that stopped: the statement at {@link #index()} failed, and nothing the batch sent committed but what a statement
 * commits by itself, such as a {@code COMMIT} or a {@code GRANT} in the batch. The index is -1 when
 * {@code BEGIN TRANSACTION} failed and the number of statements when {@code COMMIT} did; {@link #outcomes()} holds the
 * answers of the statements before it. The cause is the failure.
 *
 * <p>When a {@code COMMIT} among those answers succeeded, or a statement that ran outside a transaction, what it saved stays,
 * and running the batch again would save it twice, whatever {@link #failure()} is: a batch that is cancelled or times out
 * after that is this exception too, with the cancellation as its failure. A statement outside a transaction whose own answer
 * was lost may have been saved as well, so the failure is then the connection's, also for a batch its caller stopped.
 *
 * <p>A {@code COMMIT} of the client's whose outcome it cannot know is no such exception: the batch then throws a
 * {@link TransactionOutcomeUnknownException}, which names the transaction that {@code COMMIT} was sent into, or, for one
 * written and never answered on a connection that does not report unknown commit outcomes, the connection's failure, whose
 * message says that the batch may have committed. Nor is a {@code COMMIT} among the statements that was written and never
 * answered: it is that failure of the connection on every connection, since what stands behind it is not saved and its
 * transaction says nothing of the batch.
 */
public final class BatchException extends MnemicException {
    @Serial
    private static final long serialVersionUID = 1L;

    private final int index;
    private final transient List<Outcome> outcomes;
    private final MnemicException failure;
    private boolean rollbackRefused;
    private boolean nothingWritten;

    /**
     * Makes the exception of a batch that stopped.
     *
     * @param index the statement that failed: -1 for {@code BEGIN TRANSACTION}, the statement count for {@code COMMIT}
     * @param outcomes the answers of the statements before it
     * @param cause the failure
     */
    public BatchException(int index, List<Outcome> outcomes, MnemicException cause) {
        super(
                "The batch stopped at "
                        + (index < 0 ? "BEGIN TRANSACTION" : "statement " + index)
                        + ": "
                        + cause.getMessage(),
                cause);
        this.index = index;
        this.outcomes = List.copyOf(outcomes);
        this.failure = cause;
    }

    /** The statement that failed: -1 for {@code BEGIN TRANSACTION}, the number of statements for {@code COMMIT}. */
    public int index() {
        return index;
    }

    /** The answers of the statements before the one that failed. */
    public List<Outcome> outcomes() {
        return outcomes;
    }

    /** Holds the error the batch's {@code ROLLBACK} was answered with, if any, after which nothing of it runs again. */
    BatchException withRollbackRefused(@Nullable MnemicException refusal) {
        if (refusal != null) {
            rollbackRefused = true;
            addSuppressed(refusal);
        }
        return this;
    }

    /** Notes that the connection ended before anything of the batch was written. */
    BatchException withNothingWritten() {
        nothingWritten = true;
        return this;
    }

    /** Whether the connection ended before anything of the batch was written. */
    boolean nothingWritten() {
        return nothingWritten;
    }

    /** Whether the server answered the batch's {@code ROLLBACK} with an error. */
    boolean rollbackRefused() {
        return rollbackRefused;
    }

    /** The failure that stopped the batch. */
    public MnemicException failure() {
        return failure;
    }
}
