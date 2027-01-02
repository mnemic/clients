// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import org.jspecify.annotations.Nullable;

/**
 * What became of a transaction, as the server that takes writes answered.
 *
 * @param state the answer
 * @param position the position of its writes, which {@link RequestOptions.Builder#after(String)} takes; {@code null} when
 *     it did not commit or the server cannot tell it
 * @param reason why the outcome is unknown; {@code null} when it is known
 */
public record PoolTransactionOutcome(
        State state, @Nullable String position, @Nullable String reason) {
    /** What became of a transaction. */
    public enum State {
        /** It committed. */
        COMMITTED,
        /** It did not commit, and never will. */
        NOT_COMMITTED,
        /** It still runs, or its commit does. */
        RUNNING,
        /** The server cannot tell. */
        UNKNOWN
    }
}
