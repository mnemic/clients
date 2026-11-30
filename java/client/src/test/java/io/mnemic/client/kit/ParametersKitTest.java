// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.kit;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.internal.protocol.Parameters;
import io.mnemic.client.internal.protocol.WireReader;
import io.mnemic.client.internal.protocol.WireWriter;
import io.mnemic.client.testing.Kit;
import io.mnemic.client.testing.KitValues;
import java.util.Arrays;
import java.util.List;
import java.util.Map;
import java.util.stream.Stream;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.Arguments;
import org.junit.jupiter.params.provider.MethodSource;

/** Every vector of the pinned kit's {@code parameters.json}: each value encodes to its tag and bytes and decodes back. */
class ParametersKitTest {
    static Stream<Arguments> vectors() {
        return Kit.objects(Kit.load("parameters.json"), "parameters").stream()
                .map(vector -> Arguments.of(Kit.string(vector, "name"), vector));
    }

    @Test
    void theKitHasAVectorForEveryTag() {
        List<Integer> tags = Kit.objects(Kit.load("parameters.json"), "parameters").stream()
                .map(vector -> Kit.integer(vector, "tag"))
                .distinct()
                .sorted()
                .toList();
        assertEquals(List.of(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14), tags);
    }

    @ParameterizedTest(name = "{0}")
    @MethodSource("vectors")
    void encodesTheValueToItsTagAndBytes(String name, Map<String, Object> vector) {
        Object value = KitValues.fromKit(Kit.string(vector, "type"), vector.get("value"));
        WireWriter writer = new WireWriter();
        Parameters.write(writer, value);
        byte[] written = writer.toByteArray();
        assertEquals(Kit.integer(vector, "tag"), written[0] & 0xFF, "the tag");
        if (!Boolean.FALSE.equals(vector.get("encodeExact"))) {
            assertEquals(
                    Kit.string(vector, "bytes"),
                    Kit.hex(Arrays.copyOfRange(written, 1, written.length)),
                    "the bytes after the tag");
        }
    }

    @ParameterizedTest(name = "{0}")
    @MethodSource("vectors")
    void decodesTheTagAndBytesToTheValue(String name, Map<String, Object> vector) {
        byte[] bytes = Kit.hex(Kit.string(vector, "bytes"));
        WireReader reader = new WireReader(bytes, "A parameter");
        Object decoded = Parameters.read(reader, Kit.integer(vector, "tag"), "A parameter");
        reader.finish();
        assertTrue(
                KitValues.same(Kit.string(vector, "type"), vector.get("value"), decoded),
                () -> "decoded " + KitValues.describe(decoded) + " for " + vector.get("value"));
    }

    @ParameterizedTest(name = "{0}")
    @MethodSource("vectors")
    void aDecodedValueEncodesToTheSameBytes(String name, Map<String, Object> vector) {
        byte[] bytes = Kit.hex(Kit.string(vector, "bytes"));
        int tag = Kit.integer(vector, "tag");
        Object decoded = Parameters.read(new WireReader(bytes, "A parameter"), tag, "A parameter");
        WireWriter writer = new WireWriter();
        Parameters.write(writer, decoded);
        byte[] written = writer.toByteArray();
        assertArrayEquals(bytes, Arrays.copyOfRange(written, 1, written.length));
    }
}
