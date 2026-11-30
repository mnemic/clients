// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.protocol;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;

import java.util.Arrays;
import java.util.UUID;
import java.util.function.Consumer;
import java.util.stream.Stream;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.Arguments;
import org.junit.jupiter.params.provider.MethodSource;

/** The writer grows under every field width: a field that does not fit lands in the grown buffer, not the old one. */
class WireWriterTest {
    static Stream<Arguments> fields() {
        UUID guid = UUID.fromString("0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13");
        return Stream.of(
                Arguments.of("u8", 1, (Consumer<WireWriter>) writer -> writer.u8(0xAB)),
                Arguments.of("i16", 2, (Consumer<WireWriter>) writer -> writer.i16(0x1234)),
                Arguments.of("i32", 4, (Consumer<WireWriter>) writer -> writer.i32(0x12345678)),
                Arguments.of("i64", 8, (Consumer<WireWriter>) writer -> writer.i64(0x1122334455667788L)),
                Arguments.of("guid", 16, (Consumer<WireWriter>) writer -> writer.guid(guid)),
                Arguments.of("bytes", 5, (Consumer<WireWriter>) writer -> writer.bytes(new byte[] {1, 2, 3, 4, 5})));
    }

    @ParameterizedTest(name = "{0}")
    @MethodSource("fields")
    void aFieldThatGrowsTheBufferIsWrittenIntoIt(String name, int width, Consumer<WireWriter> field) {
        WireWriter alone = new WireWriter(16);
        field.accept(alone);
        byte[] expected = alone.toByteArray();
        assertEquals(width, expected.length);
        for (int filler = 0; filler <= 40; filler++) {
            WireWriter writer = new WireWriter(16);
            for (int index = 0; index < filler; index++) {
                writer.u8(0);
            }
            field.accept(writer);
            byte[] written = writer.toByteArray();
            assertArrayEquals(
                    expected, Arrays.copyOfRange(written, filler, written.length), "after " + filler + " bytes");
        }
    }
}
