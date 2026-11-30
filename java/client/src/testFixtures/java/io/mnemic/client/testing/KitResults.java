// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.testing;

import io.mnemic.client.internal.protocol.Event;
import io.mnemic.client.internal.protocol.Text;
import io.mnemic.client.schema.Column;
import io.mnemic.client.schema.PolymorphicMapping;
import io.mnemic.client.schema.ResultSchema;
import io.mnemic.client.schema.Subtype;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;

/** Compares decoded rows with the kit's expected rows, column by column in canonical form. */
public final class KitResults {
    private KitResults() {}

    /** A decoded row's values by column name, in column order. */
    public static Map<String, Object> asMap(ResultSchema schema, Event.DecodedRow row) {
        Map<String, Object> values = new LinkedHashMap<>();
        List<Column> columns = schema.columns();
        for (int index = 0; index < columns.size(); index++) {
            values.put(columns.get(index).name(), row.values()[index]);
        }
        return values;
    }

    /**
     * The differences between a decoded row and the kit's expected row, empty when they match.
     *
     * @param skip the columns, by path such as {@code Meta.CreatedAt}, a live run leaves uncompared
     */
    public static List<String> rowDifferences(
            ResultSchema schema, Map<String, Object> expected, Event.DecodedRow row, Set<String> skip) {
        List<String> differences = new ArrayList<>();
        List<Column> columns = schema.columns();
        if (!expected.keySet().equals(new java.util.LinkedHashSet<>(schema.columnNames()))) {
            differences.add("columns " + schema.columnNames() + " where the kit has " + expected.keySet());
            return differences;
        }
        for (int index = 0; index < columns.size(); index++) {
            Column column = columns.get(index);
            Object want = expected.get(column.name());
            Object got = row.values()[index];
            if (!matchesSkipping(column, column.name(), want, got, skip)) {
                differences.add(column.name() + ": " + KitValues.describe(got) + " where the kit says " + want);
            }
        }
        return differences;
    }

    /** The differences between a decoded row and the kit's expected row, every column compared. */
    public static List<String> rowDifferences(ResultSchema schema, Map<String, Object> expected, Event.DecodedRow row) {
        return rowDifferences(schema, expected, row, Set.of());
    }

    @SuppressWarnings("unchecked")
    private static boolean matchesSkipping(Column column, String path, Object want, Object got, Set<String> skip) {
        if (skip.isEmpty() || !(want instanceof Map<?, ?> wanted) || !(got instanceof Map<?, ?> actual)) {
            return KitValues.matches(column, want, got);
        }
        Map<String, Object> expectedFields = new LinkedHashMap<>((Map<String, Object>) wanted);
        Map<String, Object> actualFields = new LinkedHashMap<>((Map<String, Object>) actual);
        List<Column> fields = new ArrayList<>();
        for (Column field : column.fields()) {
            if (skip.contains(path + "." + field.name())) {
                expectedFields.remove(field.name());
                actualFields.remove(field.name());
            } else {
                fields.add(field);
            }
        }
        return KitValues.fieldsMatch(fields, expectedFields, actualFields);
    }

    /** Whether a polymorphic row's extension is the kit's: its subtype's own fields, or {@code null}. */
    @SuppressWarnings("unchecked")
    public static boolean extensionMatches(ResultSchema schema, Map<String, Object> expected, Event.DecodedRow row) {
        Map<String, Object> extension = (Map<String, Object>) (Map<String, ?>) row.extension();
        if (expected == null || extension == null) {
            return expected == null && extension == null;
        }
        PolymorphicMapping mapping = schema.polymorphic();
        if (mapping == null) {
            return false;
        }
        Object discriminator = asMap(schema, row).get(mapping.discriminator());
        for (Subtype subtype : mapping.subtypes()) {
            if (discriminator instanceof String value && Text.sameName(subtype.value(), value)) {
                return KitValues.fieldsMatch(subtype.fields(), expected, extension);
            }
        }
        return false;
    }
}
