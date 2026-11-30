// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import java.io.Serial;
import org.jspecify.annotations.Nullable;

/**
 * A request its timeout cancelled, whose answer the server settled as cancellation. Like any cancellation, a statement
 * that completed before the cancel took effect is reported with its result instead.
 */
public final class RequestTimeoutException extends CancelledException {
    @Serial
    private static final long serialVersionUID = 1L;

    /**
     * Makes the exception of a request its timeout cancelled.
     *
     * @param message what timed out
     * @param sessionState what the session held once the request settled, when its answer said
     * @param cause the server's error, if one settled it
     */
    public RequestTimeoutException(String message, @Nullable SessionState sessionState, @Nullable Throwable cause) {
        super(message, sessionState, cause);
    }
}
