// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import java.io.Serial;

/**
 * A row or an object has another shape than the record it was decoded into: a column or field is missing or extra, a
 * value is of another type or NULL where the record allows none, a value its field's conversion refuses, such as an
 * enum value no member names, or a discriminator names no subtype. The message names the first place the shape
 * differs, in the order {@link RecordDecoder} finds them; a query that selects other columns than the record has is the
 * usual cause.
 */
public final class ShapeException extends IllegalArgumentException {
    @Serial
    private static final long serialVersionUID = 1L;

    /** A shape that differs, as the message says. */
    public ShapeException(String message) {
        super(message);
    }

    /** A shape that differs, as the message says, which a refusal of its value caused. */
    public ShapeException(String message, Throwable cause) {
        super(message, cause);
    }
}
