// SPDX-License-Identifier: Apache-2.0
package io.mnemic.codegen;

import java.io.Serial;

/**
 * The generator cannot write a catalog's records: the catalog names what it does not list, a type the generator does
 * not know or a name MQL cannot write, one that is empty, white space alone or holds NUL, a choice names nothing, or
 * the catalog kept changing while it was read. The message says which.
 */
public final class CodegenException extends RuntimeException {
    @Serial
    private static final long serialVersionUID = 1L;

    /** A failure, as the message says. */
    public CodegenException(String message) {
        super(message);
    }
}
