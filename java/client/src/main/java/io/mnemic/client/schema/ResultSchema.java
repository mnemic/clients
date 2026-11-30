// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.schema;

import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import org.jspecify.annotations.Nullable;

/**
 * The description of a result's columns that comes before its rows.
 *
 * @param version the version of the collection schema the rows were read under; informative only
 * @param collectionFlags the collection flags: {@code 0x0001} a polymorphic mapping, {@code 0x0004} read sources,
 *     {@code 0x0008} extended flags
 * @param columns the top-level columns, in row order
 * @param polymorphic the mapping of a polymorphic collection's rows
 * @param readSources the read sources, when the request asked for them
 */
public record ResultSchema(
        int version,
        int collectionFlags,
        List<Column> columns,
        @Nullable PolymorphicMapping polymorphic,
        @Nullable ReadSources readSources) {
    /** Copies the columns. */
    public ResultSchema {
        columns = List.copyOf(columns);
    }

    /** The top-level column names, in row order. */
    public List<String> columnNames() {
        List<String> names = new ArrayList<>(columns.size());
        for (Column column : columns) {
            names.add(column.name());
        }
        return Collections.unmodifiableList(names);
    }
}
