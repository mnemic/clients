// SPDX-License-Identifier: Apache-2.0
package io.mnemic.codegen;

import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Set;
import org.jspecify.annotations.Nullable;

/**
 * A catalog's saved form, the JSON the Go and Python generators write: the server's release, the database and the
 * schema level, then the collections, enums and named types sorted by name, each keyed by its system collection's own
 * column names in their order, two spaces indented, text unescaped but for what JSON must escape, ending in a newline.
 * The same catalog saves to the same bytes in every one of the three generators, so one recorded catalog tests them all.
 */
final class CatalogJson {
    private CatalogJson() {}

    // Writing

    static String write(Catalog catalog) {
        StringBuilder out = new StringBuilder();
        Map<String, @Nullable Object> root = new LinkedHashMap<>();
        root.put("serverVersion", catalog.serverVersion());
        root.put("database", catalog.database());
        root.put("schemaLevel", catalog.schemaLevel());
        List<Object> collections = new ArrayList<>();
        for (Catalog.Collection each : catalog.collections()) {
            Map<String, @Nullable Object> entry = new LinkedHashMap<>();
            entry.put("Name", each.name());
            entry.put("PrimaryKey", each.primaryKey());
            entry.put("IsTemporal", each.temporal());
            entry.put("Discriminator", each.discriminator());
            entry.put("SubTypes", each.subtypes());
            entry.put("Fields", fields(each.fields()));
            collections.add(entry);
        }
        root.put("collections", collections);
        List<Object> enums = new ArrayList<>();
        for (Catalog.Enumeration each : catalog.enums()) {
            Map<String, @Nullable Object> entry = new LinkedHashMap<>();
            entry.put("Name", each.name());
            entry.put("UnderlyingType", each.underlyingType());
            List<Object> values = new ArrayList<>();
            for (Catalog.Member member : each.values()) {
                Map<String, @Nullable Object> value = new LinkedHashMap<>();
                value.put("Value", member.value());
                value.put("Description", member.description());
                values.add(value);
            }
            entry.put("Values", values);
            enums.add(entry);
        }
        root.put("enums", enums);
        List<Object> types = new ArrayList<>();
        for (Catalog.NamedType each : catalog.types()) {
            Map<String, @Nullable Object> entry = new LinkedHashMap<>();
            entry.put("Name", each.name());
            entry.put("Fields", fields(each.fields()));
            types.add(entry);
        }
        root.put("types", types);
        value(out, root, 0);
        return out.append('\n').toString();
    }

    private static List<Object> fields(List<Catalog.Field> fields) {
        List<Object> written = new ArrayList<>();
        for (Catalog.Field field : fields) {
            Map<String, @Nullable Object> entry = new LinkedHashMap<>();
            entry.put("FieldPath", field.fieldPath());
            entry.put("SubType", field.subType());
            entry.put("FieldName", field.fieldName());
            entry.put("FieldType", field.fieldType());
            entry.put("IsNullable", field.nullable());
            entry.put("IsPrimaryKey", field.primaryKey());
            entry.put("EnumName", field.enumName());
            entry.put("TypeName", field.typeName());
            entry.put("ArrayElementType", field.arrayElementType());
            entry.put("ArrayDimensions", field.arrayDimensions());
            entry.put("VectorDimensions", field.vectorDimensions());
            entry.put("IsPolymorphic", field.polymorphic());
            entry.put("DiscriminatorFieldName", field.discriminatorFieldName());
            entry.put("SubTypes", field.subTypes());
            entry.put("ReferencedCollection", field.referencedCollection());
            entry.put("IsPinned", field.pinned());
            entry.put("IsComputed", field.computed());
            entry.put("IsStoredComputed", field.storedComputed());
            entry.put("DefaultValue", field.defaultValue());
            written.add(entry);
        }
        return written;
    }

    private static void value(StringBuilder out, @Nullable Object value, int depth) {
        switch (value) {
            case null -> out.append("null");
            case String text -> string(out, text);
            case Boolean flag -> out.append(flag);
            case Integer number -> out.append(number);
            case Map<?, ?> object -> {
                if (object.isEmpty()) {
                    out.append("{}");
                    return;
                }
                out.append("{\n");
                int index = 0;
                for (Map.Entry<?, ?> entry : object.entrySet()) {
                    out.append("  ".repeat(depth + 1));
                    string(out, String.valueOf(entry.getKey()));
                    out.append(": ");
                    value(out, entry.getValue(), depth + 1);
                    out.append(++index < object.size() ? ",\n" : "\n");
                }
                out.append("  ".repeat(depth)).append('}');
            }
            case List<?> list -> {
                if (list.isEmpty()) {
                    out.append("[]");
                    return;
                }
                out.append("[\n");
                for (int index = 0; index < list.size(); index++) {
                    out.append("  ".repeat(depth + 1));
                    value(out, list.get(index), depth + 1);
                    out.append(index + 1 < list.size() ? ",\n" : "\n");
                }
                out.append("  ".repeat(depth)).append(']');
            }
            default ->
                throw new IllegalStateException(
                        "A catalog holds no " + value.getClass().getName() + ".");
        }
    }

    private static void string(StringBuilder out, String text) {
        out.append('"');
        for (int index = 0; index < text.length(); index++) {
            char each = text.charAt(index);
            switch (each) {
                case '"' -> out.append("\\\"");
                case '\\' -> out.append("\\\\");
                case '\b' -> out.append("\\b");
                case '\f' -> out.append("\\f");
                case '\n' -> out.append("\\n");
                case '\r' -> out.append("\\r");
                case '\t' -> out.append("\\t");
                default -> {
                    if (each < 0x20 || each == ' ' || each == ' ') {
                        out.append(String.format(Locale.ROOT, "\\u%04x", (int) each));
                    } else {
                        out.append(each);
                    }
                }
            }
        }
        out.append('"');
    }

    // Reading

    static Catalog read(String text) {
        Parser parser = new Parser(text);
        parser.skip();
        Object root = parser.value();
        parser.skip();
        if (parser.at < text.length()) {
            throw parser.error("text after the catalog");
        }
        Map<String, @Nullable Object> catalog = object(
                root,
                "the catalog",
                Set.of("serverVersion", "database", "schemaLevel", "collections", "enums", "types"));
        List<Catalog.Collection> collections = new ArrayList<>();
        for (Object each : list(catalog.get("collections"), "collections")) {
            Map<String, @Nullable Object> entry = object(
                    each,
                    "a collection",
                    Set.of("Name", "PrimaryKey", "IsTemporal", "Discriminator", "SubTypes", "Fields"));
            collections.add(new Catalog.Collection(
                    text(entry.get("Name"), "a collection's Name"),
                    text(entry.get("PrimaryKey"), "a collection's PrimaryKey"),
                    bool(entry.get("IsTemporal")),
                    optional(entry.get("Discriminator"), "a collection's Discriminator"),
                    texts(entry.get("SubTypes"), "a collection's SubTypes"),
                    fieldsOf(entry.get("Fields"))));
        }
        List<Catalog.Enumeration> enums = new ArrayList<>();
        for (Object each : list(catalog.get("enums"), "enums")) {
            Map<String, @Nullable Object> entry = object(each, "an enum", Set.of("Name", "UnderlyingType", "Values"));
            List<Catalog.Member> members = new ArrayList<>();
            for (Object value : list(entry.get("Values"), "an enum's Values")) {
                Map<String, @Nullable Object> member =
                        object(value, "an enum's member", Set.of("Value", "Description"));
                members.add(new Catalog.Member(
                        text(member.get("Value"), "a member's Value"),
                        text(member.get("Description"), "a member's Description")));
            }
            enums.add(new Catalog.Enumeration(
                    text(entry.get("Name"), "an enum's Name"),
                    text(entry.get("UnderlyingType"), "an enum's UnderlyingType"),
                    members));
        }
        List<Catalog.NamedType> types = new ArrayList<>();
        for (Object each : list(catalog.get("types"), "types")) {
            Map<String, @Nullable Object> entry = object(each, "a named type", Set.of("Name", "Fields"));
            types.add(new Catalog.NamedType(
                    text(entry.get("Name"), "a named type's Name"), fieldsOf(entry.get("Fields"))));
        }
        Object level = catalog.get("schemaLevel");
        if (!(level instanceof Long number) || number < 0 || number > Integer.MAX_VALUE) {
            throw new CodegenException("The catalog's JSON: schemaLevel is no schema level.");
        }
        return new Catalog(
                text(catalog.get("serverVersion"), "serverVersion"),
                text(catalog.get("database"), "database"),
                number.intValue(),
                collections,
                enums,
                types);
    }

    private static final Set<String> FIELD_KEYS = Set.of(
            "FieldPath",
            "SubType",
            "FieldName",
            "FieldType",
            "IsNullable",
            "IsPrimaryKey",
            "EnumName",
            "TypeName",
            "ArrayElementType",
            "ArrayDimensions",
            "VectorDimensions",
            "IsPolymorphic",
            "DiscriminatorFieldName",
            "SubTypes",
            "ReferencedCollection",
            "IsPinned",
            "IsComputed",
            "IsStoredComputed",
            "DefaultValue");

    private static List<Catalog.Field> fieldsOf(@Nullable Object value) {
        List<Catalog.Field> fields = new ArrayList<>();
        for (Object each : list(value, "Fields")) {
            Map<String, @Nullable Object> field = object(each, "a field", FIELD_KEYS);
            fields.add(new Catalog.Field(
                    text(field.get("FieldPath"), "a field's FieldPath"),
                    optional(field.get("SubType"), "a field's SubType"),
                    text(field.get("FieldName"), "a field's FieldName"),
                    text(field.get("FieldType"), "a field's FieldType"),
                    bool(field.get("IsNullable")),
                    bool(field.get("IsPrimaryKey")),
                    optional(field.get("EnumName"), "a field's EnumName"),
                    optional(field.get("TypeName"), "a field's TypeName"),
                    optional(field.get("ArrayElementType"), "a field's ArrayElementType"),
                    count(field.get("ArrayDimensions"), "a field's ArrayDimensions"),
                    count(field.get("VectorDimensions"), "a field's VectorDimensions"),
                    bool(field.get("IsPolymorphic")),
                    optional(field.get("DiscriminatorFieldName"), "a field's DiscriminatorFieldName"),
                    texts(field.get("SubTypes"), "a field's SubTypes"),
                    optional(field.get("ReferencedCollection"), "a field's ReferencedCollection"),
                    bool(field.get("IsPinned")),
                    bool(field.get("IsComputed")),
                    bool(field.get("IsStoredComputed")),
                    optional(field.get("DefaultValue"), "a field's DefaultValue")));
        }
        return fields;
    }

    @SuppressWarnings("unchecked") // The parser makes objects of string keys.
    private static Map<String, @Nullable Object> object(@Nullable Object value, String what, Set<String> keys) {
        if (!(value instanceof Map<?, ?> map)) {
            throw new CodegenException("The catalog's JSON: " + what + " is no object.");
        }
        for (Object key : map.keySet()) {
            if (!keys.contains(key)) {
                throw new CodegenException("The catalog's JSON: " + what + " has the unknown member " + key + ".");
            }
        }
        return (Map<String, @Nullable Object>) map;
    }

    private static List<?> list(@Nullable Object value, String what) {
        if (value == null) {
            return List.of();
        }
        if (!(value instanceof List<?> list)) {
            throw new CodegenException("The catalog's JSON: " + what + " is no array.");
        }
        return list;
    }

    private static String text(@Nullable Object value, String what) {
        if (!(value instanceof String text)) {
            throw new CodegenException("The catalog's JSON: " + what + " is no string.");
        }
        return text;
    }

    private static @Nullable String optional(@Nullable Object value, String what) {
        return value == null ? null : text(value, what);
    }

    private static List<String> texts(@Nullable Object value, String what) {
        List<String> texts = new ArrayList<>();
        for (Object each : list(value, what)) {
            texts.add(text(each, what));
        }
        return texts;
    }

    private static boolean bool(@Nullable Object value) {
        return Boolean.TRUE.equals(value);
    }

    private static @Nullable Integer count(@Nullable Object value, String what) {
        if (value == null) {
            return null;
        }
        if (!(value instanceof Long number) || number < 0 || number > Integer.MAX_VALUE) {
            throw new CodegenException("The catalog's JSON: " + what + " is no count.");
        }
        return number.intValue();
    }

    /** JSON text into maps, lists, strings, longs, booleans and nulls; nothing else a catalog holds. */
    private static final class Parser {
        final String text;
        int at;

        Parser(String text) {
            this.text = text;
        }

        CodegenException error(String what) {
            return new CodegenException("The catalog's JSON: " + what + " at offset " + at + ".");
        }

        void skip() {
            while (at < text.length() && " \t\r\n".indexOf(text.charAt(at)) >= 0) {
                at++;
            }
        }

        @Nullable
        Object value() {
            if (at >= text.length()) {
                throw error("the text ends where a value belongs");
            }
            char first = text.charAt(at);
            switch (first) {
                case '{' -> {
                    at++;
                    Map<String, @Nullable Object> object = new LinkedHashMap<>();
                    skip();
                    if (peek('}')) {
                        at++;
                        return object;
                    }
                    while (true) {
                        skip();
                        if (!peek('"')) {
                            throw error("a member's name is no string");
                        }
                        String key = string();
                        skip();
                        expect(':');
                        skip();
                        if (object.containsKey(key)) {
                            throw error("the member " + key + " is repeated");
                        }
                        object.put(key, value());
                        skip();
                        if (peek(',')) {
                            at++;
                            continue;
                        }
                        expect('}');
                        return object;
                    }
                }
                case '[' -> {
                    at++;
                    List<@Nullable Object> list = new ArrayList<>();
                    skip();
                    if (peek(']')) {
                        at++;
                        return list;
                    }
                    while (true) {
                        skip();
                        list.add(value());
                        skip();
                        if (peek(',')) {
                            at++;
                            continue;
                        }
                        expect(']');
                        return list;
                    }
                }
                case '"' -> {
                    return string();
                }
                case 't' -> {
                    word("true");
                    return true;
                }
                case 'f' -> {
                    word("false");
                    return false;
                }
                case 'n' -> {
                    word("null");
                    return null;
                }
                default -> {
                    int start = at;
                    if (peek('-')) {
                        at++;
                    }
                    while (at < text.length() && Character.isDigit(text.charAt(at))) {
                        at++;
                    }
                    if (at == start || (at == start + 1 && text.charAt(start) == '-')) {
                        throw error("an unexpected character");
                    }
                    if (at < text.length() && ".eE".indexOf(text.charAt(at)) >= 0) {
                        throw error("a number that is no integer");
                    }
                    try {
                        return Long.parseLong(text.substring(start, at));
                    } catch (NumberFormatException wide) {
                        throw error("a number outside 64 bits");
                    }
                }
            }
        }

        boolean peek(char expected) {
            return at < text.length() && text.charAt(at) == expected;
        }

        void expect(char expected) {
            if (!peek(expected)) {
                throw error("'" + expected + "' is missing");
            }
            at++;
        }

        void word(String word) {
            if (!text.startsWith(word, at)) {
                throw error("an unexpected word");
            }
            at += word.length();
        }

        String string() {
            expect('"');
            StringBuilder out = new StringBuilder();
            while (true) {
                if (at >= text.length()) {
                    throw error("a string does not end");
                }
                char each = text.charAt(at++);
                if (each == '"') {
                    return out.toString();
                }
                if (each < 0x20) {
                    throw error("a control character in a string");
                }
                if (each != '\\') {
                    out.append(each);
                    continue;
                }
                if (at >= text.length()) {
                    throw error("a string ends in an escape");
                }
                char escape = text.charAt(at++);
                switch (escape) {
                    case '"' -> out.append('"');
                    case '\\' -> out.append('\\');
                    case '/' -> out.append('/');
                    case 'b' -> out.append('\b');
                    case 'f' -> out.append('\f');
                    case 'n' -> out.append('\n');
                    case 'r' -> out.append('\r');
                    case 't' -> out.append('\t');
                    case 'u' -> {
                        if (at + 4 > text.length()) {
                            throw error("a \\u escape cut short");
                        }
                        try {
                            out.append((char) Integer.parseInt(text, at, at + 4, 16));
                        } catch (NumberFormatException wrong) {
                            throw error("a \\u escape without four hexadecimal digits");
                        }
                        at += 4;
                    }
                    default -> throw error("an unknown escape");
                }
            }
        }
    }
}
