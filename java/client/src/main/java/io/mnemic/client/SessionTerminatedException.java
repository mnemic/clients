// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import java.io.Serial;
import org.jspecify.annotations.Nullable;

/**
 * The server ended the connection's session with SessionTerminated ({@code Cancellation / SESSION_TERMINATED}): its
 * database was dropped or closed, or the server is stopping. Every request still awaiting its answer, and every request
 * sent later, fails with it; a new connection binds the database that then holds the name.
 */
public final class SessionTerminatedException extends ServerException {
    @Serial
    private static final long serialVersionUID = 1L;

    /**
     * Makes the exception of a SessionTerminated notice.
     *
     * @param errorClass the notice's class, always {@code Cancellation}
     * @param code the notice's code, always {@code SESSION_TERMINATED}
     * @param serverMessage the server's message, for people
     * @param cause the failure this one carries, if any
     */
    public SessionTerminatedException(
            ErrorClass errorClass, String code, String serverMessage, @Nullable Throwable cause) {
        super(errorClass, code, serverMessage, null, cause);
    }
}
