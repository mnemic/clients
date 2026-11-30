// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.integration;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;
import static org.junit.jupiter.api.Assertions.fail;

import io.mnemic.client.Connection;
import io.mnemic.client.Mnemic;
import io.mnemic.client.ServerException;
import io.mnemic.client.internal.protocol.Bytes;
import io.mnemic.client.internal.protocol.Frames;
import io.mnemic.client.internal.transport.ConnectionUrl;
import io.mnemic.client.testing.Kit;
import io.mnemic.client.testing.KitFrames;
import io.mnemic.client.testing.Servers;
import io.mnemic.client.testing.Varies;
import java.io.EOFException;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.math.BigDecimal;
import java.net.Socket;
import java.net.SocketException;
import java.net.SocketTimeoutException;
import java.util.Arrays;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.stream.Stream;
import org.junit.jupiter.api.AfterAll;
import org.junit.jupiter.api.BeforeAll;
import org.junit.jupiter.api.TestInstance;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.Arguments;
import org.junit.jupiter.params.provider.MethodSource;

/**
 * The pinned kit's {@code sessions.json} server scenarios without a {@code gate} against the live plaintext server,
 * over raw sockets: every {@code send} step's bytes written as they are, a raw step's included, with the kit's root
 * password replaced by the test server's in each Connect, and every frame received compared with the scenario's next
 * {@code receive} step on that connection, binding what {@code varies} lists. Each scenario runs on a fresh database of
 * this run's own name in place of the kit's {@code shop}, as the conformance page's "the database's name" lets a run:
 * a step that names the database, a Connect's {@code dbName} or a statement's {@code [shop]}, is built from its fields
 * with that name, and the messages that name it are among the values {@code varies} binds. The kit's user {@code kit}
 * is made once.
 */
@TestInstance(TestInstance.Lifecycle.PER_CLASS)
class SessionsOnlineTest {
    private static final Map<String, Object> SESSIONS = Kit.load("sessions.json");
    private static final String KIT_ROOT_PASSWORD = "kit-root-password";

    private final Map<String, Object> setup = Kit.object(SESSIONS, "setup");
    private final String kitDatabase = Kit.string(setup, "database");
    private final String database = Servers.unique("kit");

    @BeforeAll
    void createTheKitUser() {
        try (Connection admin = Servers.admin()) {
            for (Object statement : (List<?>) Kit.get(setup, "server")) {
                try {
                    admin.execute((String) statement);
                } catch (ServerException exists) {
                    // A run before this one made the user already.
                }
            }
        }
    }

    @AfterAll
    void dropTheKitUser() {
        Servers.dropDatabase(database);
        try (Connection admin = Servers.admin()) {
            admin.execute("DROP USER [kit]");
        } catch (ServerException missing) {
            // Nothing to drop.
        }
    }

    static Stream<Arguments> scenarios() {
        return Kit.objects(SESSIONS, "scenarios").stream()
                .filter(scenario -> "server".equals(scenario.get("kind")) && !scenario.containsKey("gate"))
                .map(scenario -> Arguments.of(Kit.string(scenario, "name"), scenario));
    }

    private void freshDatabase() {
        Servers.dropDatabase(database);
        Servers.createDatabase(database);
        try (Connection connection = Mnemic.connect(Servers.withDatabase(Servers.plain(), database))) {
            for (Object statement : (List<?>) Kit.get(setup, "statements")) {
                connection.execute((String) statement);
            }
        }
    }

    private static byte[] readFrame(InputStream in) throws IOException {
        byte[] header = in.readNBytes(4);
        if (header.length < 4) {
            throw new EOFException("The stream ended after " + header.length + " bytes of a frame's length.");
        }
        int length = Bytes.i32(header, 0);
        byte[] rest = in.readNBytes(length);
        if (rest.length < length) {
            throw new EOFException("The stream ended inside a frame.");
        }
        byte[] frame = Arrays.copyOf(header, 4 + length);
        System.arraycopy(rest, 0, frame, 4, length);
        return frame;
    }

    /**
     * The bytes a send step writes: its frame as the kit wrote it, or, for a step that names the kit's root password
     * or database, built from its fields with the test server's password and this run's database.
     */
    private byte[] bytesOf(Map<String, Object> send) {
        if (!send.containsKey("frame")) {
            return Kit.hex(Kit.string(send, "bytes"));
        }
        Map<String, Object> fields = Kit.object(send, "fields");
        int opcode = Kit.integer(send, "opcode");
        if (opcode == Frames.CONNECT
                && (KIT_ROOT_PASSWORD.equals(fields.get("password")) || kitDatabase.equals(fields.get("dbName")))) {
            String dbName = Kit.string(fields, "dbName");
            return Frames.frame(
                    Frames.CONNECT,
                    Frames.connect(
                            ((BigDecimal) fields.get("requestId")).longValueExact(),
                            dbName.equals(kitDatabase) ? database : dbName,
                            Kit.string(fields, "user"),
                            KIT_ROOT_PASSWORD.equals(fields.get("password"))
                                    ? Servers.password()
                                    : Kit.string(fields, "password")));
        }
        String named = "[" + kitDatabase + "]";
        if (opcode == Frames.EXECUTE_MQL && fields.get("mql") instanceof String mql && mql.contains(named)) {
            Map<String, Object> rewritten = new HashMap<>(fields);
            rewritten.put("mql", mql.replace(named, "[" + database + "]"));
            return Frames.frame(opcode, KitFrames.build(opcode, rewritten));
        }
        return Kit.hex(Kit.string(send, "frame"));
    }

    @ParameterizedTest(name = "{0}")
    @MethodSource("scenarios")
    void theServerAnswersAsTheKitSays(String name, Map<String, Object> scenario) throws IOException {
        freshDatabase();
        ConnectionUrl url = ConnectionUrl.parse(Servers.plain());
        Varies varies = Varies.live((List<?>) scenario.getOrDefault("varies", List.of()));
        List<?> pointers = (List<?>) scenario.getOrDefault("varies", List.of());
        Map<Integer, Socket> sockets = new HashMap<>();
        try {
            List<Map<String, Object>> steps = Kit.objects(scenario, "steps");
            for (int index = 0; index < steps.size(); index++) {
                Map<String, Object> step = steps.get(index);
                if (step.containsKey("expect")) {
                    continue;
                }
                int number = step.containsKey("connection") ? Kit.integer(step, "connection") : 1;
                Socket socket = sockets.computeIfAbsent(number, ignored -> open(url));
                String at = name + ", step " + index;
                if (step.containsKey("send")) {
                    OutputStream out = socket.getOutputStream();
                    out.write(bytesOf(Kit.object(step, "send")));
                    out.flush();
                } else if (step.containsKey("receive")) {
                    Map<String, Object> receive = Kit.object(step, "receive");
                    byte[] frame = readFrame(socket.getInputStream());
                    String pointer = "/steps/" + index + "/receive";
                    boolean varying = pointers.stream().anyMatch(each -> ((String) each).startsWith(pointer + "/"));
                    if (!varying || !receive.containsKey("fields")) {
                        assertEquals(Kit.string(receive, "frame"), Kit.hex(frame), at + ": the frame");
                        continue;
                    }
                    assertEquals(Kit.integer(receive, "opcode"), frame[4] & 0xFF, at + ": the opcode");
                    byte[] payload = Arrays.copyOfRange(frame, 5, frame.length);
                    List<String> differences = KitFrames.differences(
                            frame[4] & 0xFF, payload, Kit.object(receive, "fields"), pointer + "/fields", varies);
                    assertTrue(differences.isEmpty(), () -> at + ": " + String.join("\n", differences));
                } else if ("server".equals(step.get("close"))) {
                    socket.setSoTimeout(10_000);
                    try {
                        int next = socket.getInputStream().read();
                        assertEquals(-1, next, at + ": the server's stream goes on");
                    } catch (SocketException reset) {
                        // A reset after the server's last frame ends its stream too.
                    } catch (SocketTimeoutException waited) {
                        fail(at + ": the server did not end its stream");
                    }
                } else {
                    socket.close();
                }
            }
        } finally {
            for (Socket socket : sockets.values()) {
                socket.close();
            }
        }
    }

    private static Socket open(ConnectionUrl url) {
        try {
            Socket socket = new Socket(url.host(), url.port());
            socket.setTcpNoDelay(true);
            socket.setSoTimeout(15_000);
            return socket;
        } catch (IOException failure) {
            throw new IllegalStateException("Could not reach " + url.authority(), failure);
        }
    }
}
