// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.schema;

import java.util.Objects;
import java.util.UUID;
import org.jspecify.annotations.Nullable;

/**
 * The catalog object a name inside a computed expression or a check refers to, so the text keeps its meaning across a
 * rename.
 *
 * @param path where in the expression the binding belongs, starting with {@code $}
 * @param kind what kind of catalog object it is
 * @param collectionId the collection's identity for a collection, 0 for every other kind
 * @param definitionId the definition's identity for every kind but a collection, all zeros for a collection
 * @param member the member's canonical value, for an enum member
 */
public record ReferenceBinding(
        String path,
        Kind kind,
        int collectionId,
        UUID definitionId,
        @Nullable String member) {
    /** Checks the path, kind and identity are present. */
    public ReferenceBinding {
        Objects.requireNonNull(path, "path");
        Objects.requireNonNull(kind, "kind");
        Objects.requireNonNull(definitionId, "definitionId");
    }

    /** The kinds of catalog object a binding names, in their wire order from 1. */
    public enum Kind {
        /** A collection. */
        COLLECTION,
        /** An enum. */
        ENUM,
        /** A named composite type. */
        NAMED_TYPE,
        /** A view. */
        VIEW,
        /** A materialized view. */
        MATERIALIZED_VIEW,
        /** A member of an enum. */
        ENUM_MEMBER
    }
}
