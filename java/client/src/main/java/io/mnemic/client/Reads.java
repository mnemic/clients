// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import org.jspecify.annotations.Nullable;

/**
 * Which server of a server group a query goes to. One that may go elsewhere than to the server that takes writes is a
 * <em>declared read</em>: the server refuses it with {@code INVALID_STATEMENT} before it runs when it would write.
 */
public enum Reads {
    /** The server that takes writes, as every write; the query is no declared read. */
    WRITABLE("writable"),

    /** The server that takes writes, or one that only reads while there is none. */
    PREFER_WRITABLE("prefer-writable"),

    /** A server that only reads. */
    READ_ONLY("read-only"),

    /** A server that only reads, or the one that takes writes while there is none. */
    PREFER_READ_ONLY("prefer-read-only"),

    /** Any of them, the fastest to answer. */
    NEAREST("nearest");

    private final String text;

    Reads(String text) {
        this.text = text;
    }

    /** The value as a connection URL's {@code reads} writes it. */
    public String text() {
        return text;
    }

    /** The value a connection URL's {@code reads} writes so, or {@code null} when none does. */
    public static @Nullable Reads ofText(String text) {
        for (Reads reads : values()) {
            if (reads.text.equals(text)) {
                return reads;
            }
        }
        return null;
    }
}
