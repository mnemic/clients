// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import org.jspecify.annotations.Nullable;

/**
 * The MQL types a value can have, with the byte a result schema names each by, its parameter tag and its width in a
 * row. Each names the Java type a value of it decodes to.
 */
public enum MqlType {
    /** A boolean, {@link Boolean}. */
    BOOL(0x00, 5, 1),
    /** A signed 32-bit integer, {@link Integer}. */
    INT32(0x01, 2, 4),
    /** A signed 64-bit integer, {@link Long}. */
    INT64(0x02, 3, 8),
    /** An IEEE 754 binary64, {@link Double}. */
    FLOAT64(0x03, 4, 8),
    /** An exact decimal of 96 bits and a scale of 0 to 28, {@link java.math.BigDecimal}. */
    DECIMAL(0x04, 11, 16),
    /** A UUID, {@link java.util.UUID}. */
    GUID(0x05, 6, 16),
    /** An instant in 100-nanosecond ticks with the offset it was written in, {@link java.time.OffsetDateTime}. */
    DATETIME(0x06, 7, 10),
    /** A calendar date, {@link java.time.LocalDate}. */
    DATEONLY(0x07, 9, 4),
    /** A time of day in 100-nanosecond ticks, {@link java.time.LocalTime}. */
    TIMEONLY(0x08, 10, 8),
    /** A signed 8-bit integer, {@link Byte}. */
    INT8(0x09, 12, 1),
    /** A signed 16-bit integer, {@link Short}. */
    INT16(0x0A, 13, 2),
    /** An IEEE 754 binary32, {@link Float}; a parameter carries it as the {@code FLOAT64} of the same value. */
    FLOAT32(0x0B, -1, 4),
    /** Text in strict UTF-8, {@link String}. */
    STRING(0x0C, 1, 0),
    /** Opaque bytes, {@code byte[]}. */
    BYTES(0x0D, 8, 0),
    /** A nested document, a {@link java.util.Map} of its fields in schema order. */
    OBJECT(0x0E, -1, 0),
    /** An array, a {@link java.util.List} of its elements. */
    ARRAY(0x0F, -1, 0),
    /** Finite binary32 components, {@code float[]}. */
    VECTOR(0x10, 14, 0);

    private static final MqlType[] BY_SCHEMA_BYTE = values();

    private final int schemaByte;
    private final int parameterTag;
    private final int width;

    MqlType(int schemaByte, int parameterTag, int width) {
        this.schemaByte = schemaByte;
        this.parameterTag = parameterTag;
        this.width = width;
    }

    /** The byte a result schema names the type by. */
    public int schemaByte() {
        return schemaByte;
    }

    /** The parameter tag that carries a value of the type, or -1 for a type no tag carries. */
    public int parameterTag() {
        return parameterTag;
    }

    /** The width of a value in a row's fixed-width region, or 0 for a type in the variable-width region. */
    public int fixedWidth() {
        return width;
    }

    /** Whether a value of the type lies in a row's fixed-width region. */
    public boolean isFixedWidth() {
        return width != 0;
    }

    /** Whether the type can be a primary key, and so the key of a reference, a pin or a change notification. */
    public boolean isKeyType() {
        return switch (this) {
            case INT8, INT16, INT32, INT64, GUID, STRING, BYTES -> true;
            default -> false;
        };
    }

    /** The type a result schema's type byte names, or {@code null} for a byte no type has. */
    public static @Nullable MqlType ofSchemaByte(int value) {
        if (value < 0 || value >= BY_SCHEMA_BYTE.length) {
            return null;
        }
        return BY_SCHEMA_BYTE[value];
    }

    /** The type a parameter tag carries, or {@code null} for the null tag 0 and a tag no type has. */
    public static @Nullable MqlType ofParameterTag(int tag) {
        for (MqlType type : BY_SCHEMA_BYTE) {
            if (type.parameterTag == tag) {
                return type;
            }
        }
        return null;
    }
}
