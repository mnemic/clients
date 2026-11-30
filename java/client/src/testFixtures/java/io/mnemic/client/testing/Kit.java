// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.testing;

import java.io.IOException;
import java.io.UncheckedIOException;
import java.math.BigDecimal;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.HexFormat;
import java.util.List;
import java.util.Map;

/**
 * The pinned manual's conformance kit, read from {@code spec/Protocol/Conformance/} when the tests run, never copied.
 * The build names the manual's folder in the system property {@code mnemic.spec}.
 */
public final class Kit {
    private static final HexFormat HEX = HexFormat.of();

    private Kit() {}

    /** The pinned manual's folder. */
    public static Path spec() {
        String configured = System.getProperty("mnemic.spec");
        Path folder = configured != null ? Path.of(configured) : Path.of("..", "..", "spec");
        if (!Files.isDirectory(folder.resolve("Protocol").resolve("Conformance"))) {
            throw new IllegalStateException("The pinned manual is not checked out at " + folder.toAbsolutePath()
                    + "; run git submodule update --init spec.");
        }
        return folder;
    }

    /** A kit file, parsed. */
    @SuppressWarnings("unchecked")
    public static Map<String, Object> load(String file) {
        Path path = spec().resolve("Protocol").resolve("Conformance").resolve(file);
        try {
            return (Map<String, Object>) Json.parse(Files.readString(path, StandardCharsets.UTF_8));
        } catch (IOException failure) {
            throw new UncheckedIOException(failure);
        }
    }

    /** A member of a kit object, with the JSON null as {@code null}. */
    public static Object get(Map<String, Object> object, String member) {
        if (!object.containsKey(member)) {
            throw new IllegalArgumentException("The kit object has no member '" + member + "': " + object.keySet());
        }
        return object.get(member);
    }

    /** A member that is a string. */
    public static String string(Map<String, Object> object, String member) {
        return (String) get(object, member);
    }

    /** A member that is a number holding an int. */
    public static int integer(Map<String, Object> object, String member) {
        return ((BigDecimal) get(object, member)).intValueExact();
    }

    /** A member that is an object. */
    @SuppressWarnings("unchecked")
    public static Map<String, Object> object(Map<String, Object> object, String member) {
        return (Map<String, Object>) get(object, member);
    }

    /** A member that is an array of objects. */
    @SuppressWarnings("unchecked")
    public static List<Map<String, Object>> objects(Map<String, Object> object, String member) {
        return (List<Map<String, Object>>) get(object, member);
    }

    /** Bytes written as lowercase hex. */
    public static byte[] hex(String text) {
        return HEX.parseHex(text);
    }

    /** Bytes as lowercase hex. */
    public static String hex(byte[] bytes) {
        return HEX.formatHex(bytes);
    }
}
