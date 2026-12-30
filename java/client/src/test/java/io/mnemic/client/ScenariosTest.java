// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertTimeoutPreemptively;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.testing.Json;
import io.mnemic.client.testing.Kit;
import java.io.DataInputStream;
import java.io.IOException;
import java.io.OutputStream;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.net.SocketTimeoutException;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.time.Duration;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.Deque;
import java.util.HashMap;
import java.util.HexFormat;
import java.util.List;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.stream.Stream;
import org.jspecify.annotations.Nullable;
import org.junit.jupiter.api.DynamicTest;
import org.junit.jupiter.api.TestFactory;

/** The repository's {@code scenarios/}, whose {@code server.json} says how to read them, played to a pool. */
class ScenariosTest {
    private static final Path FOLDER = Kit.spec().resolveSibling("scenarios");
    private static final Map<String, Object> SCRIPT = read("server");
    private static final Duration TIMEOUT = Duration.ofMillis(300);

    private static Map<String, Object> read(String name) {
        try {
            return map(Json.parse(Files.readString(FOLDER.resolve(name + ".json"))));
        } catch (IOException missing) {
            throw new IllegalStateException(missing);
        }
    }

    /** Every file of the folder but the server's, by name. */
    private static Stream<String> files() {
        try (Stream<Path> listed = Files.list(FOLDER)) {
            List<String> names = listed.map(
                            path -> path.getFileName().toString().replace(".json", ""))
                    .filter(name -> !name.equals("server"))
                    .sorted()
                    .toList();
            assertTrue(names.size() > 1, "no scenarios in " + FOLDER);
            return names.stream();
        } catch (IOException missing) {
            throw new IllegalStateException(missing);
        }
    }

    @SuppressWarnings("unchecked")
    private static Map<String, Object> map(@Nullable Object value) {
        return value == null ? Map.of() : (Map<String, Object>) value;
    }

    @SuppressWarnings("unchecked")
    private static <T> List<T> list(@Nullable Object value) {
        return value == null ? List.of() : (List<T>) value;
    }

    @TestFactory
    Stream<DynamicTest> theClientAnswersAScenarioAsEveryClientDoes() {
        return files().flatMap(file ->
                        ScenariosTest.<Map<String, Object>>list(read(file).get("scenarios")).stream())
                // A transaction function's handle refuses a commit and a rollback of its own (TransactionTest).
                .filter(scenario ->
                        ScenariosTest.<Map<String, Object>>list(
                                        map(scenario.get("run")).get("transaction"))
                                .stream()
                                .noneMatch(step -> step.containsKey("call")))
                .map(scenario -> DynamicTest.dynamicTest(
                        (String) scenario.get("name"),
                        () -> assertTimeoutPreemptively(Duration.ofSeconds(20), () -> play(scenario))));
    }

    private static void play(Map<String, Object> scenario) throws Exception {
        try (Server server = new Server(scenario)) {
            String query = scenario.containsKey("url") ? "?" + scenario.get("url") : "";
            boolean reports = map(scenario.get("options")).containsKey("reportUnknownCommitOutcomes");
            ConnectionOptions options = ConnectionOptions.builder()
                    .cancellationGrace(Duration.ofSeconds(1))
                    .reportUnknownCommitOutcomes(reports)
                    .build();
            Map<String, Object> run = map(scenario.get("run"));
            AtomicInteger runs = new AtomicInteger();
            MnemicException failure = null;
            try (ConnectionPool pool = ConnectionPool.open(
                    "tcp://app:secret@127.0.0.1:" + server.port() + "/Shop" + query,
                    PoolOptions.builder().connection(options).build())) {
                if (run.containsKey("transaction")) {
                    RetryPolicy retry =
                            new RetryPolicy(3, Duration.ZERO, Duration.ZERO, RetryPolicy.DEFAULT.errorClasses());
                    pool.<@Nullable Object>runTransaction(
                            TransactionOptions.defaults().retry(retry), transaction -> {
                                runs.incrementAndGet();
                                for (Map<String, Object> step :
                                        ScenariosTest.<Map<String, Object>>list(run.get("transaction"))) {
                                    step(step, server, transaction::execute, transaction::query);
                                }
                                return null;
                            });
                } else if (run.containsKey("batch")) {
                    BatchOptions given =
                            run.containsKey("timeout") ? BatchOptions.none().timeout(TIMEOUT) : BatchOptions.none();
                    pool.batch(
                            ScenariosTest.<String>list(run.get("batch")).stream()
                                    .map(Statement::of)
                                    .toList(),
                            given);
                } else {
                    step(run, server, pool::execute, pool::query);
                }
            } catch (MnemicException thrown) {
                failure = thrown;
            }
            Map<String, Object> then = map(scenario.get("then"));
            Map<String, Object> played = new HashMap<>();
            boolean any = then.get("outcome").equals("any failure") && failure != null;
            played.put("outcome", any ? "any failure" : outcome(failure, (String) then.get("outcome")));
            if (then.containsKey("transaction")) {
                played.put("transaction", named(failure));
            }
            played.put("received", server.received());
            if (then.containsKey("runs")) {
                played.put("runs", (long) runs.get());
            }
            Map<String, Object> wanted = new HashMap<>(then);
            wanted.computeIfPresent("runs", (key, value) -> ((Number) value).longValue());
            assertEquals(wanted, played, () -> "the failure was described above");
        }
    }

    private interface Executes {
        Outcome execute(Statement statement, RequestOptions options);
    }

    private interface Queries {
        Rows query(Statement statement, RequestOptions options);
    }

    private static void step(Map<String, Object> step, Server server, Executes executes, Queries queries) {
        RequestOptions options = step.containsKey("timeout")
                ? RequestOptions.builder().timeout(TIMEOUT).build()
                : RequestOptions.none();
        if (step.containsKey("pause")) {
            server.awaitEnd();
        } else if (step.containsKey("query")) {
            try (Rows rows = queries.query(Statement.of((String) step.get("query")), options)) {
                for (Row row : rows) {
                    assertNotNull(row);
                    if (step.containsKey("leave")) {
                        break;
                    }
                }
            }
        } else {
            try {
                executes.execute(Statement.of((String) step.get("execute")), options);
            } catch (MnemicException failure) {
                if (!step.containsKey("catch")) {
                    throw failure;
                }
            }
        }
    }

    /** What a failure reports; a batch's is told from the failure it holds only where the script asks. */
    private static String outcome(@Nullable MnemicException failure, String wanted) {
        return wanted.startsWith("stopped at ") && failure instanceof BatchException batch
                ? "stopped at " + batch.index() + ", " + outcome(batch.failure())
                : outcome(failure);
    }

    /** The transaction an unknown outcome names, the one a batch's failure holds included. */
    private static @Nullable String named(@Nullable MnemicException failure) {
        return switch (failure) {
            case BatchException batch -> named(batch.failure());
            case TransactionOutcomeUnknownException unknown ->
                unknown.transactionId().toString();
            case null, default -> null;
        };
    }

    /** What a failure reports, in the script's words. */
    private static String outcome(@Nullable MnemicException failure) {
        if (failure instanceof BatchException batch && batch.failure() instanceof ServerException) {
            return outcome(batch.failure());
        }
        return switch (failure) {
            case null -> "success";
            case TransactionOutcomeUnknownException unknown -> "unknown";
            case CancelledException cancelled -> "cancellation";
            case ServerException server -> server.errorClass().mqlName() + "/" + server.code();
            case ConnectionException connection -> {
                String message = String.valueOf(connection.getMessage());
                boolean doubtful =
                        message.contains("outcome of the commit is unknown") && message.contains("apply it twice");
                yield (connection instanceof ProtocolException ? "fault" : "connection")
                        + (doubtful ? ", may have committed" : "");
            }
            default -> failure.toString();
        };
    }

    /** Plays one scenario's server on loopback. */
    private static final class Server implements AutoCloseable {
        private final List<Map<String, Object>> differences;
        private final boolean connects;
        private final ServerSocket listener;
        private final List<List<String>> received = new CopyOnWriteArrayList<>();
        private final Map<String, Integer> answered = new ConcurrentHashMap<>();
        private final CountDownLatch ended = new CountDownLatch(1);

        Server(Map<String, Object> scenario) throws IOException {
            differences = list(scenario.get("connections"));
            List<List<String>> wanted = list(map(scenario.get("then")).get("received"));
            connects = wanted.get(0).get(0).startsWith("Connect");
            listener = new ServerSocket(0, 50, InetAddress.getLoopbackAddress());
            Thread.ofVirtual().start(() -> {
                try {
                    while (true) {
                        Socket socket = listener.accept();
                        List<String> log = new CopyOnWriteArrayList<>();
                        int index = received.size();
                        received.add(log);
                        Thread.ofVirtual().start(() -> serve(socket, index, log));
                    }
                } catch (IOException closed) {
                    // The scenario ended.
                }
            });
        }

        int port() {
            return listener.getLocalPort();
        }

        List<List<String>> received() {
            return received;
        }

        void awaitEnd() {
            try {
                assertTrue(ended.await(10, TimeUnit.SECONDS), "the server ended no connection");
                Thread.sleep(100);
            } catch (InterruptedException interrupted) {
                throw new IllegalStateException(interrupted);
            }
        }

        private void serve(Socket socket, int index, List<String> log) {
            Map<String, Object> answers = new HashMap<>(map(SCRIPT.get("server")));
            if (index < differences.size()) {
                answers.putAll(differences.get(index));
            }
            Map<Integer, String> unanswered = new HashMap<>();
            Deque<Request> line = new ArrayDeque<>();
            try (socket) {
                DataInputStream in = new DataInputStream(socket.getInputStream());
                OutputStream out = socket.getOutputStream();
                while (true) {
                    Request request = line.isEmpty() ? next(in, out, answers, unanswered, log) : line.remove();
                    List<String> actions = actions(request.key(), list(answers.get(request.key())));
                    if (!actions.isEmpty() && actions.get(0).equals("(wait)")) {
                        socket.setSoTimeout(100);
                        try {
                            while (true) {
                                line.add(next(in, out, answers, unanswered, log));
                            }
                        } catch (SocketTimeoutException quiet) {
                            log.add("(answer)");
                        }
                        socket.setSoTimeout(0);
                        actions = actions.subList(1, actions.size());
                    }
                    if (actions.isEmpty() || actions.get(actions.size() - 1).equals("row")) {
                        unanswered.put(request.id(), request.key());
                    }
                    for (String action : actions) {
                        if (action.equals("(close)")) {
                            ended.countDown();
                            return;
                        }
                        byte[] answer = HexFormat.of()
                                .parseHex((String) map(SCRIPT.get("frames")).get(action));
                        if ((answer[4] & 0x80) != 0) {
                            ByteBuffer.wrap(answer)
                                    .order(ByteOrder.LITTLE_ENDIAN)
                                    .putInt(5, request.id());
                        }
                        out.write(answer);
                    }
                }
            } catch (IOException closed) {
                // The client ended the connection.
            }
        }

        private record Request(int id, String key) {}

        /** Reads and notes the next request, answering a Ping in front of it. */
        private Request next(
                DataInputStream in,
                OutputStream out,
                Map<String, Object> answers,
                Map<Integer, String> unanswered,
                List<String> log)
                throws IOException {
            while (true) {
                byte[] data = in.readNBytes(Integer.reverseBytes(in.readInt()));
                ByteBuffer frame = ByteBuffer.wrap(data).order(ByteOrder.LITTLE_ENDIAN);
                int opcode = frame.get(0) & 0xFF;
                if (opcode == 0x70) {
                    ByteBuffer pong = ByteBuffer.allocate(4 + data.length).order(ByteOrder.LITTLE_ENDIAN);
                    out.write(pong.putInt(data.length)
                            .put((byte) 0x71)
                            .put(data, 1, data.length - 1)
                            .array());
                    continue;
                }
                int id = frame.getInt(1);
                String key;
                if (opcode == 0x60 || opcode == 0x63) {
                    key = opcode == 0x60 ? "Connect" : "ConnectWithSessionParameters";
                    if (connects) {
                        log.add(key);
                    }
                } else if (opcode == 0x61) {
                    key = "ResetSession";
                } else if (opcode == 0x62) {
                    log.add("(cancel)");
                    key = "(cancel) " + unanswered.remove(id);
                } else {
                    int flags = frame.get(5);
                    int at = 6 + ((flags & 0x04) != 0 ? 8 : 0) + ((flags & 0x10) != 0 ? 16 : 0);
                    String text = new String(data, at + 4, frame.getInt(at), StandardCharsets.UTF_8);
                    key = answers.containsKey(text) ? text : text.split(" ", 2)[0];
                    log.add(key);
                }
                return new Request(id, key);
            }
        }

        @SuppressWarnings("unchecked")
        private List<String> actions(String key, List<Object> actions) {
            if (actions.isEmpty() || actions.get(0) instanceof String) {
                return new ArrayList<>((List<String>) (List<?>) actions);
            }
            int time = answered.merge(key, 1, Integer::sum);
            return (List<String>) actions.get(Math.min(time, actions.size()) - 1);
        }

        @Override
        public void close() throws IOException {
            listener.close();
        }
    }
}
