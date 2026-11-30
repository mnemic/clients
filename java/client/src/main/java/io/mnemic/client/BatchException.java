// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import java.io.Serial;
import java.util.List;

/**
 * A batch that stopped: the statement at {@link #index()} failed, and nothing the batch sent committed. The index is -1
 * when {@code BEGIN TRANSACTION} failed and the number of statements when {@code COMMIT} did; {@link #outcomes()}
 * holds the answers of the statements before it. The cause is the failure.
 */
public final class BatchException extends MnemicException {
    @Serial
    private static final long serialVersionUID = 1L;

    private final int index;
    private final transient List<Outcome> outcomes;
    private final MnemicException failure;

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
                        + ", and nothing it sent committed: "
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

    /** The failure that stopped the batch. */
    public MnemicException failure() {
        return failure;
    }
}
