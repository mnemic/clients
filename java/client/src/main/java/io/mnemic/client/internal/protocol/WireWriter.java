// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.protocol;

import java.util.Arrays;
import java.util.UUID;

/** A growable little-endian byte buffer for building frame bodies. */
public final class WireWriter {
    private byte[] data;
    private int length;

    /** A writer with room for {@code capacity} bytes before it grows. */
    public WireWriter(int capacity) {
        data = new byte[Math.max(capacity, 16)];
    }

    /** A writer of the default capacity. */
    public WireWriter() {
        this(64);
    }

    /** Makes room for a field and returns where it starts; it may replace {@link #data}, so read the field after. */
    private int reserve(int width) {
        int at = length;
        int needed = at + width;
        if (needed < 0) {
            throw new IllegalArgumentException("A frame body cannot exceed 2 GiB.");
        }
        if (needed > data.length) {
            data = Arrays.copyOf(data, Math.max(needed, Math.min(Integer.MAX_VALUE - 8, data.length * 2)));
        }
        length = needed;
        return at;
    }

    /** The bytes written so far. */
    public int length() {
        return length;
    }

    /** One byte. */
    public WireWriter u8(int value) {
        int at = reserve(1);
        data[at] = (byte) value;
        return this;
    }

    /** A 16-bit integer. */
    public WireWriter i16(int value) {
        int at = reserve(2);
        Bytes.putI16(data, at, value);
        return this;
    }

    /** A 32-bit integer. */
    public WireWriter i32(int value) {
        int at = reserve(4);
        Bytes.putI32(data, at, value);
        return this;
    }

    /** A 64-bit integer. */
    public WireWriter i64(long value) {
        int at = reserve(8);
        Bytes.putI64(data, at, value);
        return this;
    }

    /** A GUID in RFC 9562 order. */
    public WireWriter guid(UUID value) {
        int at = reserve(16);
        Bytes.putGuid(data, at, value);
        return this;
    }

    /** Raw bytes. */
    public WireWriter bytes(byte[] value) {
        int at = reserve(value.length);
        System.arraycopy(value, 0, data, at, value.length);
        return this;
    }

    /** Overwrites a 32-bit integer written before. */
    public void patchI32(int position, int value) {
        Bytes.putI32(data, position, value);
    }

    /** A copy of the bytes written. */
    public byte[] toByteArray() {
        return Arrays.copyOf(data, length);
    }
}
