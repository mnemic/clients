// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.kit;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.internal.protocol.FrameReader;
import io.mnemic.client.internal.protocol.Frames;
import io.mnemic.client.internal.protocol.Malformed;
import io.mnemic.client.testing.Kit;
import io.mnemic.client.testing.KitFrames;
import io.mnemic.client.testing.Varies;
import java.util.List;
import java.util.Map;
import java.util.stream.Stream;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.Arguments;
import org.junit.jupiter.params.provider.MethodSource;

/**
 * Every frame of the pinned kit's {@code frames.json}: each client frame built from its fields, each server frame
 * parsed to its fields, each whole frame cut from the stream, and each malformed payload refused by its parser.
 */
class FramesKitTest {
    private static final Map<String, Object> FRAMES = Kit.load("frames.json");

    static Stream<Arguments> clientFrames() {
        return frames("client");
    }

    static Stream<Arguments> serverFrames() {
        return frames("server");
    }

    private static Stream<Arguments> frames(String direction) {
        return Kit.objects(FRAMES, "frames").stream()
                .filter(frame -> direction.equals(frame.get("direction")))
                .map(frame -> Arguments.of(Kit.string(frame, "name"), frame));
    }

    static Stream<Arguments> malformed() {
        return Kit.objects(FRAMES, "malformed").stream().map(frame -> Arguments.of(Kit.string(frame, "name"), frame));
    }

    @ParameterizedTest(name = "{0}")
    @MethodSource("clientFrames")
    void buildsTheClientFrameFromItsFields(String name, Map<String, Object> frame) {
        int opcode = Kit.integer(frame, "opcode");
        byte[] body = KitFrames.build(opcode, Kit.object(frame, "fields"));
        assertEquals(Kit.string(frame, "payload"), Kit.hex(body), "the payload");
        assertEquals(Kit.string(frame, "frame"), Kit.hex(Frames.frame(opcode, body)), "the frame");
    }

    @ParameterizedTest(name = "{0}")
    @MethodSource("serverFrames")
    void parsesTheServerFrameToItsFields(String name, Map<String, Object> frame) {
        List<String> differences = KitFrames.differences(
                Kit.integer(frame, "opcode"),
                Kit.hex(Kit.string(frame, "payload")),
                Kit.object(frame, "fields"),
                "/fields",
                Varies.offline());
        assertTrue(differences.isEmpty(), () -> String.join("\n", differences));
    }

    @ParameterizedTest(name = "{0}")
    @MethodSource({"serverFrames", "clientFrames"})
    void cutsTheWholeFrameFromTheStreamByteByByte(String name, Map<String, Object> frame) {
        byte[] whole = Kit.hex(Kit.string(frame, "frame"));
        FrameReader reader = new FrameReader();
        for (int index = 0; index < whole.length - 1; index++) {
            reader.feed(whole, index, 1);
            assertNull(reader.next(), "a frame before its last byte");
        }
        reader.feed(whole, whole.length - 1, 1);
        FrameReader.Frame cut = reader.next();
        assertNotNull(cut);
        assertEquals(Kit.integer(frame, "opcode"), cut.opcode());
        assertEquals(Kit.string(frame, "payload"), Kit.hex(cut.body()));
        reader.endOfStream();
    }

    @ParameterizedTest(name = "{0}")
    @MethodSource("malformed")
    void refusesTheMalformedPayload(String name, Map<String, Object> frame) {
        int opcode = Kit.integer(frame, "opcode");
        byte[] payload = Kit.hex(Kit.string(frame, "payload"));
        // An Ok's layout is decided by the request it answers, which the entry names.
        Map<String, Object> layout = "Connect".equals(frame.get("answers")) ? Map.of("protocolVersion", 1) : Map.of();
        assertThrows(Malformed.class, () -> KitFrames.fieldsOf(opcode, payload, layout));
    }
}
