// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.schema;

import java.util.List;
import java.util.Objects;

/**
 * A {@code CHECK} constraint an {@code OBJECT} carries from its named type.
 *
 * @param name the check's name, empty for an anonymous check
 * @param expression the check's expression, as MQL text
 * @param bindings the catalog objects the names inside the expression refer to
 */
public record ObjectCheck(String name, String expression, List<ReferenceBinding> bindings) {
    /** Copies the bindings. */
    public ObjectCheck {
        Objects.requireNonNull(name, "name");
        Objects.requireNonNull(expression, "expression");
        bindings = List.copyOf(bindings);
    }
}
