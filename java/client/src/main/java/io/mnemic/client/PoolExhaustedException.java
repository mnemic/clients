// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import java.io.Serial;
import java.time.Duration;

/** An acquire found every connection of its pool leased and waited its whole acquire timeout for one. */
public final class PoolExhaustedException extends MnemicException {
    @Serial
    private static final long serialVersionUID = 1L;

    private final int maxSize;
    private final Duration waited;

    /**
     * Makes the exception of an exhausted pool.
     *
     * @param server the server and database the pool's connections reach, for the message
     * @param maxSize the pool's capacity
     * @param waited how long the acquire waited
     */
    public PoolExhaustedException(String server, int maxSize, Duration waited) {
        super(
                "Every one of the " + maxSize + " connections to " + server + " stayed leased for the " + waited
                        + " the acquire waited.",
                null);
        this.maxSize = maxSize;
        this.waited = waited;
    }

    /** The pool's capacity. */
    public int maxSize() {
        return maxSize;
    }

    /** How long the acquire waited. */
    public Duration waited() {
        return waited;
    }
}
