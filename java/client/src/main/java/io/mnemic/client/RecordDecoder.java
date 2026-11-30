// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import io.mnemic.client.internal.protocol.Text;
import java.math.BigDecimal;
import java.time.LocalDate;
import java.time.LocalTime;
import java.time.OffsetDateTime;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.Optional;
import java.util.UUID;
import java.util.function.Function;
import org.jspecify.annotations.Nullable;

/**
 * Decodes rows and objects into a record, refusing one of another shape: the fields it names, each with what it holds
 * and whether it may be NULL, and how a record is made of their values. A row or object decodes when its columns or
 * fields are the record's, in any order, each column taking the field of exactly its name or else the field of its
 * name as MQL compares names, and each value is of the Java type its field's MQL type decodes to. Anything else is a
 * {@link ShapeException} naming the first difference, and only it, in the order every Mnemic client finds them: a
 * column, in the row's order, that no field takes or whose field an earlier column took; then a field, in the record's
 * order, that no column fills; then the values, field by field in the record's order, a nested object's the same way.
 * A value's conversion, such as an enum's member of an integer or a nested record of an object, runs after its check.
 * A record whose two fields are one name as MQL compares names is refused when its decoder is made.
 *
 * <p>A polymorphic value decodes through {@link #variants}, which chooses the decoder of the subtype its discriminator
 * names, compared as MQL compares names, before anything else is checked: the discriminator is the column of exactly
 * its name, or else the first of its name as MQL compares names. For a polymorphic collection's row, the subtype's own
 * fields, marked {@link Field#extension()}, are read from the row's {@link Row#extension()}, after its own columns;
 * for a polymorphic object, from the object itself, which holds them beside the base fields.
 *
 * <p>The records {@code mnemic-codegen} writes carry one each, and an application writes one the same way:
 *
 * <pre>{@code
 * record Product(String sku, BigDecimal price) {
 *     static final RecordDecoder<Product> DECODER = RecordDecoder.of(
 *             "Product",
 *             List.of(Field.of("Sku", Kind.STRING), Field.of("Price", Kind.DECIMAL)),
 *             values -> new Product(values.get(0), values.get(1)));
 * }
 * }</pre>
 *
 * @param <T> the record
 */
public final class RecordDecoder<T> implements RowDecoder<T> {
    /** What a field holds: an MQL type, and the Java type it decodes to, which the decoder checks each value against. */
    public enum Kind {
        /** {@code BOOL}, a {@link Boolean}. */
        BOOL("a BOOL", Boolean.class),
        /** {@code INT8}, a {@link Byte}. */
        INT8("an INT8", Byte.class),
        /** {@code INT16}, a {@link Short}. */
        INT16("an INT16", Short.class),
        /** {@code INT32}, an {@link Integer}. */
        INT32("an INT32", Integer.class),
        /** {@code INT64}, a {@link Long}. */
        INT64("an INT64", Long.class),
        /** {@code FLOAT32}, a {@link Float}. */
        FLOAT32("a FLOAT32", Float.class),
        /** {@code FLOAT64}, a {@link Double}. */
        FLOAT64("a FLOAT64", Double.class),
        /** {@code DECIMAL}, a {@link BigDecimal}. */
        DECIMAL("a DECIMAL", BigDecimal.class),
        /** {@code GUID}, a {@link UUID}. */
        GUID("a GUID", UUID.class),
        /** {@code DATETIME}, an {@link OffsetDateTime}. */
        DATETIME("a DATETIME", OffsetDateTime.class),
        /** {@code DATEONLY}, a {@link LocalDate}. */
        DATEONLY("a DATEONLY", LocalDate.class),
        /** {@code TIMEONLY}, a {@link LocalTime}. */
        TIMEONLY("a TIMEONLY", LocalTime.class),
        /** {@code STRING}, a {@link String}. */
        STRING("a STRING", String.class),
        /** {@code BYTES}, a {@code byte[]}. */
        BYTES("a BYTES", byte[].class),
        /** {@code VECTOR}, a {@code float[]}. */
        VECTOR("a VECTOR", float[].class),
        /** A pinned reference, a {@link PinnedReference}. */
        PINNED("a pinned reference", PinnedReference.class),
        /** {@code OBJECT}, a {@link Map} of its fields in their order. */
        OBJECT("an OBJECT's", Map.class);

        private final String described;
        private final Class<?> type;

        Kind(String described, Class<?> type) {
            this.described = described;
            this.type = type;
        }

        /** The Java type a value of this kind decodes to. */
        public Class<?> type() {
            return type;
        }
    }

    /**
     * A field of a record: its name as the schema writes it, what it holds, the levels of {@code ARRAY} around it (0
     * for none; an array's elements are never NULL), whether it may be NULL, whether it is a subtype's own field, and
     * the conversion of each value it holds.
     */
    public static final class Field {
        private final String name;
        private final Kind kind;
        private final int dimensions;
        private final boolean nullable;
        private final boolean extension;
        private final @Nullable Function<Object, ?> conversion;

        private Field(
                String name,
                Kind kind,
                int dimensions,
                boolean nullable,
                boolean extension,
                @Nullable Function<Object, ?> conversion) {
            this.name = Objects.requireNonNull(name, "name");
            this.kind = Objects.requireNonNull(kind, "kind");
            this.dimensions = dimensions;
            this.nullable = nullable;
            this.extension = extension;
            this.conversion = conversion;
        }

        /** A field declared {@code NOT NULL}. */
        public static Field of(String name, Kind kind) {
            return new Field(name, kind, 0, false, false, null);
        }

        /** A field that may be NULL. */
        public static Field nullable(String name, Kind kind) {
            return new Field(name, kind, 0, true, false, null);
        }

        /** The field as an {@code ARRAY} of that many levels, whose innermost elements are of its kind. */
        public Field array(int levels) {
            if (levels < 1) {
                throw new IllegalArgumentException("An ARRAY has at least one level, not " + levels + ".");
            }
            return new Field(name, kind, levels, nullable, extension, conversion);
        }

        /** The field as a subtype's own field, which a polymorphic collection's row holds in its extension. */
        public Field extension() {
            return new Field(name, kind, dimensions, nullable, true, conversion);
        }

        /**
         * The field with each of its values converted once checked, an array's innermost elements one by one: an
         * enum's member of its value, or a nested record of its object. A conversion that gives NULL for an element of
         * an {@code ARRAY} refuses it as another shape, since no element is NULL.
         */
        public Field as(Function<Object, ?> convert) {
            return new Field(name, kind, dimensions, nullable, extension, Objects.requireNonNull(convert, "convert"));
        }

        /** The field's name, as the schema writes it. */
        public String name() {
            return name;
        }

        /** What the field holds. */
        public Kind kind() {
            return kind;
        }

        /** The levels of {@code ARRAY} around the field's values, 0 for none. */
        public int dimensions() {
            return dimensions;
        }

        /** Whether the field may be NULL. */
        public boolean isNullable() {
            return nullable;
        }

        /** Whether the field is a subtype's own field. */
        public boolean isExtension() {
            return extension;
        }

        @Override
        public String toString() {
            return name + " " + kind + "[]".repeat(dimensions) + (nullable ? "?" : "");
        }
    }

    /** The values of a record's fields, checked and converted, in the order the decoder names its fields. */
    public static final class Values {
        private final @Nullable Object[] values;

        private Values(@Nullable Object[] values) {
            this.values = values;
        }

        /**
         * The value of a field, by its position among the decoder's fields, as its record component takes it: the
         * decoder checked its type, so the cast to the component's type holds.
         */
        // The decoder checked the value: its type, and NULL only where the field allows it.
        @SuppressWarnings({"unchecked", "TypeParameterUnusedInFormals", "NullAway"})
        public <V extends @Nullable Object> V get(int index) {
            return (V) values[Objects.checkIndex(index, values.length)];
        }
    }

    /** A subtype of a polymorphic value: the discriminator's value that names it, and its record's decoder. */
    public record Variant<T>(String subtype, RecordDecoder<? extends T> decoder) {
        /** Checks the parts are present. */
        public Variant {
            Objects.requireNonNull(subtype, "subtype");
            Objects.requireNonNull(decoder, "decoder");
        }
    }

    private final String type;
    private final List<Field> fields;
    private final @Nullable Function<Values, ? extends T> construct;
    private final Map<String, Integer> byName;
    private final Map<String, Integer> byFoldedName;
    private final @Nullable String discriminator;
    private final Map<String, RecordDecoder<? extends T>> subtypes;
    private final List<String> subtypeNames;

    private RecordDecoder(
            String type,
            List<Field> fields,
            @Nullable Function<Values, ? extends T> construct,
            @Nullable String discriminator,
            List<Variant<T>> variants) {
        this.type = Objects.requireNonNull(type, "type");
        this.fields = List.copyOf(fields);
        this.construct = construct;
        this.byName = new HashMap<>();
        this.byFoldedName = new HashMap<>();
        for (int index = 0; index < this.fields.size(); index++) {
            // Unique as MQL compares names, so a column finds at most one field, a subtype's own among those of all.
            String name = this.fields.get(index).name();
            if (byFoldedName.put(Text.foldCase(name), index) != null) {
                throw new IllegalArgumentException(type + " names the field " + name + " twice.");
            }
            byName.put(name, index);
        }
        this.discriminator = discriminator;
        this.subtypes = new LinkedHashMap<>();
        List<String> names = new ArrayList<>();
        for (Variant<T> variant : variants) {
            if (subtypes.put(Text.foldCase(variant.subtype()), variant.decoder()) != null) {
                throw new IllegalArgumentException(type + " names the subtype " + variant.subtype() + " twice.");
            }
            names.add(variant.subtype());
        }
        this.subtypeNames = List.copyOf(names);
    }

    /**
     * The decoder of a record made of its fields' values.
     *
     * @param type the record's name, which the messages of a refused row name
     * @param fields the record's fields, in the order {@code construct} reads them
     * @param construct makes a record of the checked and converted values
     */
    public static <T> RecordDecoder<T> of(String type, List<Field> fields, Function<Values, ? extends T> construct) {
        return new RecordDecoder<>(type, fields, Objects.requireNonNull(construct, "construct"), null, List.of());
    }

    /**
     * The decoder of a polymorphic value, which decodes each as the subtype its discriminator names.
     *
     * @param type the value's name, which the messages name
     * @param discriminator the discriminator's field, {@code _type}
     * @param variants each subtype and its record's decoder
     */
    public static <T> RecordDecoder<T> variants(String type, String discriminator, List<Variant<T>> variants) {
        if (variants.isEmpty()) {
            throw new IllegalArgumentException(type + " has no subtype to decode.");
        }
        return new RecordDecoder<>(
                type, List.of(), null, Objects.requireNonNull(discriminator, "discriminator"), variants);
    }

    /** One subtype of a polymorphic value, for {@link #variants}. */
    public static <T> Variant<T> variant(String subtype, RecordDecoder<? extends T> decoder) {
        return new Variant<>(subtype, decoder);
    }

    /** The record's fields, or none for a polymorphic value's decoder. */
    public List<Field> fields() {
        return fields;
    }

    /** The discriminator's field of a polymorphic value's decoder. */
    public Optional<String> discriminator() {
        return Optional.ofNullable(discriminator);
    }

    @Override
    public T decode(Row row) {
        Objects.requireNonNull(row, "row");
        String name = discriminator;
        if (name != null) {
            int index = discriminatorAt(row.columns(), name);
            if (index < 0) {
                throw new ShapeException("A row for " + type + " has no discriminator " + name + ".");
            }
            return chosen(row.get(index)).decode(row);
        }
        List<@Nullable Object> values = new ArrayList<>(row.size());
        for (int index = 0; index < row.size(); index++) {
            values.add(row.get(index));
        }
        List<String> extensionNames = new ArrayList<>();
        List<@Nullable Object> extensionValues = new ArrayList<>();
        Map<String, @Nullable Object> extension = row.extension().orElse(null);
        if (extension != null) {
            for (Map.Entry<String, @Nullable Object> entry : extension.entrySet()) {
                extensionNames.add(entry.getKey());
                extensionValues.add(entry.getValue());
            }
        }
        return construct(matched(
                "A row for " + type,
                List.of(
                        new Place("column", row.columns(), values, Boolean.FALSE),
                        new Place("subtype field", extensionNames, extensionValues, Boolean.TRUE))));
    }

    /**
     * The record an object holds, such as a nested field's value or an element of an {@code ARRAY OBJECT}: the
     * function a field's {@link Field#as} conversion takes.
     *
     * @throws ShapeException when it holds another shape, or is no object
     */
    public T decodeObject(@Nullable Object object) {
        if (!(object instanceof Map<?, ?> map)) {
            throw new ShapeException(type + " is " + described(object) + ", not an OBJECT's Map.");
        }
        List<String> names = new ArrayList<>(map.size());
        List<@Nullable Object> values = new ArrayList<>(map.size());
        for (Map.Entry<?, ?> entry : map.entrySet()) {
            names.add(String.valueOf(entry.getKey()));
            values.add(entry.getValue());
        }
        String name = discriminator;
        if (name != null) {
            int index = discriminatorAt(names, name);
            if (index < 0) {
                throw new ShapeException(type + " has no discriminator " + name + ".");
            }
            return chosen(values.get(index)).decodeObject(map);
        }
        return construct(matched(type, List.of(new Place("field", names, values, null))));
    }

    private RecordDecoder<? extends T> chosen(@Nullable Object value) {
        String name = Objects.requireNonNull(discriminator);
        if (!(value instanceof String text)) {
            throw new ShapeException(
                    type + ": the discriminator " + name + " is " + described(value) + ", not a name.");
        }
        RecordDecoder<? extends T> decoder = subtypes.get(Text.foldCase(text));
        if (decoder == null) {
            throw new ShapeException(
                    type + ": the discriminator " + name + " is '" + text + "', which names no subtype.");
        }
        return decoder;
    }

    /**
     * Where the discriminator is among a row's or object's names: the name exactly its own, or else the first one of its
     * name as MQL compares names; -1 for none.
     */
    private static int discriminatorAt(List<String> names, String name) {
        int exact = names.indexOf(name);
        if (exact >= 0) {
            return exact;
        }
        String folded = Text.foldCase(name);
        for (int index = 0; index < names.size(); index++) {
            if (Text.foldCase(names.get(index)).equals(folded)) {
                return index;
            }
        }
        return -1;
    }

    /** The field a column takes: the field of exactly its name, or else of its name as MQL compares names. */
    private @Nullable Integer fieldOf(String column) {
        Integer index = byName.get(column);
        return index != null ? index : byFoldedName.get(Text.foldCase(column));
    }

    /**
     * Columns of one place a row or object holds them in, named and valued in its order: a row's own columns, its
     * subtype fields, or an object's fields.
     *
     * @param noun what the messages call one of them
     * @param extension which fields they fill: the subtype's own ({@code true}), the others ({@code false}), or every
     *     field ({@code null})
     */
    private record Place(
            String noun,
            List<String> names,
            List<@Nullable Object> values,
            @Nullable Boolean extension) {}

    /**
     * The values of the record's fields, checked and converted, from the columns of its places. Every name is matched
     * before any value is read, and the first difference is refused, naming only it: a column, in the places' order,
     * that no field takes or whose field an earlier column took, which keeps it; then the first field, in the record's
     * order, that no column fills; then each field's value in the record's order, a nested object's names before its
     * values in turn, as its conversion decodes it.
     */
    private @Nullable Object[] matched(String subject, List<Place> places) {
        @Nullable Object[] found = new @Nullable Object[fields.size()];
        boolean[] filled = new boolean[fields.size()];
        for (Place place : places) {
            for (int at = 0; at < place.names().size(); at++) {
                String column = place.names().get(at);
                Integer index = fieldOf(column);
                @Nullable Boolean extension = place.extension();
                if (index == null || (extension != null && fields.get(index).isExtension() != extension)) {
                    throw new ShapeException(
                            subject + " has the " + place.noun() + " " + column + ", which the record does not.");
                }
                if (filled[index]) {
                    throw new ShapeException(subject + " repeats the field "
                            + fields.get(index).name() + " as the " + place.noun() + " " + column + ".");
                }
                filled[index] = true;
                found[index] = place.values().get(at);
            }
        }
        for (int index = 0; index < fields.size(); index++) {
            if (!filled[index]) {
                Field field = fields.get(index);
                throw new ShapeException(
                        subject + " lacks the " + placeOf(field, places).noun() + " " + field.name() + ".");
            }
        }
        @Nullable Object[] values = new @Nullable Object[fields.size()];
        for (int index = 0; index < fields.size(); index++) {
            Field field = fields.get(index);
            values[index] = checked(type + "." + field.name(), field, found[index]);
        }
        return values;
    }

    /** The place whose columns fill a field. */
    private static Place placeOf(Field field, List<Place> places) {
        for (Place place : places) {
            @Nullable Boolean extension = place.extension();
            if (extension == null || extension == field.isExtension()) {
                return place;
            }
        }
        throw new IllegalStateException("No place holds the field " + field.name() + ".");
    }

    /** A field's value checked and converted: NULL only where the field allows it, an array as its elements. */
    private static @Nullable Object checked(String path, Field field, @Nullable Object value) {
        if (value == null) {
            if (!field.isNullable()) {
                throw new ShapeException(path + " is NULL, which its field is not.");
            }
            return null;
        }
        if (field.dimensions() == 0) {
            return converted(path, field, value);
        }
        return elements(path, field, value, field.dimensions());
    }

    /**
     * An array of the given levels checked and converted, element by element: no element of an {@code ARRAY} is NULL,
     * as the result schema never marks an element field nullable, so none is before its conversion or after it, and an
     * empty array is an empty list.
     */
    private static List<Object> elements(String path, Field field, Object value, int levels) {
        if (!(value instanceof List<?> list)) {
            throw new ShapeException(path + " is " + described(value) + ", not an ARRAY's List.");
        }
        List<Object> elements = new ArrayList<>(list.size());
        for (int index = 0; index < list.size(); index++) {
            String at = path + "[" + index + "]";
            Object element = list.get(index);
            if (element == null) {
                throw new ShapeException(at + " is NULL, which an element of an ARRAY is not.");
            }
            if (levels > 1) {
                elements.add(elements(at, field, element, levels - 1));
                continue;
            }
            Object converted = converted(at, field, element);
            if (converted == null) {
                throw new ShapeException(at + " is " + described(element)
                        + ", which its field converts to NULL, which an element of an ARRAY is not.");
            }
            elements.add(converted);
        }
        return Collections.unmodifiableList(elements);
    }

    /** A present value of the field's kind, checked against its Java type and converted. */
    private static @Nullable Object converted(String path, Field field, Object value) {
        if (!field.kind().type().isInstance(value)) {
            throw new ShapeException(path + " is " + described(value) + ", not " + field.kind().described + " "
                    + field.kind().type().getSimpleName() + ".");
        }
        Function<Object, ?> conversion = field.conversion;
        if (conversion == null) {
            return value;
        }
        try {
            return conversion.apply(value);
        } catch (ShapeException nested) {
            throw nested;
        } catch (IllegalArgumentException refused) {
            // A conversion that refuses its value, as an enum's of a value no member names, refuses the row's shape.
            throw new ShapeException(
                    path + " is " + described(value) + ", which its field refuses: " + refused.getMessage(), refused);
        }
    }

    private static String described(@Nullable Object value) {
        if (value == null) {
            return "NULL";
        }
        String name = value.getClass().getSimpleName();
        String article = "AEIOU".indexOf(name.isEmpty() ? 'x' : name.charAt(0)) >= 0 ? "an " : "a ";
        if (value instanceof String text) {
            String shown = text.length() > 40 ? text.substring(0, 40) + "…" : text;
            return article + name + " \"" + shown + "\"";
        }
        if (value instanceof Number || value instanceof Boolean) {
            return article + name + " " + value;
        }
        return article + name;
    }

    private T construct(@Nullable Object[] values) {
        return Objects.requireNonNull(construct, "construct").apply(new Values(values));
    }

    @Override
    public String toString() {
        return discriminator != null
                ? "RecordDecoder[" + type + " by " + discriminator + ": " + subtypeNames + "]"
                : "RecordDecoder[" + type + " " + fields + "]";
    }
}
