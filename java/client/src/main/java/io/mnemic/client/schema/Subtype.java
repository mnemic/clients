// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.schema;

import java.util.List;
import java.util.Objects;
import org.jspecify.annotations.Nullable;

/**
 * A subtype of a polymorphic value: the discriminator value that selects it and its extension fields.
 *
 * @param value the discriminator value, compared without regard to case
 * @param fields the extension fields, which lay out the extension document of an envelope
 * @param extensionVersion the subtype's extension version, in a collection's polymorphic mapping only
 */
public record Subtype(
        String value, List<Column> fields, @Nullable Integer extensionVersion) {
    /** Copies the fields. */
    public Subtype {
        Objects.requireNonNull(value, "value");
        fields = List.copyOf(fields);
    }
}
