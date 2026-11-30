// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import java.io.Serial;
import java.util.Collections;
import java.util.IdentityHashMap;
import java.util.Optional;
import java.util.Set;
import org.jspecify.annotations.Nullable;

/**
 * A request the caller cancelled, by a {@link CancelHandle}, by interrupting the thread that waited for it or by closing
 * its rows early, whose answer the server settled as cancellation. A statement that completed before the cancel took
 * effect is reported with its result instead, never with this exception, so a write that committed is never reported
 * as cancelled.
 */
public class CancelledException extends MnemicException {
    @Serial
    private static final long serialVersionUID = 1L;

    private final @Nullable SessionState sessionState;

    /**
     * Makes the exception of a cancelled request.
     *
     * @param message what was cancelled and why
     * @param sessionState what the session held once the request settled, when its answer said
     * @param cause what caused the cancellation, such as an {@link InterruptedException}, or the server's error
     */
    public CancelledException(String message, @Nullable SessionState sessionState, @Nullable Throwable cause) {
        super(message, cause);
        this.sessionState = sessionState;
    }

    /** What the session held once the request settled, when its answer said. */
    public Optional<SessionState> sessionState() {
        return Optional.ofNullable(sessionState);
    }

    /**
     * The error the server answered the cancelled request with, its cause or beside an interruption; empty when the
     * client settled the cancellation itself, withdrawing the request before writing it or reading its rows' end as a
     * prefix.
     */
    public Optional<ServerException> serverError() {
        Set<Throwable> seen = Collections.newSetFromMap(new IdentityHashMap<>());
        for (Throwable each = this; each != null && seen.add(each); each = each.getCause()) {
            if (each instanceof ServerException server) {
                return Optional.of(server);
            }
            for (Throwable beside : each.getSuppressed()) {
                if (beside instanceof ServerException server) {
                    return Optional.of(server);
                }
            }
        }
        return Optional.empty();
    }
}
