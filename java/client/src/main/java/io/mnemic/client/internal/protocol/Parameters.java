// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.protocol;

import java.math.BigDecimal;
import java.math.BigInteger;
import java.time.Instant;
import java.time.LocalDate;
import java.time.LocalDateTime;
import java.time.LocalTime;
import java.time.OffsetDateTime;
import java.time.OffsetTime;
import java.time.ZoneOffset;
import java.time.ZonedDateTime;
import java.util.Collection;
import java.util.Map;
import java.util.UUID;
import org.jspecify.annotations.Nullable;

/**
 * Parameter values: each Java value binds by its class, never by its value, as one tag and that tag's encoding.
 *
 * <table>
 * <caption>Binding</caption>
 * <tr><th>Java</th><th>Tag</th></tr>
 * <tr><td>{@code null}</td><td>0, NULL</td></tr>
 * <tr><td>{@link Boolean}</td><td>5, BOOL</td></tr>
 * <tr><td>{@link Byte}, {@link Short}, {@link Integer}, {@link Long}</td><td>12, 13, 2, 3: INT8 to INT64</td></tr>
 * <tr><td>{@link Float}, {@link Double}</td><td>4, FLOAT64: a float as the FLOAT64 of the same value</td></tr>
 * <tr><td>{@link BigDecimal}</td><td>11, DECIMAL with its scale, a negative zero with its sign</td></tr>
 * <tr><td>{@link BigInteger}</td><td>11, DECIMAL of scale 0</td></tr>
 * <tr><td>{@link String}</td><td>1, STRING</td></tr>
 * <tr><td>{@code byte[]}</td><td>8, BYTES</td></tr>
 * <tr><td>{@code float[]}</td><td>14, VECTOR</td></tr>
 * <tr><td>{@link UUID}</td><td>6, GUID</td></tr>
 * <tr><td>{@link OffsetDateTime}, {@link Instant}</td><td>7, DATETIME; an instant at offset 0</td></tr>
 * <tr><td>{@link LocalDate}</td><td>9, DATEONLY</td></tr>
 * <tr><td>{@link LocalTime}</td><td>10, TIMEONLY</td></tr>
 * </table>
 *
 * <p>Any other value is refused with an {@link IllegalArgumentException} that says what to bind instead.
 */
public final class Parameters {
    /** The largest number of parameters one request carries. */
    public static final int MAX_COUNT = 65_535;

    private Parameters() {}

    /**
     * Writes a value's tag and encoding.
     *
     * @throws IllegalArgumentException for a value no tag carries exactly
     */
    public static void write(WireWriter writer, @Nullable Object value) {
        switch (value) {
            case null -> writer.u8(0);
            case Boolean bool -> writer.u8(5).u8(bool ? 1 : 0);
            case Byte int8 -> writer.u8(12).u8(int8);
            case Short int16 -> writer.u8(13).i16(int16);
            case Integer int32 -> writer.u8(2).i32(int32);
            case Long int64 -> writer.u8(3).i64(int64);
            case Float float32 -> writer.u8(4).i64(Double.doubleToRawLongBits(float32.doubleValue()));
            case Double float64 -> writer.u8(4).i64(Double.doubleToRawLongBits(float64));
            case BigDecimal decimal -> {
                writer.u8(11);
                Values.writeDecimal(writer, decimal);
            }
            case BigInteger integer -> {
                writer.u8(11);
                Values.writeDecimal(writer, new BigDecimal(integer));
            }
            case String text -> {
                byte[] encoded = Text.encode(text, "A STRING parameter");
                writer.u8(1).i32(encoded.length).bytes(encoded);
            }
            case byte[] bytes -> writer.u8(8).i32(bytes.length).bytes(bytes);
            case float[] vector -> {
                Values.checkVector(vector);
                writer.u8(14).i32(vector.length);
                for (float component : vector) {
                    writer.i32(Float.floatToRawIntBits(component));
                }
            }
            case UUID guid -> writer.u8(6).guid(guid);
            case OffsetDateTime dateTime -> {
                writer.u8(7);
                Values.writeDateTime(writer, dateTime);
            }
            case Instant instant -> {
                writer.u8(7);
                Values.writeDateTime(writer, instant.atOffset(ZoneOffset.UTC));
            }
            case LocalDate date -> writer.u8(9).i32(Values.dayOf(date));
            case LocalTime time -> writer.u8(10).i64(Values.timeTicksOf(time));
            default -> throw refusal(value);
        }
    }

    private static IllegalArgumentException refusal(Object value) {
        String reason = switch (value) {
            case LocalDateTime ignored ->
                "A LocalDateTime has no offset to bind a DATETIME with; bind an OffsetDateTime or an Instant.";
            case ZonedDateTime ignored ->
                "A ZonedDateTime's zone has no MQL type; bind its toOffsetDateTime() or toInstant().";
            case OffsetTime ignored -> "A TIMEONLY has no offset; bind a LocalTime.";
            case Map<?, ?> ignored ->
                "An OBJECT has no parameter tag; write it as a document literal whose scalars are parameters.";
            case Collection<?> ignored ->
                "An ARRAY has no parameter tag; write it as an array literal whose elements are parameters.";
            case io.mnemic.client.PinnedReference ignored ->
                "A pinned reference has no parameter tag; write PIN(@id, @revision) in the statement.";
            case Character ignored -> "A char has no MQL type; bind a String.";
            case Enum<?> ignored -> "A Java enum has no MQL type; bind the MQL enum member's underlying value.";
            default -> "No MQL type holds a " + value.getClass().getName() + ".";
        };
        return new IllegalArgumentException(reason);
    }

    /**
     * Reads the value a tag carries.
     *
     * @throws Malformed for a tag no type has, a value cut short or outside its type's domain
     */
    public static @Nullable Object read(WireReader reader, int tag, String what) {
        return switch (tag) {
            case 0 -> null;
            case 1 -> {
                int length = reader.i32("a STRING's length");
                if (length < 0) {
                    throw Malformed.body(what + " has a STRING of negative length.");
                }
                yield reader.text(length, "a STRING");
            }
            case 2 -> reader.i32("an INT32");
            case 3 -> reader.i64("an INT64");
            case 4 -> Double.longBitsToDouble(reader.i64("a FLOAT64"));
            case 5 -> reader.marker("a BOOL");
            case 6 -> reader.guid("a GUID");
            case 7 -> {
                byte[] raw = reader.bytes(10, "a DATETIME");
                yield Values.dateTime(raw, 0, what);
            }
            case 8 -> {
                int length = reader.i32("a BYTES's length");
                if (length < 0) {
                    throw Malformed.body(what + " has a BYTES of negative length.");
                }
                yield reader.bytes(length, "a BYTES");
            }
            case 9 -> {
                byte[] raw = reader.bytes(4, "a DATEONLY");
                yield Values.date(raw, 0, what);
            }
            case 10 -> {
                byte[] raw = reader.bytes(8, "a TIMEONLY");
                yield Values.time(raw, 0, what);
            }
            case 11 -> {
                byte[] raw = reader.bytes(16, "a DECIMAL");
                yield Values.decimal(raw, 0, what);
            }
            case 12 -> (byte) reader.u8("an INT8");
            case 13 -> (short) reader.i16("an INT16");
            case 14 -> {
                int dimensions = reader.i32("a VECTOR's dimension");
                if (dimensions < 1 || dimensions > Values.MAX_DIMENSIONS) {
                    throw Malformed.body(what + " has a VECTOR of " + dimensions + " components.");
                }
                byte[] raw = reader.bytes(4 * dimensions, "a VECTOR");
                yield Values.vector(raw, 0, dimensions, what);
            }
            default -> throw Malformed.body(what + " has the tag " + tag + ", which no parameter type has.");
        };
    }

    /**
     * Writes a request's parameter list: the count, then each name, tag and value.
     *
     * @throws IllegalArgumentException for more than 65,535 parameters, a name that is not 0 to 255 bytes of strict
     *     UTF-8, or a value no tag carries
     */
    public static void writeAll(WireWriter writer, Map<String, ?> parameters) {
        if (parameters.size() > MAX_COUNT) {
            throw new IllegalArgumentException(
                    "A request carries at most 65,535 parameters, not " + parameters.size() + ".");
        }
        writer.i16(parameters.size());
        for (Map.Entry<String, ?> entry : parameters.entrySet()) {
            String name = entry.getKey();
            byte[] encoded = Text.encode(name, "The parameter name '" + name + "'");
            if (encoded.length > 255) {
                throw new IllegalArgumentException(
                        "The parameter name '" + name + "' is " + encoded.length + " bytes; a name holds at most 255.");
            }
            writer.u8(encoded.length).bytes(encoded);
            try {
                write(writer, entry.getValue());
            } catch (IllegalArgumentException refused) {
                throw new IllegalArgumentException(
                        "The parameter @" + name + " cannot be bound: " + refused.getMessage(), refused);
            }
        }
    }
}
