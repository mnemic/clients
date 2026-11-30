// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.protocol;

import io.mnemic.client.FaultCategory;
import java.io.Serial;

/**
 * A server frame that breaks a rule of the protocol pages. Every decoder throws only this, naming the frame and the
 * field; the connection turns it into a fault of the whole connection.
 */
public final class Malformed extends RuntimeException {
    @Serial
    private static final long serialVersionUID = 1L;

    private final FaultCategory category;

    private Malformed(FaultCategory category, String message) {
        super(message, null, false, false);
        this.category = category;
    }

    /** Which frame broke which rule. */
    public String message() {
        String message = getMessage();
        return message == null ? "A malformed frame." : message;
    }

    /** The rule's category. */
    public FaultCategory category() {
        return category;
    }

    /** A body that breaks its layout or its rules. */
    public static Malformed body(String message) {
        return new Malformed(FaultCategory.BODY, message);
    }

    /** A fault of the given category. */
    public static Malformed of(FaultCategory category, String message) {
        return new Malformed(category, message);
    }
}
