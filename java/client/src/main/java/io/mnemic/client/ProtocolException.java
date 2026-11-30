// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import java.io.Serial;
import org.jspecify.annotations.Nullable;

/**
 * The server sent a frame the protocol does not allow, so the client faulted the connection: it stopped reading, failed
 * every request awaiting its answer and closed it. {@link #category()} names the rule the frame broke.
 */
public final class ProtocolException extends ConnectionException {
    @Serial
    private static final long serialVersionUID = 1L;

    private final FaultCategory category;

    /**
     * Makes the exception of a protocol fault.
     *
     * @param message which frame broke which rule
     * @param category the rule's category
     * @param outcome what is known of the request it failed
     * @param cause the fault this one reports for another request, if any
     */
    public ProtocolException(
            String message, FaultCategory category, RequestOutcome outcome, @Nullable Throwable cause) {
        super(message, outcome, cause);
        this.category = category;
    }

    /** The rule the frame broke. */
    public FaultCategory category() {
        return category;
    }
}
