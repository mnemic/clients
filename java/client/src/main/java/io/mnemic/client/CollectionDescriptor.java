// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import io.mnemic.client.internal.protocol.MqlText;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.Optional;
import org.jspecify.annotations.Nullable;

/**
 * A collection as code knows it: its bracketed name, its primary key's plain name, whether it is temporal, the plain
 * name of a polymorphic collection's discriminator, and the decoder of its rows, as a query without {@code SELECT}
 * returns them. The plain names index the fields, which a record's {@code Fields} write bracketed. The records
 * {@code mnemic-codegen} writes carry one each as {@code COLLECTION}.
 *
 * @param <T> the record of a row
 */
public final class CollectionDescriptor<T> {
    private final String name;
    private final String primaryKey;
    private final boolean temporal;
    private final @Nullable String discriminator;
    private final RowDecoder<T> decoder;

    /**
     * A collection's description.
     *
     * @param name the collection's name as MQL writes it, such as {@code [Shop].[Products]}
     * @param primaryKey the primary key's plain name, such as {@code Sku}
     * @param temporal whether the collection keeps the versions of its documents in time
     * @param discriminator the discriminator's plain name, {@code _type}, of a polymorphic collection
     * @param decoder the decoder of the collection's rows
     */
    public CollectionDescriptor(
            String name, String primaryKey, boolean temporal, @Nullable String discriminator, RowDecoder<T> decoder) {
        this.name = Objects.requireNonNull(name, "name");
        this.primaryKey = Objects.requireNonNull(primaryKey, "primaryKey");
        this.temporal = temporal;
        this.discriminator = discriminator;
        this.decoder = Objects.requireNonNull(decoder, "decoder");
    }

    /** The collection's name as MQL writes it. */
    public String name() {
        return name;
    }

    /** The primary key's plain name, such as {@code Sku}. */
    public String primaryKey() {
        return primaryKey;
    }

    /** Whether the collection is temporal. */
    public boolean temporal() {
        return temporal;
    }

    /** The discriminator's plain name, {@code _type}, for a polymorphic collection. */
    public Optional<String> discriminator() {
        return Optional.ofNullable(discriminator);
    }

    /** The decoder of the collection's rows. */
    public RowDecoder<T> decoder() {
        return decoder;
    }

    /** {@code FROM} the collection, the start of a query of its rows. */
    public String from() {
        return "FROM " + name;
    }

    /**
     * {@code FROM} the collection followed by clauses, such as {@code WHERE [Price] < @limit}, and their parameters. The
     * clauses are trimmed of the white space MQL skips between tokens, U+0020 and U+0009 to U+000D, and of no other
     * character, which reaches the server as written.
     */
    public Statement statement(String clauses, Map<String, ?> parameters) {
        String trimmed = MqlText.strip(Objects.requireNonNull(clauses, "clauses"));
        return Statement.of(trimmed.isEmpty() ? from() : from() + " " + trimmed, parameters);
    }

    /**
     * Runs {@code FROM} the collection followed by clauses, which must not select columns, and decodes every row.
     *
     * @throws ShapeException when a row has another shape, as a {@code SELECT} gives
     */
    public List<T> query(Connection connection, String clauses, Map<String, ?> parameters) {
        try (Rows rows = connection.query(statement(clauses, parameters))) {
            return rows.toList(decoder);
        }
    }

    /** Runs {@code FROM} the collection followed by clauses without parameters, and decodes every row. */
    public List<T> query(Connection connection, String clauses) {
        return query(connection, clauses, Map.of());
    }

    @Override
    public String toString() {
        return "CollectionDescriptor[" + name + "]";
    }
}
