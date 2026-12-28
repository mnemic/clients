// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.fuzz;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.FaultCategory;
import io.mnemic.client.internal.protocol.ClientProtocol;
import io.mnemic.client.internal.protocol.ConnectRequest;
import io.mnemic.client.internal.protocol.Event;
import io.mnemic.client.internal.protocol.FrameReader;
import io.mnemic.client.internal.protocol.Frames;
import io.mnemic.client.internal.protocol.Malformed;
import io.mnemic.client.internal.protocol.Parameters;
import io.mnemic.client.internal.protocol.RowDecoder;
import io.mnemic.client.internal.protocol.SchemaDecoder;
import io.mnemic.client.internal.protocol.Text;
import io.mnemic.client.internal.protocol.WireReader;
import io.mnemic.client.schema.ResultSchema;
import io.mnemic.client.testing.Kit;
import io.mnemic.client.testing.KitFrames;
import java.nio.ByteBuffer;
import java.nio.charset.CharacterCodingException;
import java.nio.charset.CodingErrorAction;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.Map;
import net.jqwik.api.Arbitraries;
import net.jqwik.api.Arbitrary;
import net.jqwik.api.Combinators;
import net.jqwik.api.ForAll;
import net.jqwik.api.Property;
import net.jqwik.api.Provide;
import net.jqwik.api.constraints.Size;

/**
 * Every decoder fed random bytes and the kit's bytes mutated, flipped, cut and extended: each either decodes or refuses
 * the input as {@link Malformed}, and throws nothing else, as fail-closed decoding requires.
 */
class DecoderFuzzTest {
    /** The layout of an Error answering a request that asked for its commit's outcome. */
    private static final Map<String, Object> ASKED_OUTCOME = Map.of("outcome", 1);

    // A Connect-Ok whose Connect asked for the group of its server.
    private static final Map<String, Object> ASKED_GROUP = Map.of("protocolVersion", 1, "serverGroup", Map.of());

    private static final int[] SERVER_OPCODES = {
        Frames.SESSION_ENDED,
        Frames.SERVER_GROUP,
        Frames.STATEMENT_ANNOTATIONS,
        Frames.OK,
        Frames.ERROR,
        Frames.RESULT_END,
        Frames.MQL_OK,
        Frames.PONG,
        Frames.CHANGE_NOTIFICATION,
        Frames.SCHEMA_CHANGED,
        Frames.PLUGIN_NOTIFICATION,
        Frames.SUBSCRIPTION_ENDED,
        Frames.SESSION_TERMINATED
    };

    private static final List<byte[]> FRAME_PAYLOADS = new ArrayList<>();
    private static final List<Integer> FRAME_OPCODES = new ArrayList<>();
    private static final List<byte[]> SCHEMAS = new ArrayList<>();
    private static final List<List<byte[]>> ROWS = new ArrayList<>();

    static {
        Map<String, Object> frames = Kit.load("frames.json");
        for (String member : List.of("frames", "malformed")) {
            for (Map<String, Object> frame : Kit.objects(frames, member)) {
                if (!"client".equals(frame.get("direction"))) {
                    FRAME_PAYLOADS.add(Kit.hex(Kit.string(frame, "payload")));
                    FRAME_OPCODES.add(Kit.integer(frame, "opcode"));
                }
            }
        }
        Map<String, Object> results = Kit.load("results.json");
        for (String member : List.of("cases", "malformed")) {
            for (Map<String, Object> entry : Kit.objects(results, member)) {
                SCHEMAS.add(Kit.hex(Kit.string(entry, "schema")));
                @SuppressWarnings("unchecked")
                List<String> rows = (List<String>) Kit.get(entry, "rows");
                ROWS.add(rows.stream().map(Kit::hex).toList());
            }
        }
    }

    /** A kit input with mutations: bytes replaced, the input cut short or extended. */
    private static Arbitrary<byte[]> mutated(Arbitrary<byte[]> inputs) {
        Arbitrary<List<int[]>> edits = Combinators.combine(
                        Arbitraries.integers().between(0, 3),
                        Arbitraries.integers().between(0, 4096),
                        Arbitraries.integers().between(0, 255))
                .as((kind, position, value) -> new int[] {kind, position, value})
                .list()
                .ofMinSize(1)
                .ofMaxSize(4);
        return Combinators.combine(inputs, edits).as((input, list) -> {
            byte[] data = input.clone();
            for (int[] edit : list) {
                int position = data.length == 0 ? 0 : edit[1] % data.length;
                switch (edit[0]) {
                    case 0 -> {
                        if (data.length > 0) {
                            data[position] = (byte) edit[2];
                        }
                    }
                    case 1 -> {
                        if (data.length > 0) {
                            data[position] ^= (byte) (1 << (edit[2] & 7));
                        }
                    }
                    case 2 -> data = Arrays.copyOf(data, position);
                    default -> {
                        data = Arrays.copyOf(data, data.length + 1);
                        data[data.length - 1] = (byte) edit[2];
                    }
                }
            }
            return data;
        });
    }

    private static void refusesOnlyAsMalformed(Runnable decode) {
        try {
            decode.run();
        } catch (Malformed refused) {
            // Refused as the protocol requires.
        }
    }

    @Provide
    Arbitrary<Integer> serverOpcodes() {
        return Arbitraries.of(Arrays.stream(SERVER_OPCODES).boxed().toList());
    }

    @Property
    void aServerFrameParserRefusesRandomBytesOnlyAsMalformed(
            @ForAll("serverOpcodes") int opcode, @ForAll @Size(max = 300) byte[] payload) {
        refusesOnlyAsMalformed(() -> KitFrames.fieldsOf(opcode, payload, Map.of()));
        refusesOnlyAsMalformed(() -> KitFrames.fieldsOf(opcode, payload, ASKED_OUTCOME));
        refusesOnlyAsMalformed(() -> KitFrames.fieldsOf(opcode, payload, ASKED_GROUP));
    }

    @Provide
    Arbitrary<Object[]> mutatedFrames() {
        return Arbitraries.integers()
                .between(0, FRAME_PAYLOADS.size() - 1)
                .flatMap(index -> mutated(Arbitraries.just(FRAME_PAYLOADS.get(index)))
                        .map(payload -> new Object[] {FRAME_OPCODES.get(index), payload}));
    }

    @Property
    void aServerFrameParserRefusesAMutatedKitFrameOnlyAsMalformed(@ForAll("mutatedFrames") Object[] frame) {
        refusesOnlyAsMalformed(() -> KitFrames.fieldsOf((Integer) frame[0], (byte[]) frame[1], Map.of()));
        refusesOnlyAsMalformed(() -> KitFrames.fieldsOf((Integer) frame[0], (byte[]) frame[1], ASKED_OUTCOME));
        refusesOnlyAsMalformed(() -> KitFrames.fieldsOf((Integer) frame[0], (byte[]) frame[1], ASKED_GROUP));
    }

    @Provide
    Arbitrary<byte[]> mutatedSchemas() {
        return mutated(Arbitraries.of(SCHEMAS));
    }

    @Property
    void theSchemaDecoderRefusesAMutatedKitSchemaOnlyAsMalformed(@ForAll("mutatedSchemas") byte[] schema) {
        refusesOnlyAsMalformed(() -> SchemaDecoder.decode(schema, 0));
    }

    @Property
    void theSchemaDecoderRefusesRandomBytesOnlyAsMalformed(@ForAll @Size(max = 400) byte[] schema) {
        refusesOnlyAsMalformed(() -> SchemaDecoder.decode(schema, 0));
    }

    @Provide
    Arbitrary<Object[]> mutatedRows() {
        List<Integer> withRows = new ArrayList<>();
        for (int index = 0; index < ROWS.size(); index++) {
            if (!ROWS.get(index).isEmpty()) {
                withRows.add(index);
            }
        }
        return Arbitraries.of(withRows)
                .flatMap(index ->
                        mutated(Arbitraries.of(ROWS.get(index))).map(row -> new Object[] {SCHEMAS.get(index), row}));
    }

    @Property
    void theRowDecoderRefusesAMutatedKitRowOnlyAsMalformed(@ForAll("mutatedRows") Object[] input) {
        ResultSchema schema;
        try {
            schema = SchemaDecoder.decode((byte[]) input[0], 0);
        } catch (Malformed malformedSchema) {
            return;
        }
        RowDecoder decoder = new RowDecoder(schema);
        refusesOnlyAsMalformed(() -> decoder.decode((byte[]) input[1], 0));
    }

    @Provide
    Arbitrary<Object[]> randomRows() {
        List<byte[]> schemas = new ArrayList<>();
        for (int index = 0; index < ROWS.size(); index++) {
            if (!ROWS.get(index).isEmpty()) {
                schemas.add(SCHEMAS.get(index));
            }
        }
        return Combinators.combine(
                        Arbitraries.of(schemas),
                        Arbitraries.bytes().array(byte[].class).ofMaxSize(300))
                .as((schema, row) -> new Object[] {schema, row});
    }

    @Property
    void theRowDecoderRefusesRandomBytesOnlyAsMalformed(@ForAll("randomRows") Object[] input) {
        ResultSchema schema;
        try {
            schema = SchemaDecoder.decode((byte[]) input[0], 0);
        } catch (Malformed malformedSchema) {
            return;
        }
        RowDecoder decoder = new RowDecoder(schema);
        refusesOnlyAsMalformed(() -> decoder.decode((byte[]) input[1], 0));
    }

    @Property
    void aParameterValueRefusesRandomBytesOnlyAsMalformed(
            @ForAll("parameterTags") int tag, @ForAll @Size(max = 64) byte[] value) {
        refusesOnlyAsMalformed(() -> {
            WireReader reader = new WireReader(value, "A parameter");
            Parameters.read(reader, tag, "A parameter");
            reader.finish();
        });
    }

    @Provide
    Arbitrary<Integer> parameterTags() {
        return Arbitraries.integers().between(0, 20);
    }

    @Property
    void theFrameReaderCutsOrRefusesAsFramingOnly(@ForAll @Size(max = 64) List<@Size(max = 40) byte[]> chunks) {
        FrameReader reader = new FrameReader();
        try {
            for (byte[] chunk : chunks) {
                reader.feed(chunk, 0, chunk.length);
                while (reader.next() != null) {
                    // Cut every complete frame.
                }
            }
            reader.endOfStream();
        } catch (Malformed refused) {
            assertEquals(FaultCategory.FRAMING, refused.category());
        }
    }

    @Property
    void theConnectionFaultsOnAnyBytesAndNeverThrows(@ForAll @Size(max = 32) List<@Size(max = 64) byte[]> chunks) {
        ClientProtocol core = new ClientProtocol();
        long connect = core.connect(new ConnectRequest("shop", "app", "s3cret", List.of()));
        core.dataToSend();
        byte[] connectOk = Frames.frame(
                Frames.OK, Kit.hex("%08x0100000001000500312e302e30".formatted(Integer.reverseBytes((int) connect))));
        core.receiveData(connectOk);
        core.execute("FROM [Shop].[Orders]", Map.of(), Frames.ExecuteOptions.NONE);
        List<Event> events = new ArrayList<>();
        for (byte[] chunk : chunks) {
            events.addAll(core.receiveData(chunk));
        }
        events.addAll(core.receiveEof());
        assertTrue(events.stream().anyMatch(event -> event instanceof Event.ConnectionClosed));
    }

    /** Bytes drawn mostly from the boundaries of UTF-8's sequences, so valid and invalid text both occur. */
    @Provide
    Arbitrary<byte[]> utf8Boundaries() {
        Arbitrary<Byte> boundary = Arbitraries.of(
                (byte) 0x00,
                (byte) 0x41,
                (byte) 0x7F,
                (byte) 0x80,
                (byte) 0x8F,
                (byte) 0x90,
                (byte) 0x9F,
                (byte) 0xA0,
                (byte) 0xBF,
                (byte) 0xC0,
                (byte) 0xC1,
                (byte) 0xC2,
                (byte) 0xDF,
                (byte) 0xE0,
                (byte) 0xE1,
                (byte) 0xEC,
                (byte) 0xED,
                (byte) 0xEE,
                (byte) 0xEF,
                (byte) 0xF0,
                (byte) 0xF1,
                (byte) 0xF3,
                (byte) 0xF4,
                (byte) 0xF5,
                (byte) 0xF8,
                (byte) 0xFF);
        return Arbitraries.frequencyOf(
                        net.jqwik.api.Tuple.of(4, boundary), net.jqwik.api.Tuple.of(1, Arbitraries.bytes()))
                .array(byte[].class)
                .ofMaxSize(12);
    }

    @Property(tries = 5000)
    void strictUtf8AgreesWithTheJdksStrictDecoder(@ForAll("utf8Boundaries") byte[] bytes) {
        boolean jdk;
        try {
            StandardCharsets.UTF_8
                    .newDecoder()
                    .onMalformedInput(CodingErrorAction.REPORT)
                    .onUnmappableCharacter(CodingErrorAction.REPORT)
                    .decode(ByteBuffer.wrap(bytes));
            jdk = true;
        } catch (CharacterCodingException refused) {
            jdk = false;
        }
        boolean ours;
        try {
            Text.decode(bytes, 0, bytes.length, "Text");
            ours = true;
        } catch (Malformed refused) {
            ours = false;
        }
        assertEquals(jdk, ours, () -> Kit.hex(bytes));
    }
}
