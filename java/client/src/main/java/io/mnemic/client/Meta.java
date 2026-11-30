// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import io.mnemic.client.RecordDecoder.Field;
import io.mnemic.client.RecordDecoder.Kind;
import java.time.OffsetDateTime;
import java.util.Arrays;
import java.util.List;
import java.util.Objects;
import org.jspecify.annotations.Nullable;

/**
 * The engine-managed metadata of a row's version, the {@code Meta} column a query without {@code SELECT} appends after
 * the declared fields.
 *
 * @param validFrom when the version became valid; {@code null} on a collection that is not temporal
 * @param validTo when the version was ended; {@code null} while it is current
 * @param revision the document's version number, which grows with every write
 * @param createdBy the exact attribution bytes, or {@code null} when the version has none
 * @param sealed whether the document is sealed against ordinary writes
 * @param createdAt when the version was authored, in UTC
 * @param schemaVersion the collection's schema version the version was written with
 */
@SuppressWarnings("ArrayRecordComponent") // The attribution is opaque bytes; equals and hashCode compare them.
public record Meta(
        @Nullable OffsetDateTime validFrom,
        @Nullable OffsetDateTime validTo,
        long revision,
        byte @Nullable [] createdBy,
        boolean sealed,
        OffsetDateTime createdAt,
        int schemaVersion) {
    /** Decodes a {@code Meta} object, refusing one of another shape. */
    public static final RecordDecoder<Meta> DECODER = RecordDecoder.of(
            "Meta",
            List.of(
                    Field.nullable("ValidFrom", Kind.DATETIME),
                    Field.nullable("ValidTo", Kind.DATETIME),
                    Field.of("Revision", Kind.INT64),
                    Field.nullable("CreatedBy", Kind.BYTES),
                    Field.of("Sealed", Kind.BOOL),
                    Field.of("CreatedAt", Kind.DATETIME),
                    Field.of("SchemaVersion", Kind.INT32)),
            values -> new Meta(
                    values.get(0),
                    values.get(1),
                    values.get(2),
                    values.get(3),
                    values.get(4),
                    values.get(5),
                    values.get(6)));

    /** Checks the times are present and copies the attribution. */
    public Meta {
        Objects.requireNonNull(createdAt, "createdAt");
        createdBy = createdBy == null ? null : createdBy.clone();
    }

    /** The attribution bytes, a copy. */
    @Override
    public byte @Nullable [] createdBy() {
        return createdBy == null ? null : createdBy.clone();
    }

    @Override
    public boolean equals(Object other) {
        return other instanceof Meta that
                && Objects.equals(validFrom, that.validFrom)
                && Objects.equals(validTo, that.validTo)
                && revision == that.revision
                && Arrays.equals(createdBy, that.createdBy)
                && sealed == that.sealed
                && createdAt.equals(that.createdAt)
                && schemaVersion == that.schemaVersion;
    }

    @Override
    public int hashCode() {
        return Objects.hash(validFrom, validTo, revision, Arrays.hashCode(createdBy), sealed, createdAt, schemaVersion);
    }

    @Override
    public String toString() {
        return "Meta[validFrom=" + validFrom + ", validTo=" + validTo + ", revision=" + revision + ", createdBy="
                + (createdBy == null ? "null" : createdBy.length + " bytes") + ", sealed=" + sealed + ", createdAt="
                + createdAt + ", schemaVersion=" + schemaVersion + "]";
    }
}
