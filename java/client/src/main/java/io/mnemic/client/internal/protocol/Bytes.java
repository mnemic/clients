// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.protocol;

import java.lang.invoke.MethodHandles;
import java.lang.invoke.VarHandle;
import java.nio.ByteOrder;
import java.util.UUID;

/** Little-endian integers and floats, and big-endian GUIDs, read from and written to byte arrays at a position. */
public final class Bytes {
    private static final VarHandle I16 = MethodHandles.byteArrayViewVarHandle(short[].class, ByteOrder.LITTLE_ENDIAN);
    private static final VarHandle I32 = MethodHandles.byteArrayViewVarHandle(int[].class, ByteOrder.LITTLE_ENDIAN);
    private static final VarHandle I64 = MethodHandles.byteArrayViewVarHandle(long[].class, ByteOrder.LITTLE_ENDIAN);
    private static final VarHandle B64 = MethodHandles.byteArrayViewVarHandle(long[].class, ByteOrder.BIG_ENDIAN);

    private Bytes() {}

    /** A signed 16-bit integer. */
    public static short i16(byte[] data, int position) {
        return (short) I16.get(data, position);
    }

    /** A signed 32-bit integer. */
    public static int i32(byte[] data, int position) {
        return (int) I32.get(data, position);
    }

    /** A signed 64-bit integer. */
    public static long i64(byte[] data, int position) {
        return (long) I64.get(data, position);
    }

    /** An IEEE 754 binary32, its bits unchanged. */
    public static float f32(byte[] data, int position) {
        return Float.intBitsToFloat(i32(data, position));
    }

    /** An IEEE 754 binary64, its bits unchanged. */
    public static double f64(byte[] data, int position) {
        return Double.longBitsToDouble(i64(data, position));
    }

    /** A GUID in RFC 9562 network byte order. */
    public static UUID guid(byte[] data, int position) {
        return new UUID((long) B64.get(data, position), (long) B64.get(data, position + 8));
    }

    /** Writes a 16-bit integer. */
    public static void putI16(byte[] data, int position, int value) {
        I16.set(data, position, (short) value);
    }

    /** Writes a 32-bit integer. */
    public static void putI32(byte[] data, int position, int value) {
        I32.set(data, position, value);
    }

    /** Writes a 64-bit integer. */
    public static void putI64(byte[] data, int position, long value) {
        I64.set(data, position, value);
    }

    /** Writes a GUID in RFC 9562 network byte order. */
    public static void putGuid(byte[] data, int position, UUID value) {
        B64.set(data, position, value.getMostSignificantBits());
        B64.set(data, position + 8, value.getLeastSignificantBits());
    }
}
