// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.kit;

import static org.junit.jupiter.api.Assertions.assertDoesNotThrow;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;

import io.mnemic.client.MqlNames;
import io.mnemic.client.Statement;
import io.mnemic.client.internal.protocol.Malformed;
import io.mnemic.client.internal.protocol.MqlText;
import io.mnemic.client.internal.protocol.SchemaDecoder;
import io.mnemic.client.testing.Kit;
import java.io.ByteArrayOutputStream;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.stream.Stream;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.Arguments;
import org.junit.jupiter.params.provider.MethodSource;

/**
 * Every vector of the pinned kit's {@code names.json}: each name written as its text, by {@link MqlNames#bracket} and
 * the statement builder, and read back; each refused name refused by its rule; each bracketed text read as its name or
 * refused by its rule; and each statement scanned to what each of its {@code [} opens and where that ends. A written
 * name a field may take is a field name a result schema may carry, and every other is malformed there.
 */
class NamesKitTest {
    private static final Map<String, Object> NAMES = Kit.load("names.json");

    private static Stream<Arguments> entries(String member) {
        return Kit.objects(NAMES, member).stream().map(entry -> Arguments.of(Kit.string(entry, "case"), entry));
    }

    static Stream<Arguments> written() {
        return entries("written");
    }

    static Stream<Arguments> refused() {
        return entries("refused");
    }

    static Stream<Arguments> read() {
        return entries("read");
    }

    static Stream<Arguments> unread() {
        return entries("unread");
    }

    static Stream<Arguments> brackets() {
        return entries("brackets");
    }

    @ParameterizedTest(name = "{0}")
    @MethodSource("written")
    void writesTheNameAsItsTextAndReadsItBack(String name, Map<String, Object> entry) {
        String plain = Kit.string(entry, "name");
        String text = Kit.string(entry, "text");
        assertNull(MqlText.unwritable(plain));
        assertEquals(text, MqlNames.bracket(plain));
        assertEquals(text, Statement.builder().name(plain).build().text());
        assertEquals(List.of(plain), MqlNames.parse(text));
        assertEquals(
                List.of(new MqlText.Open(0, text.length(), MqlText.Kind.NAME)),
                MqlText.scan(text).opens());
        byte[] schema = schemaWithField(plain);
        if ((Boolean) Kit.get(entry, "field")) {
            assertDoesNotThrow(() -> SchemaDecoder.decode(schema, 0));
        } else {
            assertThrows(Malformed.class, () -> SchemaDecoder.decode(schema, 0));
        }
    }

    @ParameterizedTest(name = "{0}")
    @MethodSource("refused")
    void refusesToWriteTheNameByItsRule(String name, Map<String, Object> entry) {
        String plain = Kit.string(entry, "name");
        assertEquals(Kit.string(entry, "rule"), MqlText.unwritable(plain));
        assertThrows(IllegalArgumentException.class, () -> MqlNames.bracket(plain));
        assertThrows(IllegalArgumentException.class, () -> Statement.builder().name(plain));
    }

    @ParameterizedTest(name = "{0}")
    @MethodSource("read")
    void readsTheTextAsItsName(String name, Map<String, Object> entry) {
        String text = Kit.string(entry, "text");
        assertNull(MqlText.unreadable(text));
        assertEquals(List.of(Kit.string(entry, "name")), MqlNames.parse(text));
    }

    @ParameterizedTest(name = "{0}")
    @MethodSource("unread")
    void refusesToReadTheTextByItsRule(String name, Map<String, Object> entry) {
        String text = Kit.string(entry, "text");
        assertEquals(Kit.string(entry, "rule"), MqlText.unreadable(text));
        assertThrows(IllegalArgumentException.class, () -> MqlNames.parse(text));
    }

    @ParameterizedTest(name = "{0}")
    @MethodSource("brackets")
    void findsWhatEachBracketOpensAndWhereItEnds(String name, Map<String, Object> entry) {
        List<MqlText.Open> expected = new ArrayList<>();
        for (Map<String, Object> open : Kit.objects(entry, "opens")) {
            expected.add(new MqlText.Open(
                    Kit.integer(open, "at"),
                    Kit.integer(open, "end"),
                    MqlText.Kind.valueOf(Kit.string(open, "kind").toUpperCase(Locale.ROOT))));
        }
        MqlText.Scan scan = MqlText.scan(Kit.string(entry, "text"));
        assertEquals(expected, scan.opens());
        assertEquals(MqlText.State.CODE, scan.end());
    }

    /** A result schema of {@code [Id] INT32} and a nullable {@code STRING} of the given name. */
    private static byte[] schemaWithField(String name) {
        ByteArrayOutputStream bytes = new ByteArrayOutputStream();
        bytes.writeBytes(
                Kit.hex("ff01" + "01000000" + "0000" + "0200" + "01" + "0200" + "0200" + "4964" + "0c" + "0100"));
        byte[] encoded = name.getBytes(StandardCharsets.UTF_8);
        bytes.write(encoded.length & 0xff);
        bytes.write(encoded.length >>> 8);
        bytes.writeBytes(encoded);
        return bytes.toByteArray();
    }
}
