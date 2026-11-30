// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.schema;

import io.mnemic.client.MqlType;
import java.util.List;
import java.util.Objects;
import java.util.UUID;
import org.jspecify.annotations.Nullable;

/**
 * One column of a result, or a nested field, an array's element field or a subtype's extension field of one, as the
 * result schema declares it.
 *
 * @param name the field's name
 * @param type the field's type; an enum field has its underlying type
 * @param flags the flags word: {@link #NULLABLE}, {@link #PRIMARY_KEY} and the others
 * @param createdBy whether the field carries the CreatedBy marker, as {@code Meta.CreatedBy} does
 * @param dimensions a {@code VECTOR}'s dimension, 0 for every other type
 * @param fields an {@code OBJECT}'s nested fields, in row order; empty for every other type
 * @param element an {@code ARRAY}'s element field, which is never nullable, since no element is NULL
 * @param reference the foreign key the field declares
 * @param enumId the identity of the enum whose members the field holds, its {@code [Mnemic].[Enums]} row's {@code Id}
 * @param typeId the identity of the named type the {@code OBJECT}'s shape comes from
 * @param discriminator a polymorphic value's discriminator field
 * @param subtypes a polymorphic value's subtypes
 * @param defaultText the declared default, as MQL text
 * @param computed the computed column's expression
 * @param checks the {@code CHECK} constraints an {@code OBJECT} carries from its named type
 */
public record Column(
        String name,
        MqlType type,
        int flags,
        boolean createdBy,
        int dimensions,
        List<Column> fields,
        @Nullable Column element,
        @Nullable Reference reference,
        @Nullable UUID enumId,
        @Nullable UUID typeId,
        @Nullable String discriminator,
        List<Subtype> subtypes,
        @Nullable String defaultText,
        @Nullable Computed computed,
        List<ObjectCheck> checks) {
    /** The field may be NULL; an array's element field never sets it. */
    public static final int NULLABLE = 0x0001;
    /** The field is the primary key. */
    public static final int PRIMARY_KEY = 0x0002;
    /** An {@code OBJECT} value is a polymorphic envelope; on an {@code ARRAY}, its elements are. */
    public static final int POLYMORPHIC = 0x0004;
    /** The field declares a foreign key. */
    public static final int REFERENCE = 0x0008;
    /** A discriminator follows. */
    public static final int DISCRIMINATOR = 0x0010;
    /** Subtypes follow. */
    public static final int SUBTYPES = 0x0020;
    /** The field's values are members of an enum. */
    public static final int ENUM = 0x0040;
    /** The key is assigned by a counter. */
    public static final int AUTO_INCREMENT = 0x0080;
    /** The engine filled the field, such as {@code Meta} or {@code Envelope}. */
    public static final int ENGINE_MANAGED = 0x0100;
    /** Each value is a pinned reference, a key and a revision. */
    public static final int PINNED = 0x0200;
    /** The field declares a default. */
    public static final int DEFAULT = 0x0400;
    /** The field is a computed column. */
    public static final int COMPUTED = 0x0800;
    /** The key is a generated UUIDv7. */
    public static final int SEQUENTIAL = 0x1000;
    /** The reference uses {@code MATCH FULL}. */
    public static final int MATCH_FULL = 0x2000;
    /** The field's shape comes from a named composite type. */
    public static final int NAMED_TYPE = 0x4000;
    /** The {@code OBJECT} carries {@code CHECK} constraints from its named type. */
    public static final int OBJECT_CHECKS = 0x8000;

    /** Copies the lists. */
    public Column {
        Objects.requireNonNull(name, "name");
        Objects.requireNonNull(type, "type");
        fields = List.copyOf(fields);
        subtypes = List.copyOf(subtypes);
        checks = List.copyOf(checks);
    }

    /** Whether a flag of the flags word is set. */
    public boolean has(int flag) {
        return (flags & flag) != 0;
    }

    /**
     * Whether the field may be NULL, never true of an array's element field; a row's null bitmap, not this flag, says
     * whether a value is present.
     */
    public boolean nullable() {
        return has(NULLABLE);
    }

    /** Whether the field is the primary key. */
    public boolean primaryKey() {
        return has(PRIMARY_KEY);
    }

    /** Whether the field holds polymorphic values. */
    public boolean polymorphic() {
        return has(POLYMORPHIC);
    }

    /** Whether each value is a pinned reference. */
    public boolean pinned() {
        return has(PINNED);
    }

    /** Whether the engine filled the field. */
    public boolean engineManaged() {
        return has(ENGINE_MANAGED);
    }
}
