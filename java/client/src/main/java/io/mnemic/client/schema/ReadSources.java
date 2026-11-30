// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.schema;

import java.util.List;
import java.util.Objects;
import org.jspecify.annotations.Nullable;

/**
 * Which reads of a statement each column's values came from, when the request asked for read sources.
 *
 * @param reads the reads, numbered in the order the entries first name them
 * @param entries the entries, in strictly ascending order of their paths
 */
public record ReadSources(List<Read> reads, List<Entry> entries) {
    /** Copies the lists. */
    public ReadSources {
        reads = List.copyOf(reads);
        entries = List.copyOf(entries);
    }

    /** How a read read its collection. */
    public enum Mode {
        /** The current versions. */
        CURRENT,
        /** The versions valid at one instant. */
        AS_OF,
        /** The versions valid over a range. */
        RANGE,
        /** The last version per key within a range. */
        LAST_PER,
        /** An instant per row. */
        PER_ROW,
        /** A read whose mode the server cannot name. */
        UNKNOWN
    }

    /** Whether an entry's values passed unchanged from one read or were computed from several. */
    public enum EntryKind {
        /** Passed unchanged from one row of one read. */
        ROW,
        /** Computed from rows of one or more reads. */
        COMPUTED
    }

    /**
     * One read of the statement.
     *
     * @param mode how it read
     * @param collectionId the stored collection it read, or 0 for a relation that is no stored collection
     * @param at the instant of an {@code AS_OF} read, in UTC ticks
     * @param from the start of a {@code RANGE} or {@code LAST_PER} read, in UTC ticks
     * @param to the end of a {@code RANGE} or {@code LAST_PER} read, in UTC ticks
     * @param validFrom the path of the read's {@code Meta.ValidFrom} in each row, empty when the row does not carry it
     * @param validTo the path of the read's {@code Meta.ValidTo} in each row, empty when the row does not carry it
     */
    public record Read(
            Mode mode,
            int collectionId,
            @Nullable Long at,
            @Nullable Long from,
            @Nullable Long to,
            List<Integer> validFrom,
            List<Integer> validTo) {
        /** Copies the paths. */
        public Read {
            Objects.requireNonNull(mode, "mode");
            validFrom = List.copyOf(validFrom);
            validTo = List.copyOf(validTo);
        }
    }

    /**
     * Which reads the values at a place in the rows came from.
     *
     * @param path the place: the first ordinal indexes the top-level fields, each further one the nested fields of the
     *     {@code OBJECT} before it
     * @param kind whether the values passed unchanged or were computed
     * @param reads the indices of the reads, in strictly ascending order
     */
    public record Entry(List<Integer> path, EntryKind kind, List<Integer> reads) {
        /** Copies the lists. */
        public Entry {
            Objects.requireNonNull(kind, "kind");
            path = List.copyOf(path);
            reads = List.copyOf(reads);
        }
    }
}
