// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import java.io.Serial;
import org.jspecify.annotations.Nullable;

/**
 * A failure the client reports for a database reason: the server's error ({@link ServerException}), a request the
 * caller cancelled ({@link CancelledException}), or a connection that failed or broke the protocol
 * ({@link ConnectionException}), a statement on a connection that had already ended included, whatever ended it, the
 * caller's own close among the ends. An argument the client refuses, such as a value it cannot bind or a malformed URL,
 * is an {@link IllegalArgumentException}, and a call on a handle the caller finished, a pool it closed, a lease it
 * gave back or a transaction that ended, or on a connection that used every request identifier, an
 * {@link IllegalStateException}.
 */
public abstract class MnemicException extends RuntimeException {
    @Serial
    private static final long serialVersionUID = 1L;

    /**
     * Makes an exception.
     *
     * @param message what happened, for people
     * @param cause what caused it, if anything did
     */
    protected MnemicException(String message, @Nullable Throwable cause) {
        super(message, cause);
    }
}
