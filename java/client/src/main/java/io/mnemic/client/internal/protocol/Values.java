// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.protocol;

import io.mnemic.client.Decimals;
import java.math.BigDecimal;
import java.math.BigInteger;
import java.time.Instant;
import java.time.LocalDate;
import java.time.LocalTime;
import java.time.OffsetDateTime;
import java.time.ZoneOffset;

/**
 * The scalar encodings the values page defines, shared by parameters, rows and change-notification keys. A decoder
 * refuses a value outside its type's range as {@link Malformed}; an encoder refuses a Java value the type cannot hold
 * exactly with an {@link IllegalArgumentException}, before anything is written.
 */
public final class Values {
    /** The last tick of 9999-12-31T23:59:59.9999999. */
    public static final long MAX_TICKS = 3_155_378_975_999_999_999L;

    /** The tick of the Unix epoch, 1970-01-01T00:00:00Z. */
    public static final long UNIX_EPOCH_TICKS = 621_355_968_000_000_000L;

    /** The day number of 9999-12-31. */
    public static final int MAX_DAY = 3_652_058;

    /** The day number of 1970-01-01. */
    public static final int UNIX_EPOCH_DAY = 719_162;

    /** The last tick of a day, 23:59:59.9999999. */
    public static final long MAX_TIME_TICKS = 863_999_999_999L;

    /** The offsets a DATETIME carries, in whole minutes either side of UTC. */
    public static final int MAX_OFFSET_MINUTES = 840;

    /** The largest dimension of a VECTOR. */
    public static final int MAX_DIMENSIONS = 32_768;

    private static final long TICKS_PER_SECOND = 10_000_000L;
    private static final long TICKS_PER_MINUTE = 600_000_000L;
    private static final int MAX_SCALE = 28;
    private static final int DECIMAL_RESERVED = 0x7F00_FFFF;
    private static final int DECIMAL_SIGN = 0x8000_0000;

    private Values() {}

    // DECIMAL

    /** A DECIMAL: a 96-bit mantissa, the scale in bits 16 to 23 of its flags word and the sign in bit 31. */
    public static BigDecimal decimal(byte[] data, int position, String what) {
        int flags = Bytes.i32(data, position + 12);
        if ((flags & DECIMAL_RESERVED) != 0) {
            throw Malformed.body(what + ": a DECIMAL sets a reserved bit of its flags word.");
        }
        int scale = (flags >>> 16) & 0xFF;
        if (scale > MAX_SCALE) {
            throw Malformed.body(what + ": a DECIMAL has the scale " + scale + ", above 28.");
        }
        boolean negative = (flags & DECIMAL_SIGN) != 0;
        long low = Bytes.i32(data, position) & 0xFFFF_FFFFL;
        long mid = Bytes.i32(data, position + 4) & 0xFFFF_FFFFL;
        int high = Bytes.i32(data, position + 8);
        if (high == 0 && (mid & 0x8000_0000L) == 0) {
            long mantissa = mid << 32 | low;
            if (mantissa == 0 && negative) {
                return Decimals.negativeZero(scale);
            }
            return BigDecimal.valueOf(negative ? -mantissa : mantissa, scale);
        }
        byte[] magnitude = new byte[12];
        for (int index = 0; index < 12; index++) {
            magnitude[index] = data[position + 11 - index];
        }
        BigInteger mantissa = new BigInteger(1, magnitude);
        return new BigDecimal(negative ? mantissa.negate() : mantissa, scale);
    }

    /**
     * Writes a DECIMAL with its scale and, for a negative zero, its sign. A negative scale (a positive exponent) is
     * written as the same value at scale 0.
     *
     * @throws IllegalArgumentException for a scale above 28 or a mantissa of 2^96 or more, which no DECIMAL holds
     */
    public static void writeDecimal(WireWriter writer, BigDecimal value) {
        boolean negativeZero = Decimals.isNegativeZero(value);
        BigDecimal exact = value.scale() < 0 ? value.setScale(0) : value;
        int scale = exact.scale();
        if (scale > MAX_SCALE) {
            throw new IllegalArgumentException(
                    "The DECIMAL " + value + " has the scale " + scale + "; a DECIMAL's scale is at most 28.");
        }
        BigInteger unscaled = exact.unscaledValue();
        boolean negative = unscaled.signum() < 0 || negativeZero;
        BigInteger magnitude = unscaled.abs();
        if (magnitude.bitLength() > 96) {
            throw new IllegalArgumentException(
                    "The DECIMAL " + value + " needs more than the 96 bits of a DECIMAL's mantissa.");
        }
        writer.i32(magnitude.intValue());
        writer.i32(magnitude.shiftRight(32).intValue());
        writer.i32(magnitude.shiftRight(64).intValue());
        writer.i32(scale << 16 | (negative ? DECIMAL_SIGN : 0));
    }

    // DATETIME

    /** A DATETIME: UTC ticks and the offset in minutes, as an OffsetDateTime that holds both exactly. */
    public static OffsetDateTime dateTime(byte[] data, int position, String what) {
        long ticks = Bytes.i64(data, position);
        int offset = Bytes.i16(data, position + 8);
        if (ticks < 0 || ticks > MAX_TICKS) {
            throw Malformed.body(what + ": a DATETIME's ticks " + ticks + " are outside its range.");
        }
        if (offset < -MAX_OFFSET_MINUTES || offset > MAX_OFFSET_MINUTES) {
            throw Malformed.body(what + ": a DATETIME's offset " + offset + " is outside -840 to 840 minutes.");
        }
        long local = ticks + offset * TICKS_PER_MINUTE;
        if (local < 0 || local > MAX_TICKS) {
            throw Malformed.body(what + ": a DATETIME's offset moves its wall clock outside the range.");
        }
        return instantOf(ticks).atOffset(ZoneOffset.ofTotalSeconds(offset * 60));
    }

    /** The instant of a count of UTC ticks. */
    public static Instant instantOf(long ticks) {
        long sinceEpoch = ticks - UNIX_EPOCH_TICKS;
        return Instant.ofEpochSecond(
                Math.floorDiv(sinceEpoch, TICKS_PER_SECOND), Math.floorMod(sinceEpoch, TICKS_PER_SECOND) * 100);
    }

    /**
     * The UTC ticks of an instant.
     *
     * @throws IllegalArgumentException for an instant with nanoseconds below the 100 ns tick or outside the range
     */
    public static long ticksOf(Instant instant, String what) {
        int nanos = instant.getNano();
        if (nanos % 100 != 0) {
            throw new IllegalArgumentException(what + " " + instant + " holds nanoseconds below the 100 ns tick a "
                    + "DATETIME counts; truncate or round it first.");
        }
        long ticks;
        try {
            ticks = Math.addExact(
                    Math.addExact(Math.multiplyExact(instant.getEpochSecond(), TICKS_PER_SECOND), nanos / 100),
                    UNIX_EPOCH_TICKS);
        } catch (ArithmeticException overflow) {
            ticks = -1;
        }
        if (ticks < 0 || ticks > MAX_TICKS) {
            throw new IllegalArgumentException(what + " " + instant + " lies outside 0001-01-01 to 9999-12-31.");
        }
        return ticks;
    }

    /**
     * Writes a DATETIME: the instant's ticks and the offset's minutes.
     *
     * @throws IllegalArgumentException for a value a DATETIME cannot hold exactly
     */
    public static void writeDateTime(WireWriter writer, OffsetDateTime value) {
        long ticks = ticksOf(value.toInstant(), "The DATETIME");
        int seconds = value.getOffset().getTotalSeconds();
        if (seconds % 60 != 0) {
            throw new IllegalArgumentException(
                    "The DATETIME " + value + " has an offset with seconds; a DATETIME keeps whole minutes.");
        }
        int minutes = seconds / 60;
        if (minutes < -MAX_OFFSET_MINUTES || minutes > MAX_OFFSET_MINUTES) {
            throw new IllegalArgumentException(
                    "The DATETIME " + value + " has an offset outside -14:00 to +14:00, the offsets a DATETIME holds.");
        }
        long local = ticks + minutes * TICKS_PER_MINUTE;
        if (local < 0 || local > MAX_TICKS) {
            throw new IllegalArgumentException(
                    "The DATETIME " + value + " has a wall clock outside 0001-01-01 to 9999-12-31.");
        }
        writer.i64(ticks).i16(minutes);
    }

    // DATEONLY and TIMEONLY

    /** A DATEONLY: the days since 0001-01-01. */
    public static LocalDate date(byte[] data, int position, String what) {
        int day = Bytes.i32(data, position);
        if (day < 0 || day > MAX_DAY) {
            throw Malformed.body(what + ": a DATEONLY's day number " + day + " is outside its range.");
        }
        return LocalDate.ofEpochDay((long) day - UNIX_EPOCH_DAY);
    }

    /**
     * The day number of a date.
     *
     * @throws IllegalArgumentException for a date outside 0001-01-01 to 9999-12-31
     */
    public static int dayOf(LocalDate value) {
        long day = value.toEpochDay() + UNIX_EPOCH_DAY;
        if (day < 0 || day > MAX_DAY) {
            throw new IllegalArgumentException(
                    "The DATEONLY " + value + " lies outside 0001-01-01 to 9999-12-31, the dates a DATEONLY holds.");
        }
        return (int) day;
    }

    /** A TIMEONLY: the ticks since midnight. */
    public static LocalTime time(byte[] data, int position, String what) {
        long ticks = Bytes.i64(data, position);
        if (ticks < 0 || ticks > MAX_TIME_TICKS) {
            throw Malformed.body(what + ": a TIMEONLY's ticks " + ticks + " are outside its range.");
        }
        return LocalTime.ofNanoOfDay(ticks * 100);
    }

    /**
     * The ticks since midnight of a time.
     *
     * @throws IllegalArgumentException for a time with nanoseconds below the 100 ns tick
     */
    public static long timeTicksOf(LocalTime value) {
        long nanos = value.toNanoOfDay();
        if (nanos % 100 != 0) {
            throw new IllegalArgumentException("The TIMEONLY " + value + " holds nanoseconds below the 100 ns tick a "
                    + "TIMEONLY counts; truncate or round it first.");
        }
        return nanos / 100;
    }

    // VECTOR

    /** A VECTOR's components, each finite. */
    public static float[] vector(byte[] data, int position, int dimensions, String what) {
        float[] components = new float[dimensions];
        for (int index = 0; index < dimensions; index++) {
            float component = Bytes.f32(data, position + 4 * index);
            if (!Float.isFinite(component)) {
                throw Malformed.body(what + ": a VECTOR component is NaN or infinite.");
            }
            components[index] = component;
        }
        return components;
    }

    /**
     * Refuses a vector no VECTOR holds.
     *
     * @throws IllegalArgumentException for no components, more than 32,768, or a NaN or infinite one
     */
    public static void checkVector(float[] components) {
        if (components.length < 1 || components.length > MAX_DIMENSIONS) {
            throw new IllegalArgumentException("A VECTOR has 1 to 32,768 components, not " + components.length + ".");
        }
        for (float component : components) {
            if (!Float.isFinite(component)) {
                throw new IllegalArgumentException("A VECTOR's components are finite, and " + component + " is not.");
            }
        }
    }
}
