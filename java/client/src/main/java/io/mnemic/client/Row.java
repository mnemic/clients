// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import io.mnemic.client.internal.protocol.Event;
import io.mnemic.client.schema.ResultSchema;
import java.util.Arrays;
import java.util.Collections;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.Optional;
import org.jspecify.annotations.Nullable;

/**
 * One row of a result: its values in column order, by index or by column name, each as its column's MQL type decodes
 * ({@link MqlType} names the Java type of each) or {@code null}. A column name finds the column of exactly that name and
 * no other, as a map looks a key up; a {@link RecordDecoder} matches names as MQL compares them. A polymorphic
 * collection's row also carries its subtype's own fields, read from its envelope, as {@link #extension()}.
 */
public final class Row {
    private final Shape shape;
    private final @Nullable Object[] values;
    private final @Nullable Map<String, @Nullable Object> extension;
    final int wireSize;

    Row(Shape shape, Event.DecodedRow row, int wireSize) {
        this.shape = shape;
        this.values = row.values();
        this.extension = row.extension();
        this.wireSize = wireSize;
    }

    /** The column names and their indices, shared by every row of a result. */
    static final class Shape {
        final ResultSchema schema;
        final List<String> names;
        private final Map<String, Integer> exact = new HashMap<>();

        Shape(ResultSchema schema) {
            this.schema = schema;
            this.names = schema.columnNames();
            for (int index = 0; index < names.size(); index++) {
                exact.putIfAbsent(names.get(index), index);
            }
        }

        /** The index of the column of exactly that name. */
        int index(String name) {
            Integer index = exact.get(name);
            if (index == null) {
                throw new IllegalArgumentException("The result has no column '" + name + "'; it has " + names + ".");
            }
            return index;
        }
    }

    /** The result's schema, which describes every column. */
    public ResultSchema schema() {
        return shape.schema;
    }

    /** The column names, in column order. */
    public List<String> columns() {
        return shape.names;
    }

    /** The number of columns. */
    public int size() {
        return values.length;
    }

    /** The value at a column index, from 0. */
    public @Nullable Object get(int index) {
        return values[Objects.checkIndex(index, values.length)];
    }

    /**
     * The value of the column of exactly that name.
     *
     * @throws IllegalArgumentException when the result has no column of that name
     */
    public @Nullable Object get(String column) {
        return values[shape.index(column)];
    }

    /**
     * The value at a column index as the Java type its MQL type decodes to, such as {@code Long.class} for an
     * {@code INT64}; nothing is converted.
     *
     * @throws ClassCastException when the value is of another type
     */
    public <T> @Nullable T get(int index, Class<T> type) {
        return cast(get(index), type, shape.names.get(index));
    }

    /**
     * The value of the column of exactly that name as the Java type its MQL type decodes to; nothing is converted.
     *
     * @throws IllegalArgumentException when the result has no column of that name
     * @throws ClassCastException when the value is of another type
     */
    public <T> @Nullable T get(String column, Class<T> type) {
        return cast(get(column), type, column);
    }

    private static <T> @Nullable T cast(@Nullable Object value, Class<T> type, String column) {
        if (value == null) {
            return null;
        }
        if (!type.isInstance(value)) {
            throw new ClassCastException("The column '" + column + "' holds a "
                    + value.getClass().getName() + ", not a " + type.getName() + ".");
        }
        return type.cast(value);
    }

    /** Whether the value at a column index is NULL. */
    public boolean isNull(int index) {
        return get(index) == null;
    }

    /** Whether the value of the column of exactly that name is NULL. */
    public boolean isNull(String column) {
        return get(column) == null;
    }

    /** The row as a map of its columns, in column order. */
    public Map<String, @Nullable Object> toMap() {
        Map<String, @Nullable Object> map = new LinkedHashMap<>();
        for (int index = 0; index < values.length; index++) {
            map.put(shape.names.get(index), values[index]);
        }
        return Collections.unmodifiableMap(map);
    }

    /** A polymorphic collection's row's own subtype fields, read from its envelope, in schema order. */
    public Optional<Map<String, @Nullable Object>> extension() {
        return Optional.ofNullable(extension);
    }

    @Override
    public boolean equals(Object other) {
        return other instanceof Row that
                && shape.names.equals(that.shape.names)
                && Arrays.deepEquals(values, that.values)
                && Objects.equals(extension, that.extension);
    }

    @Override
    public int hashCode() {
        return 31 * shape.names.hashCode() + Arrays.deepHashCode(values);
    }

    @Override
    public String toString() {
        StringBuilder text = new StringBuilder("Row[");
        for (int index = 0; index < values.length; index++) {
            if (index > 0) {
                text.append(", ");
            }
            Object value = values[index];
            text.append(shape.names.get(index)).append('=');
            text.append(
                    value instanceof byte[] bytes
                            ? "0x" + java.util.HexFormat.of().formatHex(bytes)
                            : value instanceof float[] vector ? Arrays.toString(vector) : String.valueOf(value));
        }
        return text.append(']').toString();
    }
}
