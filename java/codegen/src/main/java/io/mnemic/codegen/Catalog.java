// SPDX-License-Identifier: Apache-2.0
package io.mnemic.codegen;

import io.mnemic.client.Connection;
import io.mnemic.client.Row;
import io.mnemic.client.Rows;
import java.util.ArrayList;
import java.util.Comparator;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import org.jspecify.annotations.Nullable;

/**
 * A database's catalog as the generator reads it: its collections, enums and named types, from the system collections
 * {@code [Mnemic].[Collections]}, {@code [Mnemic].[Enums]} and {@code [Mnemic].[Types]}, with the server's release, the
 * database and the schema level they describe. Every entry keeps the names and values of those collections' columns.
 *
 * @param serverVersion the server's release, as its Connect-Ok names it
 * @param database the database the catalog describes
 * @param schemaLevel the schema level the catalog was read at
 * @param collections the collections, sorted by name
 * @param enums the enums, sorted by name
 * @param types the named types, sorted by name
 */
public record Catalog(
        String serverVersion,
        String database,
        int schemaLevel,
        List<Collection> collections,
        List<Enumeration> enums,
        List<NamedType> types) {
    /** The statements that read the catalog, one system collection each. */
    static final String COLLECTIONS = "FROM [Mnemic].[Collections] ORDER BY [Name] SELECT [Name], [PrimaryKey], "
            + "[IsTemporal], [Discriminator], [SubTypes], [Fields]";

    static final String ENUMS = "FROM [Mnemic].[Enums] ORDER BY [Name] SELECT [Name], [UnderlyingType], [Values]";
    static final String TYPES = "FROM [Mnemic].[Types] ORDER BY [Name] SELECT [Name], [Fields]";

    /** How often the catalog is read again when a migration lands while it is read. */
    static final int ATTEMPTS = 3;

    /** Checks the parts are present, and sorts the entries by name, so a catalog listed in any order is the same. */
    public Catalog {
        Objects.requireNonNull(serverVersion, "serverVersion");
        Objects.requireNonNull(database, "database");
        collections = sorted(collections, Collection::name);
        enums = sorted(enums, Enumeration::name);
        types = sorted(types, NamedType::name);
    }

    private static <E> List<E> sorted(List<E> entries, java.util.function.Function<E, String> name) {
        List<E> copy = new ArrayList<>(entries);
        copy.sort(Comparator.comparing(name, Catalog::byCodePoint));
        return List.copyOf(copy);
    }

    /** Orders text by its code points, as the other clients' generators do. */
    static int byCodePoint(String left, String right) {
        int[] a = left.codePoints().toArray();
        int[] b = right.codePoints().toArray();
        return java.util.Arrays.compare(a, b);
    }

    /**
     * A row of {@code [Mnemic].[Collections]}.
     *
     * @param name the collection's name, such as {@code [Shop].[Products]}
     * @param primaryKey the primary key's field name
     * @param temporal whether the collection is temporal
     * @param discriminator the discriminator's field name of a polymorphic collection
     * @param subtypes the subtypes of a polymorphic collection, as the discriminator names them
     * @param fields the fields, in declared order
     */
    public record Collection(
            String name,
            String primaryKey,
            boolean temporal,
            @Nullable String discriminator,
            List<String> subtypes,
            List<Field> fields) {
        /** Checks the parts are present. */
        public Collection {
            Objects.requireNonNull(name, "name");
            Objects.requireNonNull(primaryKey, "primaryKey");
            subtypes = List.copyOf(subtypes);
            fields = List.copyOf(fields);
        }
    }

    /**
     * An entry of a {@code Fields} column: one field, nested ones included, by its path.
     *
     * @param fieldPath the path, such as {@code Lines[].Sku}
     * @param subType the subtype that declares the field, or {@code null} for a field every value has
     * @param fieldName the field's own name
     * @param fieldType the field's MQL type, such as {@code INT32} or {@code ARRAY}
     * @param nullable whether the field may be NULL
     * @param primaryKey whether the field is the primary key
     * @param enumName the enum the field's values are members of
     * @param typeName the named type an {@code OBJECT} is declared with
     * @param arrayElementType the type of an {@code ARRAY}'s elements
     * @param arrayDimensions the levels of an {@code ARRAY}, {@code null} for a field that is none
     * @param vectorDimensions the components of a {@code VECTOR}, {@code null} for a field that is none
     * @param polymorphic whether an {@code OBJECT} or {@code ARRAY OBJECT} has subtypes
     * @param discriminatorFieldName the discriminator of a polymorphic field
     * @param subTypes the subtypes of a polymorphic field
     * @param referencedCollection the collection the field references
     * @param pinned whether the field holds pinned references
     * @param computed whether the field is computed
     * @param storedComputed whether a computed field is stored
     * @param defaultValue the default, as MQL writes it
     */
    public record Field(
            String fieldPath,
            @Nullable String subType,
            String fieldName,
            String fieldType,
            boolean nullable,
            boolean primaryKey,
            @Nullable String enumName,
            @Nullable String typeName,
            @Nullable String arrayElementType,
            @Nullable Integer arrayDimensions,
            @Nullable Integer vectorDimensions,
            boolean polymorphic,
            @Nullable String discriminatorFieldName,
            List<String> subTypes,
            @Nullable String referencedCollection,
            boolean pinned,
            boolean computed,
            boolean storedComputed,
            @Nullable String defaultValue) {
        /** Checks the parts are present. */
        public Field {
            Objects.requireNonNull(fieldPath, "fieldPath");
            Objects.requireNonNull(fieldName, "fieldName");
            Objects.requireNonNull(fieldType, "fieldType");
            subTypes = List.copyOf(subTypes);
        }
    }

    /**
     * A row of {@code [Mnemic].[Enums]}.
     *
     * @param name the enum's name
     * @param underlyingType the MQL type of its values: {@code INT8} to {@code INT64}, or {@code GUID}
     * @param values its members
     */
    public record Enumeration(String name, String underlyingType, List<Member> values) {
        /** Checks the parts are present. */
        public Enumeration {
            Objects.requireNonNull(name, "name");
            Objects.requireNonNull(underlyingType, "underlyingType");
            values = List.copyOf(values);
        }
    }

    /**
     * A member of an enum.
     *
     * @param value the value a row holds, as text
     * @param description the member's label
     */
    public record Member(String value, String description) {
        /** Checks the parts are present. */
        public Member {
            Objects.requireNonNull(value, "value");
            Objects.requireNonNull(description, "description");
        }
    }

    /**
     * A row of {@code [Mnemic].[Types]}.
     *
     * @param name the named type's name
     * @param fields its fields, inherited ones first
     */
    public record NamedType(String name, List<Field> fields) {
        /** Checks the parts are present. */
        public NamedType {
            Objects.requireNonNull(name, "name");
            fields = List.copyOf(fields);
        }
    }

    /**
     * The catalog in its saved form, the JSON the Go and Python generators write: two spaces indented, keyed by the
     * system collections' own column names, ending in a newline. The same catalog saves to the same text in each.
     */
    public String toJson() {
        return CatalogJson.write(this);
    }

    /**
     * A catalog saved by {@link #toJson()}, or by the Go or Python generator, which generates what the server it came
     * from does.
     *
     * @throws CodegenException when the text is no catalog's JSON, a member unknown to it included
     */
    public static Catalog fromJson(String json) {
        return CatalogJson.read(json);
    }

    /**
     * Reads the catalog of the database a connection is bound to. The three system collections are read one after
     * another; a migration that lands meanwhile moves the schema level, and the catalog is read again, up to three
     * times.
     *
     * @throws CodegenException when the connection is bound to no database, or the catalog kept changing
     */
    public static Catalog read(Connection connection) {
        if (connection.database().isEmpty()) {
            throw new CodegenException("Code generation reads one database; the connection is bound to none.");
        }
        for (int attempt = 0; attempt < ATTEMPTS; attempt++) {
            int level = connection.schemaLevel();
            List<Collection> collections = new ArrayList<>();
            for (Row row : rows(connection, COLLECTIONS)) {
                collections.add(new Collection(
                        text(row, "Name"),
                        text(row, "PrimaryKey"),
                        bool(row.get("IsTemporal")),
                        optional(row.get("Discriminator")),
                        texts(row.get("SubTypes")),
                        fields(row)));
            }
            List<Enumeration> enums = new ArrayList<>();
            for (Row row : rows(connection, ENUMS)) {
                List<Member> members = new ArrayList<>();
                for (Object each : list(row.get("Values"))) {
                    Map<?, ?> member = object(each);
                    members.add(
                            new Member(String.valueOf(member.get("Value")), String.valueOf(member.get("Description"))));
                }
                enums.add(new Enumeration(text(row, "Name"), text(row, "UnderlyingType"), members));
            }
            List<NamedType> types = new ArrayList<>();
            for (Row row : rows(connection, TYPES)) {
                types.add(new NamedType(text(row, "Name"), fields(row)));
            }
            if (connection.schemaLevel() == level) {
                return new Catalog(connection.serverVersion(), connection.database(), level, collections, enums, types);
            }
        }
        throw new CodegenException(
                "The catalog kept changing while it was read: run the generator again once migrations end.");
    }

    private static List<Row> rows(Connection connection, String query) {
        try (Rows rows = connection.query(query)) {
            return rows.toList();
        }
    }

    private static List<Field> fields(Row row) {
        List<Field> fields = new ArrayList<>();
        for (Object each : list(row.get("Fields"))) {
            Map<?, ?> field = object(each);
            fields.add(new Field(
                    String.valueOf(field.get("FieldPath")),
                    optional(field.get("SubType")),
                    String.valueOf(field.get("FieldName")),
                    String.valueOf(field.get("FieldType")),
                    bool(field.get("IsNullable")),
                    bool(field.get("IsPrimaryKey")),
                    optional(field.get("EnumName")),
                    optional(field.get("TypeName")),
                    optional(field.get("ArrayElementType")),
                    count(field.get("ArrayDimensions")),
                    count(field.get("VectorDimensions")),
                    bool(field.get("IsPolymorphic")),
                    optional(field.get("DiscriminatorFieldName")),
                    texts(field.get("SubTypes")),
                    optional(field.get("ReferencedCollection")),
                    bool(field.get("IsPinned")),
                    bool(field.get("IsComputed")),
                    bool(field.get("IsStoredComputed")),
                    optional(field.get("DefaultValue"))));
        }
        return fields;
    }

    private static String text(Row row, String column) {
        Object value = row.get(column);
        if (!(value instanceof String text)) {
            throw new CodegenException(
                    "The catalog row's " + column + " is not a STRING, as the system-collections page describes it.");
        }
        return text;
    }

    private static @Nullable String optional(@Nullable Object value) {
        return value == null ? null : String.valueOf(value);
    }

    private static boolean bool(@Nullable Object value) {
        return value instanceof Boolean flag && flag;
    }

    private static @Nullable Integer count(@Nullable Object value) {
        return value instanceof Number number ? number.intValue() : null;
    }

    private static List<?> list(@Nullable Object value) {
        return value instanceof List<?> list ? list : List.of();
    }

    private static List<String> texts(@Nullable Object value) {
        List<String> texts = new ArrayList<>();
        for (Object each : list(value)) {
            texts.add(String.valueOf(each));
        }
        return texts;
    }

    private static Map<?, ?> object(@Nullable Object value) {
        if (!(value instanceof Map<?, ?> map)) {
            throw new CodegenException("A catalog entry is no OBJECT, as the system-collections page describes it.");
        }
        return map;
    }
}
