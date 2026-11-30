// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.schema;

import java.util.List;
import java.util.Objects;

/**
 * The mapping of a polymorphic collection's rows: the top-level discriminator field and the subtypes.
 *
 * @param discriminator the name of the top-level {@code STRING} field whose text selects each row's subtype
 * @param subtypes the subtypes, 1 to 1,024
 */
public record PolymorphicMapping(String discriminator, List<Subtype> subtypes) {
    /** Copies the subtypes. */
    public PolymorphicMapping {
        Objects.requireNonNull(discriminator, "discriminator");
        subtypes = List.copyOf(subtypes);
    }
}
