// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.protocol;

import io.mnemic.client.MqlType;
import io.mnemic.client.PinnedReference;
import io.mnemic.client.schema.Column;
import io.mnemic.client.schema.PolymorphicMapping;
import io.mnemic.client.schema.ResultSchema;
import io.mnemic.client.schema.Subtype;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import org.jspecify.annotations.Nullable;

/**
 * Decodes the row documents of one result by its schema, compiled once into a plan per level, and refuses every row
 * the rows page calls malformed. Values come out exactly: {@code DECIMAL} with its scale and a negative zero's sign,
 * {@code DATETIME} with its ticks and offset, {@code FLOAT32} and {@code VECTOR} components with their 32-bit values.
 */
public final class RowDecoder {
    private static final String WHAT = "A row";

    private final Level level;
    private final @Nullable PolymorphicRow polymorphic;

    /** Compiles the plan of a schema's rows. */
    public RowDecoder(ResultSchema schema) {
        this.level = new Level(schema.columns());
        PolymorphicMapping mapping = schema.polymorphic();
        PolymorphicRow plan = null;
        if (mapping != null) {
            plan = PolymorphicRow.of(schema.columns(), mapping);
        }
        this.polymorphic = plan;
    }

    /**
     * Decodes the row document from {@code start} to the end of {@code data}.
     *
     * @throws Malformed for a row the rows page calls malformed
     */
    public Event.DecodedRow decode(byte[] data, int start) {
        int end = data.length;
        @Nullable Object[] values = level.decode(data, start, end);
        Map<String, @Nullable Object> extension = null;
        PolymorphicRow plan = polymorphic;
        if (plan != null) {
            extension = plan.extension(level, values, data, start, end);
        }
        return new Event.DecodedRow(values, extension);
    }

    // The layout of one document

    @FunctionalInterface
    private interface FixedDecoder {
        Object decode(byte[] data, int position);
    }

    @FunctionalInterface
    private interface SpanDecoder {
        Object decode(byte[] data, int start, int end);
    }

    /** One document's layout: its null bitmap, offset table, fixed-width region and variable-width region. */
    private static final class Level {
        final String[] names;
        final int count;
        final int[] fixedIndex;
        final int[] fixedOffset;
        final int[] fixedWidth;
        final FixedDecoder[] fixedDecoders;
        final int[] variableIndex;
        final SpanDecoder[] variableDecoders;
        final int bitmap;
        final int fixedBase;
        final int header;

        Level(List<Column> fields) {
            count = fields.size();
            names = new String[count];
            bitmap = (count + 7) / 8;
            int fixed = 0;
            int variable = 0;
            for (Column field : fields) {
                if (fixedWidth(field) > 0) {
                    fixed++;
                } else {
                    variable++;
                }
            }
            fixedIndex = new int[fixed];
            fixedOffset = new int[fixed];
            fixedWidth = new int[fixed];
            fixedDecoders = new FixedDecoder[fixed];
            variableIndex = new int[variable];
            variableDecoders = new SpanDecoder[variable];
            int fixedSize = 0;
            fixed = 0;
            variable = 0;
            for (int index = 0; index < count; index++) {
                Column field = fields.get(index);
                names[index] = field.name();
                int width = fixedWidth(field);
                if (width > 0) {
                    fixedIndex[fixed] = index;
                    fixedOffset[fixed] = fixedSize;
                    fixedWidth[fixed] = width;
                    fixedDecoders[fixed] = fixedDecoder(field);
                    fixedSize += width;
                    fixed++;
                } else {
                    variableIndex[variable] = index;
                    variableDecoders[variable] = spanDecoder(field);
                    variable++;
                }
            }
            fixedBase = bitmap + 4 * variable;
            header = fixedBase + fixedSize;
        }

        private static boolean isNull(byte[] data, int start, int index) {
            return (data[start + (index >> 3)] >> (index & 7) & 1) != 0;
        }

        /** Checks the layout and returns the variable fields' offsets, relative to the document. */
        int[] offsets(byte[] data, int start, int end) {
            int length = end - start;
            if (length < header) {
                throw Malformed.body(
                        WHAT + ": a document is shorter than its bitmap, offset table and fixed-width region.");
            }
            int variable = variableIndex.length;
            if (variable == 0) {
                if (length != header) {
                    throw Malformed.body(
                            WHAT + ": a document without variable-width fields is longer than its fixed-width region.");
                }
                return new int[0];
            }
            int[] offsets = new int[variable];
            int previous = header;
            for (int position = 0; position < variable; position++) {
                int offset = Bytes.i32(data, start + bitmap + 4 * position);
                if (position == 0 && offset != header) {
                    throw Malformed.body(WHAT + ": the first offset is not the end of the fixed-width region.");
                }
                if (offset < previous || offset > length) {
                    throw Malformed.body(WHAT + ": an offset entry is out of order or past the end of its document.");
                }
                offsets[position] = offset;
                previous = offset;
            }
            return offsets;
        }

        @Nullable
        Object[] decode(byte[] data, int start, int end) {
            int[] offsets = offsets(data, start, end);
            @Nullable Object[] values = new Object[count];
            int variable = variableIndex.length;
            for (int position = 0; position < variable; position++) {
                int index = variableIndex[position];
                int fieldStart = start + offsets[position];
                int fieldEnd = position + 1 < variable ? start + offsets[position + 1] : end;
                if (isNull(data, start, index)) {
                    if (fieldEnd != fieldStart) {
                        throw Malformed.body(
                                WHAT + ": a NULL variable-width field holds " + (fieldEnd - fieldStart) + " bytes.");
                    }
                    continue;
                }
                values[index] = variableDecoders[position].decode(data, fieldStart, fieldEnd);
            }
            int base = start + fixedBase;
            for (int position = 0; position < fixedIndex.length; position++) {
                int index = fixedIndex[position];
                int slot = base + fixedOffset[position];
                if (isNull(data, start, index)) {
                    for (int at = slot; at < slot + fixedWidth[position]; at++) {
                        if (data[at] != 0) {
                            throw Malformed.body(
                                    WHAT + ": a NULL fixed-width field's slot holds a byte other than zero.");
                        }
                    }
                    continue;
                }
                values[index] = fixedDecoders[position].decode(data, slot);
            }
            return values;
        }

        /**
         * Each field's own bytes as a start and an end into {@code data}, or -1 and -1 for a NULL one, of a document
         * {@link #decode} accepted.
         */
        int[] spans(byte[] data, int start, int end) {
            int[] spans = new int[2 * count];
            Arrays.fill(spans, -1);
            int[] offsets = offsets(data, start, end);
            int variable = variableIndex.length;
            for (int position = 0; position < variable; position++) {
                int index = variableIndex[position];
                if (!isNull(data, start, index)) {
                    spans[2 * index] = start + offsets[position];
                    spans[2 * index + 1] = position + 1 < variable ? start + offsets[position + 1] : end;
                }
            }
            int base = start + fixedBase;
            for (int position = 0; position < fixedIndex.length; position++) {
                int index = fixedIndex[position];
                if (!isNull(data, start, index)) {
                    spans[2 * index] = base + fixedOffset[position];
                    spans[2 * index + 1] = base + fixedOffset[position] + fixedWidth[position];
                }
            }
            return spans;
        }

        Map<String, @Nullable Object> decodeMap(byte[] data, int start, int end) {
            return asMap(names, decode(data, start, end));
        }
    }

    private static Map<String, @Nullable Object> asMap(String[] names, @Nullable Object[] values) {
        Map<String, @Nullable Object> map = new LinkedHashMap<>(Math.max(4, names.length * 2));
        for (int index = 0; index < names.length; index++) {
            map.put(names[index], values[index]);
        }
        return Collections.unmodifiableMap(map);
    }

    private static int fixedWidth(Column field) {
        int width = field.type().fixedWidth();
        if (width == 0) {
            return 0;
        }
        return field.pinned() ? width + 8 : width;
    }

    // Fixed-width values

    private static FixedDecoder scalar(MqlType type) {
        return switch (type) {
            case BOOL ->
                (data, position) -> {
                    int value = data[position];
                    if (value != 0 && value != 1) {
                        throw Malformed.body(WHAT + ": a BOOL is " + (value & 0xFF) + ", not 0 or 1.");
                    }
                    return value == 1;
                };
            case INT8 -> (data, position) -> data[position];
            case INT16 -> Bytes::i16;
            case INT32 -> Bytes::i32;
            case INT64 -> Bytes::i64;
            case FLOAT32 -> Bytes::f32;
            case FLOAT64 -> Bytes::f64;
            case DECIMAL -> (data, position) -> Values.decimal(data, position, WHAT);
            case GUID -> Bytes::guid;
            case DATETIME -> (data, position) -> Values.dateTime(data, position, WHAT);
            case DATEONLY -> (data, position) -> Values.date(data, position, WHAT);
            case TIMEONLY -> (data, position) -> Values.time(data, position, WHAT);
            default -> throw new IllegalStateException(type + " is no fixed-width type.");
        };
    }

    private static long revision(byte[] data, int position) {
        long revision = Bytes.i64(data, position);
        if (revision < 0) {
            throw Malformed.body(WHAT + ": a pin has the negative revision " + revision + ".");
        }
        return revision;
    }

    private static FixedDecoder fixedDecoder(Column field) {
        FixedDecoder decode = scalar(field.type());
        if (!field.pinned()) {
            return decode;
        }
        int width = field.type().fixedWidth();
        return (data, position) -> new PinnedReference(decode.decode(data, position), revision(data, position + width));
    }

    // Variable-width values

    private static String stringSpan(byte[] data, int start, int end) {
        if (end - start < 4) {
            throw Malformed.body(WHAT + ": a STRING field is shorter than its 4-byte length.");
        }
        int count = Bytes.i32(data, start);
        if (count != end - start - 4) {
            throw Malformed.body(WHAT + ": a STRING's length disagrees with its field's length.");
        }
        return Text.decode(data, start + 4, count, WHAT + ": a STRING");
    }

    private static SpanDecoder vectorDecoder(int dimensions) {
        int width = 4 * dimensions;
        return (data, start, end) -> {
            if (end - start != width) {
                throw Malformed.body(WHAT + ": a VECTOR(" + dimensions + ") is not " + width + " bytes long.");
            }
            return Values.vector(data, start, dimensions, WHAT);
        };
    }

    private static SpanDecoder pinSpan(MqlType keyType) {
        boolean text = keyType == MqlType.STRING;
        return (data, start, end) -> {
            if (end - start < 12) {
                throw Malformed.body(WHAT + ": a pinned key is shorter than its length and revision.");
            }
            int count = Bytes.i32(data, start);
            if (count < 0 || count != end - start - 12) {
                throw Malformed.body(WHAT + ": a pinned key's length disagrees with its field's length.");
            }
            Object key = text
                    ? Text.decode(data, start + 4, count, WHAT + ": a pinned STRING key")
                    : Arrays.copyOfRange(data, start + 4, start + 4 + count);
            return new PinnedReference(key, revision(data, end - 8));
        };
    }

    private static int arrayCount(byte[] data, int start, int end) {
        if (end - start < 4) {
            throw Malformed.body(WHAT + ": an array payload is shorter than its 4-byte count.");
        }
        int count = Bytes.i32(data, start);
        if (count < 0) {
            throw Malformed.body(WHAT + ": an array has the negative count " + count + ".");
        }
        return count;
    }

    private static List<Object> asList(Object[] elements) {
        return Collections.unmodifiableList(Arrays.asList(elements));
    }

    private static SpanDecoder elementContent(Column element) {
        return switch (element.type()) {
            case STRING -> (data, start, end) -> Text.decode(data, start, end - start, WHAT + ": a STRING");
            case VECTOR -> vectorDecoder(element.dimensions());
            default -> spanDecoder(element);
        };
    }

    private static SpanDecoder arrayDecoder(Column field) {
        Column element = field.element();
        if (element == null) {
            throw new IllegalStateException("An ARRAY without an element field.");
        }
        boolean pinned = field.pinned();
        int width = element.type().fixedWidth();
        if (pinned && width > 0) {
            FixedDecoder key = scalar(element.type());
            int pinWidth = width + 8;
            return (data, start, end) -> {
                int count = arrayCount(data, start, end);
                if ((long) count * pinWidth != end - start - 4) {
                    throw Malformed.body(WHAT + ": a pinned array's length disagrees with its count.");
                }
                Object[] pins = new Object[count];
                int base = start + 4;
                for (int index = 0; index < count; index++) {
                    int at = base + index * pinWidth;
                    pins[index] = new PinnedReference(key.decode(data, at), revision(data, at + width));
                }
                return asList(pins);
            };
        }
        if (pinned) {
            boolean text = element.type() == MqlType.STRING;
            return (data, start, end) -> {
                int count = arrayCount(data, start, end);
                if (count > (end - start - 4) / 12) {
                    throw Malformed.body(WHAT + ": a pinned array's count exceeds what its payload holds.");
                }
                Object[] pins = new Object[count];
                int position = start + 4;
                for (int index = 0; index < count; index++) {
                    if (end - position < 12) {
                        throw Malformed.body(WHAT + ": a pin runs past its array.");
                    }
                    int length = Bytes.i32(data, position);
                    if (length < 0 || length > end - position - 12) {
                        throw Malformed.body(WHAT + ": a pin's key length runs past its array.");
                    }
                    Object key = text
                            ? Text.decode(data, position + 4, length, WHAT + ": a pinned STRING key")
                            : Arrays.copyOfRange(data, position + 4, position + 4 + length);
                    pins[index] = new PinnedReference(key, revision(data, position + 4 + length));
                    position += 12 + length;
                }
                if (position != end) {
                    throw Malformed.body(WHAT + ": bytes follow the last pin of an array.");
                }
                return asList(pins);
            };
        }
        if (width > 0) {
            FixedDecoder decode = scalar(element.type());
            return (data, start, end) -> {
                int count = arrayCount(data, start, end);
                if ((long) count * width != end - start - 4) {
                    throw Malformed.body(WHAT + ": a fixed-width array's length is not 4 + count x width.");
                }
                Object[] elements = new Object[count];
                int base = start + 4;
                for (int index = 0; index < count; index++) {
                    elements[index] = decode.decode(data, base + index * width);
                }
                return asList(elements);
            };
        }
        SpanDecoder content = elementContent(element);
        return (data, start, end) -> {
            int count = arrayCount(data, start, end);
            if (count > (end - start - 4) / 4) {
                throw Malformed.body(WHAT + ": an array's count exceeds what its payload holds.");
            }
            Object[] elements = new Object[count];
            int position = start + 4;
            for (int index = 0; index < count; index++) {
                if (end - position < 4) {
                    throw Malformed.body(WHAT + ": an array element's frame runs past its array.");
                }
                int length = Bytes.i32(data, position);
                if (length < 0 || length > end - position - 4) {
                    throw Malformed.body(WHAT + ": an array element's length runs past its array.");
                }
                elements[index] = content.decode(data, position + 4, position + 4 + length);
                position += 4 + length;
            }
            if (position != end) {
                throw Malformed.body(WHAT + ": bytes follow the last element of an array.");
            }
            return asList(elements);
        };
    }

    private static SpanDecoder spanDecoder(Column field) {
        MqlType type = field.type();
        if (field.pinned() && (type == MqlType.STRING || type == MqlType.BYTES)) {
            return pinSpan(type);
        }
        return switch (type) {
            case STRING -> RowDecoder::stringSpan;
            case BYTES -> (data, start, end) -> Arrays.copyOfRange(data, start, end);
            case VECTOR -> vectorDecoder(field.dimensions());
            case OBJECT -> objectDecoder(field);
            case ARRAY -> arrayDecoder(field);
            default -> {
                // A fixed-width type inside an element frame: its value fills the frame exactly.
                FixedDecoder decode = fixedDecoder(field);
                int width = fixedWidth(field);
                yield (data, start, end) -> {
                    if (end - start != width) {
                        throw Malformed.body(WHAT + ": a " + type + " value is not " + width + " bytes long.");
                    }
                    return decode.decode(data, start);
                };
            }
        };
    }

    private static SpanDecoder objectDecoder(Column field) {
        if (field.polymorphic()) {
            String discriminator = field.discriminator();
            if (discriminator == null) {
                throw new IllegalStateException("A polymorphic OBJECT without a discriminator.");
            }
            Envelope envelope = new Envelope(field.fields(), discriminator, field.subtypes());
            return (data, start, end) -> envelope.decodeMap(data, start, end);
        }
        Level nested = new Level(field.fields());
        return nested::decodeMap;
    }

    // Polymorphic envelopes

    /** A polymorphic value: {@code [4 baseLength][base document][extension document]}. */
    private static final class Envelope {
        final Level base;
        final int discriminator;
        final Map<String, Level> extensions;

        Envelope(List<Column> baseFields, String discriminatorName, List<Subtype> subtypes) {
            base = new Level(baseFields);
            int found = -1;
            String folded = Text.foldCase(discriminatorName);
            for (int index = 0; index < baseFields.size(); index++) {
                if (Text.foldCase(baseFields.get(index).name()).equals(folded)) {
                    found = index;
                    break;
                }
            }
            if (found < 0) {
                throw new IllegalStateException("A polymorphic mapping's discriminator is no base field.");
            }
            discriminator = found;
            extensions = new HashMap<>();
            for (Subtype subtype : subtypes) {
                extensions.put(Text.foldCase(subtype.value()), new Level(subtype.fields()));
            }
        }

        int baseEnd(byte[] data, int start, int end) {
            if (end - start < 4) {
                throw Malformed.body(WHAT + ": a polymorphic envelope is shorter than 4 bytes.");
            }
            int baseLength = Bytes.i32(data, start);
            if (baseLength < 1 || baseLength > end - start - 4) {
                throw Malformed.body(WHAT + ": an envelope's base length " + baseLength + " does not fit it.");
            }
            return start + 4 + baseLength;
        }

        Level subtype(@Nullable Object discriminatorValue) {
            if (!(discriminatorValue instanceof String value)) {
                throw Malformed.body(WHAT + ": a polymorphic value's discriminator is NULL.");
            }
            Level level = extensions.get(Text.foldCase(value));
            if (level == null) {
                throw Malformed.body(WHAT + ": the discriminator '" + value + "' names no subtype.");
            }
            return level;
        }

        Map<String, @Nullable Object> extension(Level level, byte[] data, int baseEnd, int end, Object value) {
            if (baseEnd == end && level.count > 0) {
                throw Malformed.body(WHAT + ": the envelope of a '" + value
                        + "' has no extension document for its subtype's fields.");
            }
            return asMap(level.names, level.decode(data, baseEnd, end));
        }

        Map<String, @Nullable Object> decodeMap(byte[] data, int start, int end) {
            int baseEnd = baseEnd(data, start, end);
            @Nullable Object[] baseValues = base.decode(data, start + 4, baseEnd);
            Object value = baseValues[discriminator];
            Level level = subtype(value);
            Map<String, @Nullable Object> extension = extension(level, data, baseEnd, end, value == null ? "" : value);
            Map<String, @Nullable Object> merged = new LinkedHashMap<>();
            for (int index = 0; index < base.count; index++) {
                merged.put(base.names[index], baseValues[index]);
            }
            merged.putAll(extension);
            return Collections.unmodifiableMap(merged);
        }
    }

    /** The plan of a polymorphic collection's rows: the envelope column and the base columns it repeats. */
    @SuppressWarnings("ArrayRecordComponent") // A compiled plan, never compared.
    private record PolymorphicRow(int envelopeIndex, int discriminatorIndex, int[] baseIndices, Envelope envelope) {
        static PolymorphicRow of(List<Column> columns, PolymorphicMapping mapping) {
            int envelopeIndex = -1;
            int discriminatorIndex = -1;
            String folded = Text.foldCase(mapping.discriminator());
            List<Column> baseFields = new ArrayList<>();
            List<Integer> baseIndices = new ArrayList<>();
            for (int index = 0; index < columns.size(); index++) {
                Column column = columns.get(index);
                if (SchemaDecoder.isEnvelope(column)) {
                    envelopeIndex = index;
                }
                if (Text.foldCase(column.name()).equals(folded)) {
                    discriminatorIndex = index;
                }
                if (!column.engineManaged()) {
                    baseFields.add(column);
                    baseIndices.add(index);
                }
            }
            if (envelopeIndex < 0 || discriminatorIndex < 0) {
                throw new IllegalStateException("A polymorphic mapping without its Envelope or discriminator column.");
            }
            int[] indices = baseIndices.stream().mapToInt(Integer::intValue).toArray();
            return new PolymorphicRow(
                    envelopeIndex,
                    discriminatorIndex,
                    indices,
                    new Envelope(baseFields, mapping.discriminator(), mapping.subtypes()));
        }

        Map<String, @Nullable Object> extension(
                Level level, @Nullable Object[] values, byte[] data, int start, int end) {
            if (!(values[envelopeIndex] instanceof byte[] stored)) {
                throw Malformed.body(WHAT + ": a polymorphic collection's row has a NULL Envelope.");
            }
            Object discriminator = values[discriminatorIndex];
            if (discriminator == null) {
                throw Malformed.body(WHAT + ": a polymorphic collection's row has a NULL discriminator.");
            }
            int baseEnd = envelope.baseEnd(stored, 0, stored.length);
            // The base document is checked as any document is, then compared with the row's own columns.
            envelope.base.decode(stored, 4, baseEnd);
            Level subtype = envelope.subtype(discriminator);
            Map<String, @Nullable Object> extension =
                    envelope.extension(subtype, stored, baseEnd, stored.length, discriminator);
            int[] columns = level.spans(data, start, end);
            int[] repeated = envelope.base.spans(stored, 4, baseEnd);
            for (int position = 0; position < baseIndices.length; position++) {
                int column = baseIndices[position];
                int fromRow = columns[2 * column];
                int toRow = columns[2 * column + 1];
                int fromEnvelope = repeated[2 * position];
                int toEnvelope = repeated[2 * position + 1];
                boolean same = fromRow < 0
                        ? fromEnvelope < 0
                        : fromEnvelope >= 0 && Arrays.equals(data, fromRow, toRow, stored, fromEnvelope, toEnvelope);
                if (!same) {
                    throw Malformed.body(WHAT + ": a polymorphic row's envelope disagrees with its own columns.");
                }
            }
            return extension;
        }
    }
}
