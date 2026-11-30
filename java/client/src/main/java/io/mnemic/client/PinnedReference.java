// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import java.util.Arrays;
import java.util.Objects;

/**
 * A pinned reference: the key of a document and the revision it was written against.
 *
 * @param key the key, as its type decodes: {@link Byte}, {@link Short}, {@link Integer}, {@link Long},
 *     {@link java.util.UUID}, {@link String} or {@code byte[]}
 * @param revision the revision, 0 or more
 */
public record PinnedReference(Object key, long revision) {
    /** Checks the revision is not negative. */
    public PinnedReference {
        Objects.requireNonNull(key, "key");
        if (revision < 0) {
            throw new IllegalArgumentException("A pinned reference's revision is 0 or more, not " + revision + ".");
        }
    }

    @Override
    public boolean equals(Object other) {
        if (!(other instanceof PinnedReference that) || revision != that.revision) {
            return false;
        }
        if (key instanceof byte[] bytes && that.key instanceof byte[] thatBytes) {
            return Arrays.equals(bytes, thatBytes);
        }
        return key.equals(that.key);
    }

    @Override
    public int hashCode() {
        int keyHash = key instanceof byte[] bytes ? Arrays.hashCode(bytes) : key.hashCode();
        return 31 * keyHash + Long.hashCode(revision);
    }

    @Override
    public String toString() {
        String text = key instanceof byte[] bytes ? HexFormatHolder.HEX.formatHex(bytes) : key.toString();
        return "PIN(" + text + ", " + revision + ")";
    }

    private static final class HexFormatHolder {
        static final java.util.HexFormat HEX = java.util.HexFormat.of();
    }
}
