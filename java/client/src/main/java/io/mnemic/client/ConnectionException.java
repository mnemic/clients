// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import java.io.Serial;
import org.jspecify.annotations.Nullable;

/**
 * A connection that failed: the socket, TLS or the server's end of the stream, or, as the subclass
 * {@link ProtocolException}, a server that broke the protocol. {@link #outcome()} says whether the request it failed
 * never reached the server or may have run.
 */
public class ConnectionException extends MnemicException {
    @Serial
    private static final long serialVersionUID = 1L;

    private final RequestOutcome outcome;

    /**
     * Makes the exception of a failed connection.
     *
     * @param message what failed
     * @param outcome what is known of the request it failed
     * @param cause the failure underneath, such as an {@link java.io.IOException}
     */
    public ConnectionException(String message, RequestOutcome outcome, @Nullable Throwable cause) {
        super(message, cause);
        this.outcome = outcome;
    }

    /** Whether the request this failed never reached the server or may have run. */
    public RequestOutcome outcome() {
        return outcome;
    }
}
