// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import java.io.Serial;
import java.util.Optional;
import org.jspecify.annotations.Nullable;

/**
 * An error the server answered a request with: its class, its stable code and its message. Decide what to do from the
 * class and the code, never from the message.
 */
public class ServerException extends MnemicException {
    @Serial
    private static final long serialVersionUID = 1L;

    private final ErrorClass errorClass;
    private final String code;
    private final String serverMessage;
    private final @Nullable SessionState sessionState;

    /**
     * Makes the exception of a server's error.
     *
     * @param errorClass the error's class
     * @param code the error's stable code, such as {@code UNIQUE_VIOLATION}
     * @param serverMessage the server's message, for people
     * @param sessionState what the session held once the request settled, when the answer said
     */
    public ServerException(
            ErrorClass errorClass, String code, String serverMessage, @Nullable SessionState sessionState) {
        this(errorClass, code, serverMessage, sessionState, null);
    }

    /**
     * Makes the exception of a server's error that another failure carries.
     *
     * @param errorClass the error's class
     * @param code the error's stable code
     * @param serverMessage the server's message, for people
     * @param sessionState what the session held once the request settled, when the answer said
     * @param cause the failure this one carries
     */
    public ServerException(
            ErrorClass errorClass,
            String code,
            String serverMessage,
            @Nullable SessionState sessionState,
            @Nullable Throwable cause) {
        super(errorClass.mqlName() + "/" + code + ": " + serverMessage, cause);
        this.errorClass = errorClass;
        this.code = code;
        this.serverMessage = serverMessage;
        this.sessionState = sessionState;
    }

    /** The error's class. */
    public ErrorClass errorClass() {
        return errorClass;
    }

    /** The error's stable code, such as {@code UNIQUE_VIOLATION}. */
    public String code() {
        return code;
    }

    /** The server's message, for people; never parse it. */
    public String serverMessage() {
        return serverMessage;
    }

    /** What the session held once the request settled, when the request's own answer said. */
    public Optional<SessionState> sessionState() {
        return Optional.ofNullable(sessionState);
    }

    /** Whether running the whole transaction again can help, by the error's class alone. */
    public boolean isRetryable() {
        return errorClass.isRetryable();
    }
}
