// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.protocol;

import java.util.Arrays;
import java.util.UUID;

/**
 * Reads the fields of one body in order, checking every read against the body's end: a field that runs past it, and
 * any byte left after the last field ({@link #finish()}), is malformed.
 */
public final class WireReader {
    private final byte[] data;
    private final int end;
    private final String what;
    private int position;

    /**
     * Reads {@code data} from {@code start} to {@code end}.
     *
     * @param what the body, for messages, such as {@code "An MqlOk"}
     */
    public WireReader(byte[] data, int start, int end, String what) {
        this.data = data;
        this.position = start;
        this.end = end;
        this.what = what;
    }

    /** Reads the whole array. */
    public WireReader(byte[] data, String what) {
        this(data, 0, data.length, what);
    }

    /** The bytes not read yet. */
    public int remaining() {
        return end - position;
    }

    /** Where the next field starts. */
    public int position() {
        return position;
    }

    /** The array read from. */
    public byte[] data() {
        return data;
    }

    private int take(int width, String field) {
        if (width < 0 || end - position < width) {
            throw Malformed.body(what + " ends inside " + field + ".");
        }
        int at = position;
        position += width;
        return at;
    }

    /** An unsigned byte. */
    public int u8(String field) {
        return data[take(1, field)] & 0xFF;
    }

    /** A marker byte, exactly 0 or 1. */
    public boolean marker(String field) {
        int value = u8(field);
        if (value > 1) {
            throw Malformed.body(what + " has " + value + " as " + field + ", which is 0 or 1.");
        }
        return value == 1;
    }

    /** A signed 16-bit integer. */
    public int i16(String field) {
        return Bytes.i16(data, take(2, field));
    }

    /** An unsigned 16-bit integer. */
    public int u16(String field) {
        return Bytes.i16(data, take(2, field)) & 0xFFFF;
    }

    /** A signed 32-bit integer. */
    public int i32(String field) {
        return Bytes.i32(data, take(4, field));
    }

    /** An unsigned 32-bit integer. */
    public long u32(String field) {
        return Bytes.i32(data, take(4, field)) & 0xFFFF_FFFFL;
    }

    /** A signed 64-bit integer. */
    public long i64(String field) {
        return Bytes.i64(data, take(8, field));
    }

    /** A GUID in RFC 9562 order. */
    public UUID guid(String field) {
        return Bytes.guid(data, take(16, field));
    }

    /** A GUID that is not all zeros. */
    public UUID nonzeroGuid(String field) {
        UUID value = guid(field);
        if (value.getMostSignificantBits() == 0 && value.getLeastSignificantBits() == 0) {
            throw Malformed.body(what + " has an all-zero " + field + ".");
        }
        return value;
    }

    /** Raw bytes. */
    public byte[] bytes(int length, String field) {
        int at = take(length, field);
        return Arrays.copyOfRange(data, at, at + length);
    }

    /** Strict UTF-8 text of a known length. */
    public String text(int length, String field) {
        int at = take(length, field);
        return Text.decode(data, at, length, what + "'s " + field);
    }

    /** Text behind an unsigned 16-bit length. */
    public String textU16(String field) {
        return text(u16(field + "'s length"), field);
    }

    /** Text behind a signed 16-bit length, 0 to 32,767, as a result schema writes names. */
    public String textI16(String field) {
        int length = i16(field + "'s length");
        if (length < 0) {
            throw Malformed.body(what + " has the negative length " + length + " for " + field + ".");
        }
        return text(length, field);
    }

    /** Text behind an unsigned 8-bit length that is never 0, as an error code. */
    public String code(String field) {
        int length = u8(field + "'s length");
        if (length == 0) {
            throw Malformed.body(what + " has an empty " + field + ".");
        }
        return text(length, field);
    }

    /** A subscription identifier: 1 to 255 bytes of strict UTF-8 behind an unsigned 16-bit length. */
    public String subscriptionId(String field) {
        int length = u16(field + "'s length");
        if (length < 1 || length > 255) {
            throw Malformed.body(what + " has a " + field + " of " + length + " bytes, which holds 1 to 255.");
        }
        return text(length, field);
    }

    /** Refuses bytes left after the last field. */
    public void finish() {
        if (position != end) {
            throw Malformed.body(what + " has " + (end - position) + " bytes after its last field.");
        }
    }
}
