// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.kit;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.internal.protocol.Event;
import io.mnemic.client.internal.protocol.Malformed;
import io.mnemic.client.internal.protocol.RowDecoder;
import io.mnemic.client.internal.protocol.SchemaDecoder;
import io.mnemic.client.schema.ResultSchema;
import io.mnemic.client.testing.Kit;
import io.mnemic.client.testing.KitResults;
import io.mnemic.client.testing.KitSchema;
import io.mnemic.client.testing.Varies;
import java.util.List;
import java.util.Map;
import java.util.stream.Stream;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.Arguments;
import org.junit.jupiter.params.provider.MethodSource;

/**
 * Every case of the pinned kit's {@code results.json} decoded offline, its schema and rows compared with what the kit
 * says they decode to, and every malformed schema and row refused.
 */
class ResultsKitTest {
    private static final Map<String, Object> RESULTS = Kit.load("results.json");

    static Stream<Arguments> cases() {
        return Kit.objects(RESULTS, "cases").stream().map(entry -> Arguments.of(Kit.string(entry, "name"), entry));
    }

    static Stream<Arguments> malformed() {
        return Kit.objects(RESULTS, "malformed").stream().map(entry -> Arguments.of(Kit.string(entry, "name"), entry));
    }

    @ParameterizedTest(name = "{0}")
    @MethodSource("cases")
    void decodesTheSchemaAndRows(String name, Map<String, Object> entry) {
        Map<String, Object> expected = Kit.object(entry, "expected");
        ResultSchema schema = SchemaDecoder.decode(Kit.hex(Kit.string(entry, "schema")), 0);
        List<String> differences =
                KitSchema.differences(Kit.object(expected, "schema"), schema, "/expected/schema", Varies.offline());
        assertTrue(differences.isEmpty(), () -> String.join("\n", differences));

        RowDecoder decoder = new RowDecoder(schema);
        @SuppressWarnings("unchecked")
        List<String> rows = (List<String>) Kit.get(entry, "rows");
        List<Map<String, Object>> expectedRows = Kit.objects(expected, "rows");
        assertEquals(expectedRows.size(), rows.size(), "the rows");
        @SuppressWarnings("unchecked")
        List<Map<String, Object>> extensions =
                expected.containsKey("extensions") ? (List<Map<String, Object>>) expected.get("extensions") : null;
        for (int index = 0; index < rows.size(); index++) {
            Event.DecodedRow row = decoder.decode(Kit.hex(rows.get(index)), 0);
            List<String> rowDifferences = KitResults.rowDifferences(schema, expectedRows.get(index), row);
            int number = index;
            assertTrue(rowDifferences.isEmpty(), () -> "row " + number + ": " + String.join("\n", rowDifferences));
            if (extensions == null) {
                assertNull(row.extension(), "an extension of a result without a polymorphic mapping");
            } else {
                assertTrue(
                        KitResults.extensionMatches(schema, extensions.get(index), row),
                        () -> "row " + number + "'s extension " + row.extension());
            }
        }
    }

    @ParameterizedTest(name = "{0}")
    @MethodSource("malformed")
    void refusesTheMalformedSchemaOrRow(String name, Map<String, Object> entry) {
        byte[] schemaBytes = Kit.hex(Kit.string(entry, "schema"));
        @SuppressWarnings("unchecked")
        List<String> rows = (List<String>) Kit.get(entry, "rows");
        if (rows.isEmpty()) {
            assertThrows(Malformed.class, () -> SchemaDecoder.decode(schemaBytes, 0));
            return;
        }
        ResultSchema schema = SchemaDecoder.decode(schemaBytes, 0);
        RowDecoder decoder = new RowDecoder(schema);
        assertEquals(1, rows.size(), "a malformed entry holds one row");
        assertThrows(Malformed.class, () -> decoder.decode(Kit.hex(rows.get(0)), 0));
    }
}
