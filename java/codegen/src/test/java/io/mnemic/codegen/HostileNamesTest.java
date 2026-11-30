// SPDX-License-Identifier: Apache-2.0
package io.mnemic.codegen;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;
import static org.junit.jupiter.api.Assertions.fail;

import io.mnemic.client.CollectionDescriptor;
import io.mnemic.client.MqlNames;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.PrintStream;
import java.lang.reflect.Field;
import java.lang.reflect.Method;
import java.lang.reflect.Modifier;
import java.net.URL;
import java.net.URLClassLoader;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import javax.tools.JavaCompiler;
import javax.tools.ToolProvider;
import org.jspecify.annotations.Nullable;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

/**
 * A catalog whose names hold what would end a Java comment, a line or a string literal, a Unicode escape's text,
 * Javadoc's tags and HTML, Java's keywords, the types the file names, the members every record and the generated
 * records have, and the keys an object's prototype holds, generates a file that compiles with every warning and every
 * doc-comment problem an error, and whose descriptors, field names and enum values hold each name exactly.
 */
class HostileNamesTest {
    /**
     * Text that breaks generated code written carelessly; {@code Meta} and {@code Envelope}, the engine-managed
     * columns, are no field names MQL declares, so no catalog holds them.
     */
    private static final List<String> HOSTILE = List.of(
            "a*/b",
            "/* x",
            "c // d",
            "e -- f",
            "g\nh",
            "i\rj",
            "k\r\nl",
            "m\u2028n\u2029o",
            "p\u0085q",
            "r\"s",
            "t'u",
            "v\\w",
            "\\u000a\\u0022\\u002a/",
            "\\\\u000d",
            "{@code y",
            "@param z",
            "<b>&amp;</b>",
            "class",
            "record",
            "_",
            "var",
            "null",
            "String",
            "Object",
            "Override",
            "Fields",
            "Hostile",
            "hashCode",
            "toString",
            "getClass",
            "DECODER",
            "COLLECTION",
            "COLLECTIONS",
            "__proto__",
            "constructor",
            "prototype",
            "hasOwnProperty",
            "valueOf",
            "values",
            "value",
            "of");

    private static final String NAMESPACE = "Ns */ -- \"\\u000a";
    private static final String ORDERS = "[" + NAMESPACE + "].[Orders\n\r\u2028 */ ]]x]";
    private static final String PARTS = "[" + NAMESPACE + "].[__proto__]";
    private static final String STATUS = "[" + NAMESPACE + "].[Status \"*/\"]";
    private static final String MONEY = "[" + NAMESPACE + "].[Money\\u000a]";

    private static Catalog.Field field(
            String path,
            @Nullable String subtype,
            String type,
            boolean nullable,
            @Nullable String enumName,
            @Nullable String typeName,
            @Nullable String referenced,
            @Nullable String defaultValue) {
        String name = path.substring(path.lastIndexOf('.') + 1);
        return new Catalog.Field(
                path,
                subtype,
                name,
                type,
                nullable,
                path.equals("Id"),
                enumName,
                typeName,
                null,
                null,
                null,
                false,
                null,
                List.of(),
                referenced,
                false,
                false,
                false,
                defaultValue);
    }

    private static Catalog.Field plain(String name) {
        return field(name, null, "STRING", true, null, null, null, null);
    }

    static Catalog catalog() {
        List<Catalog.Field> orders = new ArrayList<>();
        orders.add(field("Id", null, "INT32", false, null, null, null, null));
        for (String name : HOSTILE) {
            orders.add(plain(name));
        }
        orders.add(field("Status", null, "INT32", true, STATUS, null, null, null));
        orders.add(field("Price", null, "OBJECT", true, null, MONEY, null, null));
        orders.add(field("Price.Amount", null, "DECIMAL", false, null, null, null, null));
        orders.add(field("Part", null, "INT32", true, null, null, PARTS, null));
        orders.add(field("Note", null, "STRING", true, null, null, null, "'*/ \\u000a\n{@code' -- x"));
        List<Catalog.Field> parts = List.of(
                field("Kind */\n", null, "STRING", false, null, null, null, null),
                field("Id", null, "INT32", false, null, null, null, null),
                field("Power", null, "INT32", true, null, null, null, null),
                field("Efficiency", "solar */\n\"", "DECIMAL", true, null, null, null, null),
                field("Blades", "class", "INT32", false, null, null, null, null));
        return new Catalog(
                "1.0.0 */\n\\u000a",
                "db */\r\n'\"\\u000a",
                7,
                List.of(
                        new Catalog.Collection(ORDERS, "Id", false, null, List.of(), orders),
                        new Catalog.Collection(
                                PARTS, "Id", false, "Kind */\n", List.of("solar */\n\"", "class"), parts)),
                List.of(new Catalog.Enumeration(
                        STATUS,
                        "INT32",
                        List.of(
                                new Catalog.Member("1", "*/ ends \"it\"\n\\u000a"),
                                new Catalog.Member("2", "class"),
                                new Catalog.Member("3", "values"),
                                new Catalog.Member("4", "__proto__"),
                                new Catalog.Member("5", "{@code <b>")))),
                List.of(new Catalog.NamedType(
                        MONEY, List.of(field("Amount", null, "DECIMAL", false, null, null, null, null)))));
    }

    @Test
    void hostileNamesGenerateAFileThatCompilesCleanAndHoldsEachNameExactly(@TempDir Path work) throws Exception {
        String generated = Generator.generate(catalog(), Generator.Options.of("hostile", "Hostile"));
        Path source = work.resolve("src/hostile/Hostile.java");
        Files.createDirectories(source.getParent());
        Files.writeString(source, generated, StandardCharsets.UTF_8);
        Path classes = work.resolve("classes");
        Files.createDirectories(classes);
        compile(source, classes, generated);

        try (URLClassLoader loader =
                new URLClassLoader(new URL[] {classes.toUri().toURL()}, HostileNamesTest.class.getClassLoader())) {
            Class<?> hostile = loader.loadClass("hostile.Hostile");
            Map<String, Set<String>> fields = new HashMap<>();
            Map<String, String> keys = new HashMap<>();
            for (Class<?> nested : hostile.getDeclaredClasses()) {
                CollectionDescriptor<?> descriptor = descriptor(nested);
                if (descriptor != null) {
                    fields.put(descriptor.name(), constants(nested));
                    keys.put(descriptor.name(), descriptor.primaryKey());
                }
                if (nested.isEnum()) {
                    List<Object> values = new ArrayList<>();
                    Method value = nested.getMethod("value");
                    for (Object member : nested.getEnumConstants()) {
                        values.add(value.invoke(member));
                    }
                    assertEquals(List.of(1, 2, 3, 4, 5), values, nested.getName());
                }
            }
            Set<String> ordersFields = new HashSet<>();
            for (Catalog.Field each : catalog().collections().get(0).fields()) {
                if (!each.fieldPath().contains(".")) {
                    ordersFields.add(MqlNames.bracket(each.fieldName()));
                }
            }
            assertEquals(Set.of(ORDERS, PARTS), fields.keySet(), "the collections, by their names");
            assertEquals(ordersFields, fields.get(ORDERS), "the names of " + ORDERS + "'s fields");
            assertEquals("Id", keys.get(ORDERS));
            @SuppressWarnings("unchecked")
            List<CollectionDescriptor<?>> all = (List<CollectionDescriptor<?>>)
                    hostile.getField("COLLECTIONS").get(null);
            assertEquals(
                    Set.of(ORDERS, PARTS),
                    new HashSet<>(all.stream().map(CollectionDescriptor::name).toList()));
        }
        assertTrue(generated.startsWith("// Generated by mnemic-codegen from Mnemic "), generated.substring(0, 200));
        // A line ends only where the generator ends one, for javac and for every tool that reads the file.
        for (char end : new char[] {'\r', '\u0085', '\u2028', '\u2029'}) {
            assertEquals(-1, generated.indexOf(end), "U+%04X in the file".formatted((int) end));
        }
    }

    private static @Nullable CollectionDescriptor<?> descriptor(Class<?> type) throws IllegalAccessException {
        for (Field each : type.getDeclaredFields()) {
            if (each.getName().equals("COLLECTION") && Modifier.isStatic(each.getModifiers())) {
                return (CollectionDescriptor<?>) each.get(null);
            }
        }
        return null;
    }

    /** The values of a record's {@code Fields} constants. */
    private static Set<String> constants(Class<?> type) throws IllegalAccessException {
        Set<String> values = new HashSet<>();
        for (Class<?> nested : type.getDeclaredClasses()) {
            if (nested.getSimpleName().equals("Fields")) {
                for (Field each : nested.getDeclaredFields()) {
                    values.add((String) each.get(null));
                }
            }
        }
        return values;
    }

    private static void compile(Path source, Path classes, String generated) throws IOException {
        JavaCompiler compiler = ToolProvider.getSystemJavaCompiler();
        ByteArrayOutputStream errors = new ByteArrayOutputStream();
        PrintStream stream = new PrintStream(errors, true, StandardCharsets.UTF_8);
        int result = compiler.run(
                null,
                stream,
                stream,
                "-classpath",
                System.getProperty("java.class.path"),
                "-d",
                classes.toString(),
                "-encoding",
                "UTF-8",
                "-proc:none",
                "-Xlint:all",
                "-Xdoclint:all,-missing",
                "-Werror",
                source.toString());
        if (result != 0) {
            fail("javac failed:\n" + errors.toString(StandardCharsets.UTF_8) + "\n" + generated);
        }
    }
}
