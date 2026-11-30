// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.schema;

import java.util.List;
import java.util.Objects;

/**
 * A computed column's declaration.
 *
 * @param expression the expression, as MQL text
 * @param stored whether the column is stored rather than virtual
 * @param bindings the catalog objects the names inside the expression refer to
 */
public record Computed(String expression, boolean stored, List<ReferenceBinding> bindings) {
    /** Copies the bindings. */
    public Computed {
        Objects.requireNonNull(expression, "expression");
        bindings = List.copyOf(bindings);
    }
}
