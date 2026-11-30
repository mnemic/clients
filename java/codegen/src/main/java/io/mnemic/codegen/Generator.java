// SPDX-License-Identifier: Apache-2.0
package io.mnemic.codegen;

import java.util.ArrayList;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Objects;
import java.util.Set;
import java.util.TreeSet;
import java.util.UUID;
import org.jspecify.annotations.Nullable;

/**
 * Writes the Java file of a catalog: one class named after the file, holding a record of each collection's rows, a
 * sealed interface and a record per subtype for a polymorphic collection or field, a record of each nested object and
 * named type, and a Java enum of each enum that carries its members' values. Each record carries a
 * {@link io.mnemic.client.RecordDecoder} that refuses a row or object of another shape, and each collection a
 * {@link io.mnemic.client.CollectionDescriptor} and the bracketed names of its fields. The same catalog always writes
 * the same text: entries sorted by name, fields in declared order, and the first line naming the server's release,
 * the database and its schema level.
 */
public final class Generator {
    private Generator() {}

    /** The system namespace, whose collections are generated only when a choice names them. */
    static final String SYSTEM = "Mnemic";

    /**
     * What to generate, and the file's names.
     *
     * @param packageName the file's package
     * @param className the file's class, which the file is named after
     * @param namespaces the namespaces whose collections, enums and named types to generate
     * @param collections the collections to generate
     */
    public record Options(String packageName, String className, List<String> namespaces, List<String> collections) {
        /** Checks the names are Java's. */
        public Options {
            Objects.requireNonNull(packageName, "packageName");
            Objects.requireNonNull(className, "className");
            namespaces = List.copyOf(namespaces);
            collections = List.copyOf(collections);
            if (!isPackage(packageName)) {
                throw new CodegenException("'" + packageName + "' is no Java package name.");
            }
            if (!isIdentifier(className)) {
                throw new CodegenException("'" + className + "' is no Java class name.");
            }
        }

        /** Every collection outside {@code [Mnemic]}, in a package and class. */
        public static Options of(String packageName, String className) {
            return new Options(packageName, className, List.of(), List.of());
        }
    }

    static boolean isIdentifier(String name) {
        if (name.isEmpty() || Names.KEYWORDS.contains(name) || !Character.isJavaIdentifierStart(name.codePointAt(0))) {
            return false;
        }
        return name.codePoints().allMatch(Character::isJavaIdentifierPart);
    }

    static boolean isPackage(String name) {
        if (name.isEmpty()) {
            return false;
        }
        for (String part : name.split("\\.", -1)) {
            if (!isIdentifier(part)) {
                return false;
            }
        }
        return true;
    }

    /** The scalar MQL types, the kind a decoder checks them by, and their Java types boxed and primitive. */
    private record Scalar(
            String kind, String boxed, @Nullable String primitive) {}

    private static final Map<String, Scalar> SCALARS = Map.ofEntries(
            Map.entry("BOOL", new Scalar("BOOL", "Boolean", "boolean")),
            Map.entry("INT8", new Scalar("INT8", "Byte", "byte")),
            Map.entry("INT16", new Scalar("INT16", "Short", "short")),
            Map.entry("INT32", new Scalar("INT32", "Integer", "int")),
            Map.entry("INT64", new Scalar("INT64", "Long", "long")),
            Map.entry("FLOAT32", new Scalar("FLOAT32", "Float", "float")),
            Map.entry("FLOAT64", new Scalar("FLOAT64", "Double", "double")),
            Map.entry("DECIMAL", new Scalar("DECIMAL", "BigDecimal", null)),
            Map.entry("GUID", new Scalar("GUID", "UUID", null)),
            Map.entry("DATETIME", new Scalar("DATETIME", "OffsetDateTime", null)),
            Map.entry("DATEONLY", new Scalar("DATEONLY", "LocalDate", null)),
            Map.entry("TIMEONLY", new Scalar("TIMEONLY", "LocalTime", null)),
            Map.entry("STRING", new Scalar("STRING", "String", null)),
            Map.entry("BYTES", new Scalar("BYTES", "byte[]", null)),
            Map.entry("VECTOR", new Scalar("VECTOR", "float[]", null)));

    /** The imports a type name stands for. */
    private static final Map<String, String> IMPORTS = Map.ofEntries(
            Map.entry("BigDecimal", "java.math.BigDecimal"),
            Map.entry("UUID", "java.util.UUID"),
            Map.entry("OffsetDateTime", "java.time.OffsetDateTime"),
            Map.entry("LocalDate", "java.time.LocalDate"),
            Map.entry("LocalTime", "java.time.LocalTime"),
            Map.entry("List", "java.util.List"),
            Map.entry("Nullable", "org.jspecify.annotations.Nullable"),
            Map.entry("Meta", "io.mnemic.client.Meta"),
            Map.entry("PinnedReference", "io.mnemic.client.PinnedReference"),
            Map.entry("RecordDecoder", "io.mnemic.client.RecordDecoder"),
            Map.entry("Field", "io.mnemic.client.RecordDecoder.Field"),
            Map.entry("Kind", "io.mnemic.client.RecordDecoder.Kind"),
            Map.entry("CollectionDescriptor", "io.mnemic.client.CollectionDescriptor"));

    /** The names no generated type may take: what the file imports, and the classes of java.lang it names. */
    private static final Set<String> RESERVED_TYPES = Set.of(
            "BigDecimal",
            "UUID",
            "OffsetDateTime",
            "LocalDate",
            "LocalTime",
            "List",
            "Nullable",
            "Meta",
            "PinnedReference",
            "RecordDecoder",
            "Field",
            "Kind",
            "CollectionDescriptor",
            "Fields",
            "String",
            "Object",
            "Boolean",
            "Byte",
            "Short",
            "Integer",
            "Long",
            "Float",
            "Double",
            "Override",
            "IllegalArgumentException",
            "Enum",
            "Record",
            "Math",
            "System",
            "Class",
            "Iterable",
            "Character",
            "Number",
            "Void");

    /** One field of the catalog with the fields nested in it. */
    private static final class Node {
        final Catalog.Field field;
        final List<Node> children = new ArrayList<>();

        Node(Catalog.Field field) {
            this.field = field;
        }

        String name() {
            return field.fieldName();
        }

        @Nullable
        String subtype() {
            return field.subType();
        }
    }

    /** A record component, or an accessor of a sealed interface: a field as Java holds it. */
    private static final class Component {
        final String column;
        final String name;
        final String kind;
        final int dimensions;
        final boolean nullable;
        final boolean extension;
        final String element;
        final @Nullable String primitive;
        final @Nullable String conversion;
        final List<String> notes;

        Component(
                String column,
                String name,
                String kind,
                int dimensions,
                boolean nullable,
                boolean extension,
                String element,
                @Nullable String primitive,
                @Nullable String conversion,
                List<String> notes) {
            this.column = column;
            this.name = name;
            this.kind = kind;
            this.dimensions = dimensions;
            this.nullable = nullable;
            this.extension = extension;
            this.element = element;
            this.primitive = primitive;
            this.conversion = conversion;
            this.notes = notes;
        }

        /** The component's declared Java type. */
        String type() {
            if (dimensions > 0) {
                String type = element;
                for (int level = 0; level < dimensions; level++) {
                    type = "List<" + type + ">";
                }
                return nullable ? "@Nullable " + type : type;
            }
            if (!nullable) {
                return primitive != null ? primitive : element;
            }
            if (element.endsWith("[]")) {
                return element.substring(0, element.length() - 2) + " @Nullable []";
            }
            return "@Nullable " + element;
        }

        /** The decoder's description of the field. */
        String decoderField() {
            StringBuilder field = new StringBuilder("Field.")
                    .append(nullable ? "nullable" : "of")
                    .append('(')
                    .append(Names.literal(column))
                    .append(", Kind.")
                    .append(kind)
                    .append(')');
            if (dimensions > 0) {
                field.append(".array(").append(dimensions).append(')');
            }
            if (extension) {
                field.append(".extension()");
            }
            if (conversion != null) {
                field.append(".as(").append(conversion).append(')');
            }
            return field.toString();
        }
    }

    /** A declaration of the file: an enum, a record, or a sealed interface of a polymorphic value. */
    private sealed interface Declaration permits EnumDeclaration, RecordDeclaration, VariantsDeclaration {}

    private record EnumDeclaration(String name, Catalog.Enumeration source, List<String> members)
            implements Declaration {}

    /** The collection a declaration describes the rows of: its descriptor and its fields' names. */
    private record CollectionInfo(
            Catalog.Collection source,
            Map<String, String> fields,
            @Nullable String discriminator,
            String primaryKey) {}

    private record RecordDeclaration(
            String name,
            String summary,
            String decoderSummary,
            List<Component> components,
            @Nullable String implemented,
            @Nullable CollectionInfo collection)
            implements Declaration {}

    private record Variant(String subtype, String record) {}

    private record VariantsDeclaration(
            String name,
            String summary,
            String decoderSummary,
            String discriminator,
            List<Component> base,
            List<Variant> variants,
            @Nullable CollectionInfo collection)
            implements Declaration {}

    /**
     * The file a catalog generates with the options.
     *
     * @throws CodegenException when the catalog names what it does not list, a type the generator does not know or a
     *     name MQL cannot write, empty, white space alone or holding NUL, or a choice names nothing in it
     */
    public static String generate(Catalog catalog, Options options) {
        return new Build(catalog, options).file();
    }

    /** One generation: the catalog's entries by their folded names, the names taken, and the declarations made. */
    private static final class Build {
        final Catalog catalog;
        final Options options;
        final Map<String, Catalog.Collection> collections = new LinkedHashMap<>();
        final Map<String, Catalog.Enumeration> enums = new LinkedHashMap<>();
        final Map<String, Catalog.NamedType> types = new LinkedHashMap<>();
        final Set<String> takenTypes;
        final Map<String, String> enumNames = new HashMap<>();
        final Map<String, String> typeNames = new HashMap<>();
        final List<Declaration> declarations = new ArrayList<>();
        final List<String> collectionTypes = new ArrayList<>();
        final Set<String> used = new TreeSet<>();

        Build(Catalog catalog, Options options) {
            this.catalog = catalog;
            this.options = options;
            for (Catalog.Collection each : catalog.collections()) {
                collections.put(Names.key(each.name()), each);
            }
            for (Catalog.Enumeration each : catalog.enums()) {
                enums.put(Names.key(each.name()), each);
            }
            for (Catalog.NamedType each : catalog.types()) {
                types.put(Names.key(each.name()), each);
            }
            Set<String> reserved = new java.util.HashSet<>(RESERVED_TYPES);
            reserved.add(options.className());
            this.takenTypes = Names.taken(reserved);
        }

        String file() {
            Selection selection = select();
            for (Catalog.Enumeration each : selection.enums) {
                enumNames.put(
                        Names.key(each.name()),
                        Names.unique(Names.typeName(Names.parts(each.name()).toArray(String[]::new)), takenTypes, ""));
            }
            for (Catalog.NamedType each : selection.types) {
                typeNames.put(
                        Names.key(each.name()),
                        Names.unique(Names.typeName(Names.parts(each.name()).toArray(String[]::new)), takenTypes, ""));
            }
            for (Catalog.Enumeration each : selection.enums) {
                declarations.add(enumeration(each));
            }
            for (Catalog.NamedType each : selection.types) {
                String name = Objects.requireNonNull(typeNames.get(Names.key(each.name())));
                List<Node> roots = tree(each.name(), each.fields());
                recordOf(
                        name,
                        Names.code(each.name()) + ", a named type: the value of an OBJECT declared with it.",
                        "Decodes the value of an OBJECT declared with " + Names.code(each.name())
                                + ", refusing one of another shape.",
                        each.name(),
                        roots,
                        null);
            }
            for (Catalog.Collection each : selection.collections) {
                collection(each);
            }
            return render();
        }

        // Choosing what to generate

        private record Selection(
                List<Catalog.Collection> collections, List<Catalog.Enumeration> enums, List<Catalog.NamedType> types) {}

        Selection select() {
            Set<String> chosen = new java.util.HashSet<>();
            Set<String> chosenEnums = new java.util.HashSet<>();
            Set<String> chosenTypes = new java.util.HashSet<>();
            if (options.namespaces().isEmpty() && options.collections().isEmpty()) {
                for (Map.Entry<String, Catalog.Collection> each : collections.entrySet()) {
                    if (!Names.same(Names.namespace(each.getValue().name()), SYSTEM)) {
                        chosen.add(each.getKey());
                    }
                }
            }
            for (String namespace : options.namespaces()) {
                boolean found = false;
                for (Map.Entry<String, Catalog.Collection> each : collections.entrySet()) {
                    if (Names.same(Names.namespace(each.getValue().name()), namespace)) {
                        chosen.add(each.getKey());
                        found = true;
                    }
                }
                for (Map.Entry<String, Catalog.Enumeration> each : enums.entrySet()) {
                    if (Names.same(Names.namespace(each.getValue().name()), namespace)) {
                        chosenEnums.add(each.getKey());
                        found = true;
                    }
                }
                for (Map.Entry<String, Catalog.NamedType> each : types.entrySet()) {
                    if (Names.same(Names.namespace(each.getValue().name()), namespace)) {
                        chosenTypes.add(each.getKey());
                        found = true;
                    }
                }
                if (!found) {
                    throw new CodegenException(
                            "The namespace '" + namespace + "' holds no collection, enum or named type.");
                }
            }
            for (String name : options.collections()) {
                String key = Names.key(name);
                if (!collections.containsKey(key)) {
                    throw new CodegenException("The catalog has no collection " + name + ".");
                }
                chosen.add(key);
            }
            List<List<Catalog.Field>> pending = new ArrayList<>();
            for (String key : chosen) {
                pending.add(Objects.requireNonNull(collections.get(key)).fields());
            }
            for (String key : chosenTypes) {
                pending.add(Objects.requireNonNull(types.get(key)).fields());
            }
            while (!pending.isEmpty()) {
                for (Catalog.Field field : pending.remove(pending.size() - 1)) {
                    String enumName = field.enumName();
                    if (enumName != null) {
                        chosenEnums.add(Names.key(enumName));
                    }
                    String typeName = field.typeName();
                    if (typeName != null) {
                        String key = Names.key(typeName);
                        Catalog.NamedType type = types.get(key);
                        if (type != null && chosenTypes.add(key)) {
                            pending.add(type.fields());
                        }
                    }
                }
            }
            List<String> missing = new ArrayList<>();
            for (String key : chosenEnums) {
                if (!enums.containsKey(key)) {
                    missing.add(key);
                }
            }
            if (!missing.isEmpty()) {
                missing.sort(Catalog::byCodePoint);
                throw new CodegenException("The catalog's fields use the enums " + String.join(", ", missing)
                        + ", which it does not list.");
            }
            return new Selection(
                    catalog.collections().stream()
                            .filter(each -> chosen.contains(Names.key(each.name())))
                            .toList(),
                    catalog.enums().stream()
                            .filter(each -> chosenEnums.contains(Names.key(each.name())))
                            .toList(),
                    catalog.types().stream()
                            .filter(each -> chosenTypes.contains(Names.key(each.name())))
                            .toList());
        }

        // Enums

        EnumDeclaration enumeration(Catalog.Enumeration source) {
            String name = Objects.requireNonNull(enumNames.get(Names.key(source.name())));
            String underlying = source.underlyingType().toUpperCase(Locale.ROOT);
            if (!Set.of("INT8", "INT16", "INT32", "INT64", "GUID").contains(underlying)) {
                throw new CodegenException("The enum " + source.name() + " has the underlying type "
                        + source.underlyingType() + ", which no enum may have.");
            }
            Set<String> taken = Names.taken(Set.of());
            List<String> members = new ArrayList<>();
            for (Catalog.Member member : source.values()) {
                value(source, underlying, member.value());
                members.add(Names.unique(Names.constantName(member.description(), "MEMBER"), taken, "_"));
            }
            if (underlying.equals("GUID")) {
                used.add("UUID");
            }
            return new EnumDeclaration(name, source, members);
        }

        /** A member's value as Java writes it, checked against the enum's type. */
        static String value(Catalog.Enumeration source, String underlying, String text) {
            if (underlying.equals("GUID")) {
                try {
                    UUID parsed = UUID.fromString(text.strip());
                    return Names.literal(parsed.toString());
                } catch (IllegalArgumentException wrong) {
                    throw new CodegenException(
                            "The enum " + source.name() + " has the member value '" + text + "', which is no GUID.");
                }
            }
            long value;
            try {
                value = Long.parseLong(text.strip());
            } catch (NumberFormatException wrong) {
                throw new CodegenException("The enum " + source.name() + " has the member value '" + text
                        + "', which is no " + underlying + ".");
            }
            long low;
            long high;
            switch (underlying) {
                case "INT8" -> {
                    low = Byte.MIN_VALUE;
                    high = Byte.MAX_VALUE;
                }
                case "INT16" -> {
                    low = Short.MIN_VALUE;
                    high = Short.MAX_VALUE;
                }
                case "INT32" -> {
                    low = Integer.MIN_VALUE;
                    high = Integer.MAX_VALUE;
                }
                default -> {
                    low = Long.MIN_VALUE;
                    high = Long.MAX_VALUE;
                }
            }
            if (value < low || value > high) {
                throw new CodegenException("The enum " + source.name() + " has the member value '" + text
                        + "', which is no " + underlying + ".");
            }
            return switch (underlying) {
                case "INT8" -> "(byte) " + value;
                case "INT16" -> "(short) " + value;
                case "INT64" -> value + "L";
                default -> Long.toString(value);
            };
        }

        // Fields

        /** The catalog's fields of an owner as a tree, each nested field under the one that holds it. */
        List<Node> tree(String owner, List<Catalog.Field> fields) {
            Map<String, Node> byPath = new HashMap<>();
            List<Node> roots = new ArrayList<>();
            for (Catalog.Field field : fields) {
                Node node = new Node(field);
                String path = field.fieldPath();
                if (path.equals(field.fieldName())) {
                    roots.add(node);
                } else {
                    if (!path.endsWith("." + field.fieldName())) {
                        throw new CodegenException(owner + ": the field path '" + path
                                + "' does not end with its name '" + field.fieldName() + "'.");
                    }
                    String parent =
                            path.substring(0, path.length() - field.fieldName().length() - 1);
                    while (parent.endsWith("[]")) {
                        parent = parent.substring(0, parent.length() - 2);
                    }
                    Node holder = byPath.get(parent);
                    if (holder == null) {
                        throw new CodegenException(
                                owner + ": the field '" + path + "' follows no field '" + parent + "'.");
                    }
                    holder.children.add(node);
                }
                byPath.put(path, node);
            }
            return roots;
        }

        /** The doc of a field: its notes, as a record's {@code @param} and an interface accessor's sentence give them. */
        List<String> notes(Catalog.Field field) {
            List<String> notes = new ArrayList<>();
            if (field.primaryKey()) {
                notes.add("the primary key");
            }
            if (field.computed()) {
                notes.add(field.storedComputed() ? "computed and stored" : "computed");
            }
            String referenced = field.referencedCollection();
            boolean array = field.fieldType().equalsIgnoreCase("ARRAY");
            if (field.pinned()) {
                String target = referenced == null ? "" : " to " + Names.code(referenced);
                notes.add(array ? "pinned references" + target : "a pinned reference" + target);
            } else if (referenced != null) {
                notes.add("references " + Names.code(referenced));
            }
            String defaultValue = field.defaultValue();
            if (defaultValue != null) {
                notes.add("defaults to " + Names.code(defaultValue));
            }
            return notes;
        }

        /**
         * The component of a field: its Java name taken from the table, its type, and the nested declarations its
         * objects need, made after the owner's.
         */
        Component component(
                String ownerType,
                String ownerName,
                Node node,
                Set<String> taken,
                boolean subtypeOwn,
                List<Runnable> nested) {
            Catalog.Field field = node.field;
            String column = field.fieldName();
            String name = Names.unique(Names.componentName(column), taken, "");
            // Every field is nullable exactly when the catalog declares it so, a subtype's own included: a subtype
            // that gains a NOT NULL field gives every stored version of it the field's default (code generation in
            // conventions.md).
            boolean nullable = field.nullable();
            List<String> notes = notes(field);
            String type = field.fieldType().toUpperCase(Locale.ROOT);
            int dimensions = 0;
            String elementType = type;
            if (type.equals("ARRAY")) {
                String element = field.arrayElementType();
                if (element == null) {
                    throw new CodegenException(
                            "The catalog gives the array " + ownerName + "." + field.fieldPath() + " no element type.");
                }
                elementType = element.toUpperCase(Locale.ROOT);
                dimensions = Math.max(1, Objects.requireNonNullElse(field.arrayDimensions(), 1));
                if (elementType.equals("ARRAY")) {
                    throw new CodegenException(ownerName + ": the field " + field.fieldPath()
                            + " has elements of the type ARRAY, which none may.");
                }
            }
            if (field.pinned()) {
                used.add("PinnedReference");
                return new Component(
                        column, name, "PINNED", dimensions, nullable, subtypeOwn, "PinnedReference", null, null, notes);
            }
            String enumName = field.enumName();
            if (enumName != null) {
                String javaEnum = Objects.requireNonNull(enumNames.get(Names.key(enumName)));
                Scalar scalar = Objects.requireNonNull(SCALARS.get(elementType), elementType);
                used.add(scalar.boxed());
                return new Component(
                        column,
                        name,
                        scalar.kind(),
                        dimensions,
                        nullable,
                        subtypeOwn,
                        javaEnum,
                        null,
                        "value -> " + javaEnum + ".of((" + scalar.boxed() + ") value)",
                        notes);
            }
            if (elementType.equals("OBJECT")) {
                String typeName = field.typeName();
                String javaType = typeName == null ? null : typeNames.get(Names.key(typeName));
                if (javaType == null) {
                    javaType = Names.unique(ownerType + Names.typeName(column), takenTypes, "");
                    String nestedType = javaType;
                    String path = field.fieldPath().replace("[]", "");
                    String described = (dimensions > 0 ? "An element of the field " : "The value of the field ")
                            + Names.code(path) + " of " + Names.code(ownerName);
                    boolean element = dimensions > 0;
                    nested.add(() -> nestedObject(nestedType, described, element, ownerName, node));
                }
                return new Component(
                        column,
                        name,
                        "OBJECT",
                        dimensions,
                        nullable,
                        subtypeOwn,
                        javaType,
                        null,
                        javaType + ".DECODER::decodeObject",
                        notes);
            }
            Scalar scalar = SCALARS.get(elementType);
            if (scalar == null) {
                throw new CodegenException(ownerName + ": the field " + field.fieldPath() + " has the type "
                        + field.fieldType() + ", which this generator does not know.");
            }
            used.add(scalar.boxed());
            return new Component(
                    column,
                    name,
                    scalar.kind(),
                    dimensions,
                    nullable,
                    subtypeOwn,
                    scalar.boxed(),
                    dimensions == 0 ? scalar.primitive() : null,
                    null,
                    notes);
        }

        /** The declarations of a nested object: a record, or a sealed interface and its subtypes' records. */
        void nestedObject(String name, String described, boolean element, String ownerName, Node node) {
            if (!node.field.polymorphic()) {
                recordOf(
                        name,
                        described + ".",
                        "Decodes " + (element ? "an element" : "the value") + ", refusing one of another shape.",
                        ownerName,
                        node.children,
                        null);
                return;
            }
            String discriminator = Objects.requireNonNullElse(node.field.discriminatorFieldName(), "_type");
            variantsOf(
                    name,
                    described,
                    element ? described : "A value" + described.substring("The value".length()),
                    "Decodes " + (element ? "an element" : "the value") + " as the subtype its "
                            + Names.code(discriminator) + " names, refusing one of another shape.",
                    ownerName,
                    discriminator,
                    node.children,
                    node.field.subTypes(),
                    null);
        }

        /** A record of fields, and after it the declarations of the objects nested in them. */
        void recordOf(
                String name,
                String summary,
                String decoderSummary,
                String ownerName,
                List<Node> fields,
                @Nullable CollectionInfo collection) {
            List<Runnable> nested = new ArrayList<>();
            Set<String> taken = Names.taken(Set.of());
            List<Component> components = new ArrayList<>();
            for (Node node : fields) {
                if (node.subtype() != null) {
                    continue;
                }
                components.add(component(name, ownerName, node, taken, false, nested));
            }
            if (collection != null) {
                components.add(meta(taken));
            }
            declarations.add(new RecordDeclaration(name, summary, decoderSummary, components, null, collection));
            for (Runnable each : nested) {
                each.run();
            }
        }

        Component meta(Set<String> taken) {
            used.add("Meta");
            return new Component(
                    "Meta",
                    Names.unique("meta", taken, ""),
                    "OBJECT",
                    0,
                    false,
                    false,
                    "Meta",
                    null,
                    "Meta.DECODER::decodeObject",
                    List.of("the engine-managed metadata of the row's version"));
        }

        Component envelope(Set<String> taken) {
            return new Component(
                    "Envelope",
                    Names.unique("envelope", taken, ""),
                    "BYTES",
                    0,
                    false,
                    false,
                    "byte[]",
                    null,
                    null,
                    List.of("the row's stored envelope, which holds its subtype's fields"));
        }

        /**
         * A polymorphic value's sealed interface of its base fields, then one record per subtype with the base fields
         * and its own, each nullable as the catalog declares it, and after them the declarations of their nested
         * objects.
         */
        void variantsOf(
                String name,
                String summary,
                String subtypeSummary,
                String decoderSummary,
                String ownerName,
                String discriminator,
                List<Node> fields,
                List<String> subtypes,
                @Nullable CollectionInfo collection) {
            List<Runnable> nested = new ArrayList<>();
            Set<String> taken = Names.taken(Set.of());
            List<Node> base = new ArrayList<>(
                    fields.stream().filter(node -> node.subtype() == null).toList());
            if (base.stream().noneMatch(node -> Names.same(node.name(), discriminator))) {
                base.add(0, new Node(synthetic(discriminator)));
            }
            Set<String> known = new TreeSet<>();
            for (String subtype : subtypes) {
                known.add(Names.key(subtype));
            }
            Set<String> strays = new TreeSet<>(Catalog::byCodePoint);
            for (Node node : fields) {
                String subtype = node.subtype();
                if (subtype != null && !known.contains(Names.key(subtype))) {
                    strays.add(subtype);
                }
            }
            if (!strays.isEmpty()) {
                throw new CodegenException(ownerName + ": fields belong to the subtypes " + String.join(", ", strays)
                        + ", which it does not list.");
            }
            List<Component> baseComponents = new ArrayList<>();
            for (Node node : base) {
                Component component = component(name, ownerName, node, taken, false, nested);
                if (Names.same(node.name(), discriminator)) {
                    List<String> notes = new ArrayList<>(List.of("the subtype's name, as the schema declares it"));
                    notes.addAll(component.notes);
                    component = new Component(
                            component.column,
                            component.name,
                            component.kind,
                            component.dimensions,
                            component.nullable,
                            false,
                            component.element,
                            component.primitive,
                            component.conversion,
                            notes);
                }
                baseComponents.add(component);
            }
            List<Component> engine = new ArrayList<>();
            if (collection != null) {
                engine.add(meta(taken));
                engine.add(envelope(taken));
            }
            List<Variant> variants = new ArrayList<>();
            List<Runnable> records = new ArrayList<>();
            for (String subtype : subtypes) {
                String record = Names.unique(name + Names.typeName(subtype), takenTypes, "");
                variants.add(new Variant(subtype, record));
                Set<String> own = new java.util.HashSet<>(taken);
                List<Component> components = new ArrayList<>(baseComponents);
                for (Node node : fields) {
                    String declared = node.subtype();
                    if (declared != null && Names.same(declared, subtype)) {
                        components.add(component(record, ownerName, node, own, true, nested));
                    }
                }
                components.addAll(engine);
                String recordSummary = subtypeSummary + " whose subtype is " + Names.code(subtype) + ".";
                records.add(() -> declarations.add(new RecordDeclaration(
                        record,
                        recordSummary,
                        "Decodes " + (collection != null ? "a row" : "a value") + " whose subtype is "
                                + Names.code(subtype) + ", refusing one of another shape.",
                        components,
                        name,
                        null)));
            }
            List<Component> accessors = new ArrayList<>(baseComponents);
            accessors.addAll(engine);
            StringBuilder choices = new StringBuilder();
            for (int index = 0; index < variants.size(); index++) {
                choices.append(index == 0 ? "a " : index == variants.size() - 1 ? " or a " : ", a ")
                        .append("{@link ")
                        .append(variants.get(index).record())
                        .append('}');
            }
            declarations.add(new VariantsDeclaration(
                    name,
                    summary + ": " + choices + ", by its " + Names.code(discriminator) + ".",
                    decoderSummary,
                    discriminator,
                    accessors,
                    variants,
                    collection));
            for (Runnable each : records) {
                each.run();
            }
            for (Runnable each : nested) {
                each.run();
            }
        }

        static Catalog.Field synthetic(String discriminator) {
            return new Catalog.Field(
                    discriminator,
                    null,
                    discriminator,
                    "STRING",
                    false,
                    false,
                    null,
                    null,
                    null,
                    0,
                    0,
                    false,
                    null,
                    List.of(),
                    null,
                    false,
                    false,
                    false,
                    null);
        }

        // Collections

        void collection(Catalog.Collection source) {
            String name =
                    Names.unique(Names.typeName(Names.parts(source.name()).toArray(String[]::new)), takenTypes, "");
            collectionTypes.add(name);
            List<Node> roots = tree(source.name(), source.fields());
            Names.bracketed(source.name(), source.primaryKey());
            String primaryKey = source.primaryKey();
            Map<String, String> fields = new LinkedHashMap<>();
            Set<String> takenConstants = Names.taken(Set.of());
            Set<String> seen = new java.util.HashSet<>();
            String discriminator = source.discriminator();
            if (discriminator != null && roots.stream().noneMatch(node -> Names.same(node.name(), discriminator))) {
                roots.add(0, new Node(synthetic(discriminator)));
            }
            for (Node node : roots) {
                if (seen.add(Names.key(node.name()))) {
                    fields.put(
                            Names.unique(
                                    Names.constantName(
                                            Names.componentName(node.name()).replace("_", ""), "FIELD"),
                                    takenConstants,
                                    ""),
                            Names.bracketed(source.name(), node.name()));
                }
            }
            String summary = "A row of " + Names.code(source.name()) + ", as " + Names.code("FROM " + source.name())
                    + " returns it";
            if (discriminator == null) {
                CollectionInfo info = new CollectionInfo(source, fields, null, primaryKey);
                recordOf(
                        name,
                        summary + ".",
                        "Decodes a row as " + Names.code("FROM " + source.name())
                                + " returns it, refusing one of another shape.",
                        source.name(),
                        roots,
                        info);
                return;
            }
            CollectionInfo info = new CollectionInfo(source, fields, discriminator, primaryKey);
            variantsOf(
                    name,
                    summary,
                    "A row of " + Names.code(source.name()),
                    "Decodes a row as " + Names.code("FROM " + source.name()) + " returns it, as the subtype its "
                            + Names.code(discriminator) + " names, refusing one of another shape.",
                    source.name(),
                    discriminator,
                    roots,
                    source.subtypes(),
                    info);
        }

        static String capitalized(String text) {
            return text.isEmpty() ? text : Character.toUpperCase(text.charAt(0)) + text.substring(1);
        }

        // Rendering

        String render() {
            Writer out = new Writer();
            for (Declaration each : declarations) {
                switch (each) {
                    case EnumDeclaration declaration -> writeEnum(out, declaration);
                    case RecordDeclaration declaration -> writeRecord(out, declaration);
                    case VariantsDeclaration declaration -> writeVariants(out, declaration);
                }
            }
            out.line(1, "/** Every collection generated here, by name. */");
            used.add("List");
            used.add("CollectionDescriptor");
            if (collectionTypes.isEmpty()) {
                out.line(1, "public static final List<CollectionDescriptor<?>> COLLECTIONS = List.of();");
            } else {
                out.line(1, "public static final List<CollectionDescriptor<?>> COLLECTIONS = List.of(");
                for (int index = 0; index < collectionTypes.size(); index++) {
                    out.line(
                            3,
                            collectionTypes.get(index) + ".COLLECTION"
                                    + (index + 1 < collectionTypes.size() ? "," : ");"));
                }
            }
            StringBuilder file = new StringBuilder();
            file.append("// Generated by mnemic-codegen from Mnemic ")
                    .append(Names.comment(catalog.serverVersion()))
                    .append(": database '")
                    .append(Names.comment(catalog.database()).replace("'", "\\'"))
                    .append("', schema level ")
                    .append(catalog.schemaLevel())
                    .append(".\n");
            file.append(
                    "// Do not edit: run mnemic-codegen again after a migration, and mnemic-codegen --check to find this"
                            + " file stale.\n\n");
            file.append("package ").append(options.packageName()).append(";\n\n");
            Set<String> imports = new TreeSet<>();
            for (String each : used) {
                String imported = IMPORTS.get(each);
                if (imported != null) {
                    imports.add(imported);
                }
            }
            for (String each : imports) {
                file.append("import ").append(each).append(";\n");
            }
            if (!imports.isEmpty()) {
                file.append('\n');
            }
            // The database is named in the first line only, so one catalog in two databases differs there alone.
            file.append("/** The collections, enums and named types of the database the first line names. */\n");
            file.append("public final class ").append(options.className()).append(" {\n");
            file.append("    private ").append(options.className()).append("() {}\n\n");
            file.append(out.text());
            file.append("}\n");
            return file.toString();
        }

        void writeEnum(Writer out, EnumDeclaration declaration) {
            Catalog.Enumeration source = declaration.source();
            String underlying = source.underlyingType().toUpperCase(Locale.ROOT);
            String javaType = switch (underlying) {
                case "INT8" -> "byte";
                case "INT16" -> "short";
                case "INT32" -> "int";
                case "INT64" -> "long";
                default -> "UUID";
            };
            String parameter = underlying.equals("GUID") ? "String" : javaType;
            out.line(
                    1,
                    "/** " + Names.code(source.name()) + ", an enum of " + underlying
                            + " values: a row carries a member's value, never its label. */");
            out.line(1, "public enum " + declaration.name() + " {");
            List<Catalog.Member> members = source.values();
            if (members.isEmpty()) {
                out.line(2, ";");
            }
            for (int index = 0; index < members.size(); index++) {
                Catalog.Member member = members.get(index);
                out.line(2, "/** " + Names.code(member.description()) + " */");
                out.line(
                        2,
                        declaration.members().get(index) + "(" + value(source, underlying, member.value()) + ")"
                                + (index + 1 < members.size() ? "," : ";"));
            }
            out.blank();
            out.line(2, "private final " + javaType + " value;");
            out.blank();
            out.line(2, declaration.name() + "(" + parameter + " value) {");
            out.line(3, underlying.equals("GUID") ? "this.value = UUID.fromString(value);" : "this.value = value;");
            out.line(2, "}");
            out.blank();
            out.line(2, "/** The member's value, which a row holds and a parameter binds. */");
            out.line(2, "public " + javaType + " value() {");
            out.line(3, "return value;");
            out.line(2, "}");
            out.blank();
            out.line(2, "/**");
            out.line(2, " * The member a value names.");
            out.line(2, " *");
            out.line(2, " * @throws IllegalArgumentException when no member has the value");
            out.line(2, " */");
            out.line(2, "public static " + declaration.name() + " of(" + javaType + " value) {");
            out.line(3, "for (" + declaration.name() + " member : values()) {");
            out.line(
                    4,
                    "if (" + (underlying.equals("GUID") ? "member.value.equals(value)" : "member.value == value")
                            + ") {");
            out.line(5, "return member;");
            out.line(4, "}");
            out.line(3, "}");
            out.line(
                    3,
                    "throw new IllegalArgumentException("
                            + Names.literal("No member of " + source.name() + " has the value ")
                            + " + value + \".\");");
            out.line(2, "}");
            out.line(1, "}");
            out.blank();
        }

        void writeDoc(Writer out, int indent, String summary, List<Component> components) {
            List<String> params = new ArrayList<>();
            for (Component component : components) {
                if (!component.notes.isEmpty()) {
                    params.add("@param " + component.name + " " + String.join("; ", component.notes));
                }
            }
            if (params.isEmpty()) {
                out.line(indent, "/** " + summary + " */");
                return;
            }
            out.line(indent, "/**");
            out.line(indent, " * " + summary);
            out.line(indent, " *");
            for (String param : params) {
                out.line(indent, " * " + param);
            }
            out.line(indent, " */");
        }

        void writeDecoder(Writer out, String type, String summary, List<Component> components) {
            used.add("RecordDecoder");
            used.add("List");
            out.line(2, "/** " + summary + " */");
            out.line(2, "public static final RecordDecoder<" + type + "> DECODER = RecordDecoder.of(");
            out.line(4, Names.literal(type) + ",");
            if (components.isEmpty()) {
                out.line(4, "List.of(),");
                out.line(4, "values -> new " + type + "());");
                return;
            }
            used.add("Field");
            used.add("Kind");
            out.line(4, "List.of(");
            for (int index = 0; index < components.size(); index++) {
                out.line(6, components.get(index).decoderField() + (index + 1 < components.size() ? "," : "),"));
            }
            out.line(4, "values -> new " + type + "(");
            for (int index = 0; index < components.size(); index++) {
                out.line(6, "values.get(" + index + ")" + (index + 1 < components.size() ? "," : "));"));
            }
        }

        void writeCollection(Writer out, int indent, String type, CollectionInfo info, boolean member) {
            Catalog.Collection source = info.source();
            out.blank();
            out.line(indent, "/** The names of " + Names.code(source.name()) + "'s fields, as MQL writes them. */");
            out.line(indent, (member ? "final" : "public static final") + " class Fields {");
            for (Map.Entry<String, String> each : info.fields().entrySet()) {
                out.line(
                        indent + 1,
                        "public static final String " + each.getKey() + " = " + Names.literal(each.getValue()) + ";");
            }
            out.blank();
            out.line(indent + 1, "private Fields() {}");
            out.line(indent, "}");
            out.blank();
            used.add("CollectionDescriptor");
            String discriminator = info.discriminator();
            out.line(
                    indent,
                    "/** " + Names.code(source.name()) + ": its name, its primary key and the decoder of its rows. */");
            out.line(
                    indent,
                    (member ? "" : "public static final ") + "CollectionDescriptor<" + type
                            + "> COLLECTION = new CollectionDescriptor<>(");
            out.line(indent + 2, Names.literal(source.name()) + ",");
            out.line(indent + 2, Names.literal(info.primaryKey()) + ",");
            out.line(indent + 2, source.temporal() + ",");
            out.line(indent + 2, (discriminator == null ? "null" : Names.literal(discriminator)) + ",");
            out.line(indent + 2, "DECODER);");
        }

        void writeRecord(Writer out, RecordDeclaration declaration) {
            for (Component component : declaration.components()) {
                if (component.nullable) {
                    used.add("Nullable");
                }
                if (component.dimensions > 0) {
                    used.add("List");
                }
            }
            writeDoc(out, 1, declaration.summary(), declaration.components());
            String implemented = declaration.implemented();
            String suffix = implemented == null ? " {" : " implements " + implemented + " {";
            if (declaration.components().isEmpty()) {
                out.line(1, "public record " + declaration.name() + "()" + suffix);
            } else {
                out.line(1, "public record " + declaration.name() + "(");
                for (int index = 0; index < declaration.components().size(); index++) {
                    Component component = declaration.components().get(index);
                    out.line(
                            3,
                            component.type() + " " + component.name
                                    + (index + 1 < declaration.components().size() ? "," : ")" + suffix));
                }
            }
            writeDecoder(out, declaration.name(), declaration.decoderSummary(), declaration.components());
            CollectionInfo info = declaration.collection();
            if (info != null) {
                writeCollection(out, 2, declaration.name(), info, false);
            }
            out.line(1, "}");
            out.blank();
        }

        void writeVariants(Writer out, VariantsDeclaration declaration) {
            used.add("RecordDecoder");
            used.add("List");
            out.line(1, "/** " + declaration.summary() + " */");
            StringBuilder permits = new StringBuilder();
            for (Variant variant : declaration.variants()) {
                permits.append(permits.isEmpty() ? "" : ", ").append(variant.record());
            }
            out.line(1, "public sealed interface " + declaration.name() + " permits " + permits + " {");
            out.line(2, "/** " + declaration.decoderSummary() + " */");
            out.line(2, "RecordDecoder<" + declaration.name() + "> DECODER = RecordDecoder.variants(");
            out.line(4, Names.literal(declaration.name()) + ",");
            out.line(4, Names.literal(declaration.discriminator()) + ",");
            out.line(4, "List.of(");
            for (int index = 0; index < declaration.variants().size(); index++) {
                Variant variant = declaration.variants().get(index);
                out.line(
                        6,
                        "RecordDecoder.variant(" + Names.literal(variant.subtype()) + ", " + variant.record()
                                + ".DECODER)"
                                + (index + 1 < declaration.variants().size() ? "," : "));"));
            }
            CollectionInfo info = declaration.collection();
            if (info != null) {
                writeCollection(out, 2, declaration.name(), info, true);
            }
            for (Component component : declaration.base()) {
                if (component.nullable) {
                    used.add("Nullable");
                }
                out.blank();
                if (!component.notes.isEmpty()) {
                    out.line(2, "/** " + capitalized(String.join("; ", component.notes)) + ". */");
                }
                out.line(2, component.type() + " " + component.name + "();");
            }
            out.line(1, "}");
            out.blank();
        }
    }

    /** Indented lines. */
    private static final class Writer {
        private final StringBuilder text = new StringBuilder();

        void line(int indent, String line) {
            text.append("    ".repeat(indent)).append(line).append('\n');
        }

        void blank() {
            text.append('\n');
        }

        String text() {
            return text.toString();
        }
    }
}
