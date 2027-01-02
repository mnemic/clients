// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import java.io.Serial;
import org.jspecify.annotations.Nullable;

/**
 * A server plugin ended the connection's session for a reason of its own ({@code Transient / SESSION_ENDED}), once the
 * session ran no request and held no transaction or migration. Every request still awaiting its answer, and every
 * request sent later, fails with it. None of them ran, so each may be sent again on a new connection.
 */
public final class SessionEndedException extends ServerException {
    @Serial
    private static final long serialVersionUID = 1L;

    private final String reason;

    /**
     * Makes the exception of a SessionEnded notice.
     *
     * @param reason the plugin's reason, a stable code such as {@code MAINTENANCE}
     * @param serverMessage the server's message, for people
     * @param cause the failure this one carries, if any
     */
    public SessionEndedException(String reason, String serverMessage, @Nullable Throwable cause) {
        super(ErrorClass.TRANSIENT, "SESSION_ENDED", serverMessage, null, cause);
        this.reason = reason;
    }

    /** The plugin's reason, a stable code such as {@code MAINTENANCE}. */
    public String reason() {
        return reason;
    }
}
