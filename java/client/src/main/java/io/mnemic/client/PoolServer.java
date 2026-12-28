// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import java.time.Duration;
import org.jspecify.annotations.Nullable;

/**
 * A server a {@link ConnectionPool} knows, as it was when the pool was asked.
 *
 * @param id its id in its server group; {@code null} until a server answered at its address, and for a server that belongs
 *     to none
 * @param address the address the pool reaches it at, {@code host:port}
 * @param state whether it gets new work
 * @param takesWrites whether a write goes to it now
 * @param epoch the epoch it told of last, which rises each time another server takes the writes; {@code null} when it told
 *     of no server group
 * @param staleness how far its data is behind at most; {@code null} when it told nothing of that
 * @param reason why it takes no writes, such as {@code MAINTENANCE}; {@code null} when it gave none
 * @param roundTrip the average time it takes to answer a Ping; {@code null} until one was measured
 * @param lastFailure what failed last on a connection to it; {@code null} when nothing did
 * @param lastFailureAge how long ago that was; {@code null} when nothing failed
 */
public record PoolServer(
        @Nullable String id,
        String address,
        State state,
        boolean takesWrites,
        @Nullable Long epoch,
        @Nullable Duration staleness,
        @Nullable String reason,
        @Nullable Duration roundTrip,
        @Nullable String lastFailure,
        @Nullable Duration lastFailureAge) {
    /** Whether a server gets new work. */
    public enum State {
        /** Nothing is known of it yet. */
        NEW,
        /** It answers, and gets new work. */
        UP,
        /** Something failed on a connection to it, and the pool checks it. It gets no new work meanwhile. */
        SUSPECT,
        /** It does not answer. The pool checks it again and again. */
        DOWN,
        /** It refused the user, its certificate is not trusted, or it belongs to another server group. */
        REFUSED
    }
}
