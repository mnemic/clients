// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.testing;

import io.mnemic.client.internal.protocol.Bytes;
import io.mnemic.client.internal.protocol.Frames;
import io.mnemic.client.internal.protocol.ServerReport;
import io.mnemic.client.internal.protocol.WireWriter;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.math.BigDecimal;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.Set;
import java.util.UUID;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.locks.ReentrantLock;
import java.util.regex.Matcher;
import java.util.regex.Pattern;
import org.jspecify.annotations.Nullable;

/** One of the servers of a scenario of {@code groups.json}: what it tells of its group, and what it answers. */
public final class ScriptedServer implements AutoCloseable {
    private static final int ASKS_DRAINED = 0x01;
    private static final int ASKS_GROUP = 0x10;

    /** The servers of one scenario together. */
    public static final class Scenario implements AutoCloseable {
        public final Map<String, ScriptedServer> servers = new LinkedHashMap<>();
        private final Map<String, Object> file;
        private static final String OPEN = ", in the transaction";

        /** Where an answer's frame says whether the session holds a transaction. */
        private static final int TRANSACTION_STATE = 9;

        private final Set<Object> across;
        private final Map<String, Integer> arrivals = new ConcurrentHashMap<>();

        /** The addresses that lead to a server, by their letters. */
        private final Map<String, Relay> relays = new LinkedHashMap<>();

        /** When the last {@code BEGIN} was read. */
        private volatile long began = System.nanoTime();

        /** When the last {@code COMMIT} or question was read. The next question is asked after that. */
        private volatile long before = began;

        /** The time a pool has to settle a lost {@code COMMIT}, the kit's unless the pool was given another. */
        public volatile long settleMs;

        /** The servers of a scenario of the file, listening. */
        public Scenario(Map<String, Object> file, Map<String, Object> scenario) throws IOException {
            this.file = file;
            this.settleMs = Kit.integer(Kit.object(file, "times"), "settleMs");
            this.across = scenario.containsKey("countsAnswersAcross")
                    ? Set.copyOf((List<?>) scenario.get("countsAnswersAcross"))
                    : Set.of();
            Map<String, Object> scripts = Kit.object(scenario, "servers");
            Map<String, String> leads = new LinkedHashMap<>();
            for (String letter : scripts.keySet()) {
                Map<String, Object> script = Kit.object(scripts, letter);
                if (script.containsKey("leadsTo")) {
                    leads.put(letter, Kit.string(script, "leadsTo"));
                } else {
                    servers.put(letter, new ScriptedServer(this, letter, script));
                }
            }
            for (Map.Entry<String, String> each : leads.entrySet()) {
                relays.put(each.getKey(), new Relay(server(each.getValue()).port()));
            }
        }

        private ScriptedServer server(String letter) {
            return Objects.requireNonNull(servers.get(letter), letter);
        }

        /** Lets addresses lead to other servers from now on; the connections they have stay as they are. */
        public void lead(Map<String, Object> to) {
            to.forEach((letter, server) -> Objects.requireNonNull(relays.get(letter), letter).target =
                    server((String) server).port());
        }

        /** The URL with the servers' addresses in the place of their letters. */
        public String url(String template) {
            String url = template;
            for (ScriptedServer server : servers.values()) {
                url = url.replace("{" + server.letter + "}", "127.0.0.1:" + server.port());
            }
            for (Map.Entry<String, Relay> relay : relays.entrySet()) {
                url = url.replace(
                        "{" + relay.getKey() + "}",
                        "127.0.0.1:" + relay.getValue().port());
            }
            return url;
        }

        /** New reports of the servers named, each pushed at once. */
        public void change(Map<String, Object> reports) {
            for (String letter : reports.keySet()) {
                servers.get(letter).push(Kit.object(reports, letter));
            }
        }

        /** A frame of the file, or an Error of it that leaves the transaction open. */
        private byte[] frame(String name) {
            Map<String, Object> frames = Kit.object(file, "frames");
            if (frames.containsKey(name) || !name.endsWith(OPEN)) {
                return Kit.hex(Kit.string(frames, name));
            }
            byte[] error = Kit.hex(Kit.string(frames, name.replace(OPEN, ", nothing in doubt")));
            error[TRANSACTION_STATE] = 1;
            return error;
        }

        @Override
        public void close() {
            servers.values().forEach(ScriptedServer::close);
            relays.values().forEach(Relay::close);
        }
    }

    /** The refusal of a Connect that gets no answer. */
    private static final String NEVER = "(never)";

    private final Scenario scenario;
    private final String letter;
    private final Map<String, Object> script;
    private final ServerSocket listener;
    private final boolean dead;
    private final int bytesPerSecond;
    private final ReentrantLock lock = new ReentrantLock();
    private final List<Session> sessions = new CopyOnWriteArrayList<>();
    private final long instance = System.nanoTime();
    private @Nullable Map<String, Object> tells;
    private long number;
    private int databaseConnects;

    /** Whether it answers nothing any more on any connection, as a process that was stopped. */
    private volatile boolean silent;

    /** The statements received, and the bounds each was sent with, as the kit writes them. */
    public final List<String> received = new CopyOnWriteArrayList<>();

    private final List<Object> declared = new CopyOnWriteArrayList<>();

    @SuppressWarnings("unchecked")
    private ScriptedServer(Scenario scenario, String letter, Map<String, Object> script) throws IOException {
        this.scenario = scenario;
        this.letter = letter;
        this.script = script;
        this.tells = (Map<String, Object>) script.get("tells");
        this.silent = Boolean.TRUE.equals(script.get("silent"));
        this.dead = Boolean.TRUE.equals(script.get("dead"));
        this.bytesPerSecond =
                script.containsKey("readsBytesPerSecond") ? Kit.integer(script, "readsBytesPerSecond") : 0;
        this.listener = new ServerSocket();
        if (bytesPerSecond > 0) {
            listener.setReceiveBufferSize(64 * 1024);
        }
        listener.bind(new InetSocketAddress(InetAddress.getLoopbackAddress(), 0), 50);
        if (dead) {
            listener.close();
        } else {
            Thread.ofVirtual().start(this::accept);
        }
    }

    /** The port it listens on, or did. */
    public int port() {
        return listener.getLocalPort();
    }

    /** The connections that signed in to a database, and without any to be watched. */
    public int signedIn(boolean database) {
        return (int) sessions.stream()
                .filter(session -> session.database == (database ? 1 : 0))
                .count();
    }

    /** The connections whose other side is still open. */
    public long open() {
        return sessions.stream().filter(session -> !session.ended).count();
    }

    /** Ends each watch, or else each other connection, with the notice, as a server that goes away for a moment. */
    public void end(boolean watches, byte[] notice) {
        for (Session session : sessions) {
            if (session.database == (watches ? 0 : 1)) {
                session.write(notice);
                session.endStream();
            }
        }
    }

    /** Waits until a client watched the server, so that it hears of a change as it happens and not as it signs in. */
    private void awaitWatch() {
        long until = System.nanoTime() + Duration.ofSeconds(2).toNanos();
        try {
            while (sessions.stream().noneMatch(session -> session.told && session.database == 0)
                    && System.nanoTime() < until) {
                Thread.sleep(1);
            }
        } catch (InterruptedException over) {
            Thread.currentThread().interrupt();
        }
    }

    private void accept() {
        while (true) {
            Socket socket;
            try {
                socket = listener.accept();
                // A report waits behind no acknowledgement of what was written before it.
                socket.setTcpNoDelay(true);
            } catch (IOException closed) {
                return;
            }
            Session session = new Session(socket);
            sessions.add(session);
            Thread.ofVirtual().start(session::serve);
        }
    }

    @Override
    public void close() {
        try {
            listener.close();
        } catch (IOException ignored) {
            // Closed already.
        }
        sessions.forEach(Session::end);
    }

    /** Takes a report as the server's own and writes it on every connection that asked. */
    public void push(Map<String, Object> report) {
        lock.lock();
        try {
            tells = report;
            byte[] frame = Frames.frame(Frames.SERVER_GROUP, report());
            for (Session session : sessions) {
                if (session.told) {
                    session.write(frame);
                }
            }
        } finally {
            lock.unlock();
        }
    }

    /** The next report the server writes, or none when it tells of no group. Called under the lock. */
    private byte[] report() {
        Map<String, Object> told = tells;
        if (told == null) {
            return new byte[0];
        }
        List<?> listed =
                told.containsKey("servers") ? (List<?>) told.get("servers") : List.copyOf(scenario.servers.keySet());
        int flags = 0;
        for (Object flag : (List<?>) told.get("flags")) {
            flags |= switch ((String) flag) {
                case "writes" -> ServerReport.TAKES_WRITES;
                case "reads" -> ServerReport.CURRENT_READS;
                case "staleReads" -> ServerReport.STALE_READS;
                default -> ServerReport.TRANSACTION_OUTCOMES;
            };
        }
        int self = listed.indexOf(letter);
        Object named = (flags & ServerReport.TAKES_WRITES) != 0 ? letter : told.get("writable");
        int writable = named == null ? -1 : listed.indexOf(named);
        WireWriter writer = new WireWriter()
                .guid(new UUID(
                        0x4000L, 0x8000_0000_0000_0000L | (told.containsKey("group") ? Kit.integer(told, "group") : 1)))
                .i64(instance)
                .i64(++number)
                .i64(((BigDecimal) told.get("epoch")).longValueExact())
                .bytes(new byte[15])
                .u8(told.containsKey("revision") ? Kit.integer(told, "revision") : 1)
                .u8(flags)
                .i32(0)
                .u8(0)
                .u8(self)
                .u8(writable < 0 ? ServerReport.NONE : writable)
                .u8(listed.size());
        for (Object each : listed) {
            byte[] id = ((String) each).getBytes(StandardCharsets.UTF_8);
            byte[] host = "127.0.0.1".getBytes(StandardCharsets.UTF_8);
            int port = scenario.servers.get((String) each).port();
            writer.u8(id.length).bytes(id).u8(host.length).bytes(host).i16(port).u8(0);
        }
        return writer.toByteArray();
    }

    /** What the server answers a statement with, this time. */
    private List<?> scripted(String word) {
        Map<String, Object> own = script.containsKey("answers") ? Kit.object(script, "answers") : Map.of();
        Map<String, Object> usual = Kit.object(scenario.file, "answers");
        List<?> answer = (List<?>) (own.containsKey(word) ? own.get(word) : usual.get(word));
        if (answer == null) {
            return List.of();
        }
        if (answer.isEmpty() || !(answer.getFirst() instanceof List<?>)) {
            return answer;
        }
        String counted = (scenario.across.contains(letter) ? "" : letter) + "/" + word;
        int arrived = scenario.arrivals.merge(counted, 1, Integer::sum);
        return (List<?>) answer.get(Math.min(arrived, answer.size()) - 1);
    }

    private static final Pattern QUESTION = Pattern.compile(
            "SHOW TRANSACTION OUTCOME '([0-9a-f-]{36})' OPTION\\(AGE '(\\d+)(ms|s)', WAIT '(\\d+)(ms|s)'\\)");

    /** Whether a question names the transaction of the server's {@code BEGIN}, its age and a wait as the page says. */
    private boolean asksWell(String text) {
        Matcher asked = QUESTION.matcher(text);
        if (!asked.matches()) {
            // The Java client gives a WAIT with each question, so needsNoWait changes nothing here.
            return false;
        }
        long age = Long.parseLong(asked.group(2)) * (asked.group(3).equals("s") ? 1_000 : 1);
        long wait = Long.parseLong(asked.group(4)) * (asked.group(5).equals("s") ? 1_000 : 1);
        long least = script.containsKey("leastAgeMs") ? Kit.integer(script, "leastAgeMs") : 1;
        long since = Duration.ofNanos(scenario.before - scenario.began).toMillis();
        byte[] began = scenario.frame("began");
        String id = Kit.hex(Arrays.copyOfRange(began, began.length - 17, began.length - 1));
        return asked.group(1).replace("-", "").equals(id)
                && age >= least
                && age >= since - 1
                && wait <= Math.min(5_000, scenario.settleMs);
    }

    /** One connection the server accepted. */
    private final class Session {
        private final Socket socket;
        private final ReentrantLock writing = new ReentrantLock();
        private final ExecutorService answering =
                Executors.newSingleThreadExecutor(Thread.ofVirtual().factory());
        private int features;
        private volatile int database = -1;
        private volatile boolean told;
        private volatile boolean deaf;
        private volatile boolean ended;
        private boolean inside;

        /** Whether a statement read before ends the connection, so that none behind it is run. Only the reader uses it. */
        private boolean ending;

        Session(Socket socket) {
            this.socket = socket;
        }

        void serve() {
            try (socket) {
                InputStream in = bytesPerSecond > 0
                        ? new Relay.Slow(socket.getInputStream(), () -> bytesPerSecond)
                        : socket.getInputStream();
                while (true) {
                    byte[] header = in.readNBytes(4);
                    if (header.length < 4) {
                        return;
                    }
                    byte[] frame = in.readNBytes(Bytes.i32(header, 0));
                    if (silent) {
                        continue;
                    }
                    int opcode = frame[0] & 0xFF;
                    byte[] body = Arrays.copyOfRange(frame, 1, frame.length);
                    switch (opcode) {
                        case Frames.CONNECT, Frames.CONNECT_WITH_SESSION_PARAMETERS -> connect(body);
                        case Frames.PING -> {
                            if (!deaf) {
                                write(Frames.frame(Frames.PONG, body));
                            }
                        }
                        case Frames.RESET_SESSION -> write(addressed(scenario.frame("reset"), body));
                        case Frames.EXECUTE_MQL -> execute(body);
                        default -> {
                            // A CancelRequest changes nothing.
                        }
                    }
                }
            } catch (IOException gone) {
                // The client closed its side, or the scenario ended.
            } finally {
                ended = true;
                answering.shutdownNow();
            }
        }

        void end() {
            try {
                socket.close();
            } catch (IOException ignored) {
                // Closed already.
            }
        }

        /** Ends the stream the client reads behind what was written, and its connection once the client closed its side. */
        private void endStream() {
            try {
                socket.shutdownOutput();
            } catch (IOException ignored) {
                // The client left.
            }
        }

        void write(byte[] frames) {
            if (silent) {
                return;
            }
            writing.lock();
            try {
                socket.getOutputStream().write(frames);
            } catch (IOException gone) {
                // The client left.
            } finally {
                writing.unlock();
            }
        }

        private void connect(byte[] body) {
            int at = 6;
            int database = Bytes.i16(body, at) & 0xFFFF;
            this.database = database > 0 ? 1 : 0;
            for (int text = 0; text < 3; text++) {
                at += 2 + (Bytes.i16(body, at) & 0xFFFF);
            }
            features = at < body.length ? Bytes.i32(body, at) : 0;
            String refusal = refusal(database > 0);
            if (NEVER.equals(refusal)) {
                return;
            }
            if (refusal != null) {
                write(addressed(scenario.frame(refusal), body));
                return;
            }
            lock.lock();
            try {
                byte[] ok = FakeServer.connectOk(Bytes.i32(body, 0));
                if ((features & ASKS_GROUP) != 0) {
                    byte[] report = report();
                    byte[] whole = Arrays.copyOfRange(ok, 5, ok.length + report.length);
                    System.arraycopy(report, 0, whole, ok.length - 5, report.length);
                    ok = Frames.frame(Frames.OK, whole);
                    told = true;
                }
                Object ends = script.get("ends");
                boolean endsNow = ends != null && (database > 0 || ends.equals("each"));
                if (endsNow) {
                    // In one write, so the client reads the end before it can send anything.
                    byte[] notice = FakeServer.sessionTerminated();
                    byte[] both = Arrays.copyOf(ok, ok.length + notice.length);
                    System.arraycopy(notice, 0, both, ok.length, notice.length);
                    ok = both;
                }
                write(ok);
                if (endsNow) {
                    endStream();
                }
            } finally {
                lock.unlock();
            }
        }

        private @Nullable String refusal(boolean session) {
            Map<String, Object> refuses = script.containsKey("refuses") ? Kit.object(script, "refuses") : Map.of();
            Object refusal = refuses.get(session ? "session" : "watch");
            if (!(refusal instanceof List<?> each)) {
                return (String) refusal;
            }
            lock.lock();
            try {
                return (String) each.get(Math.min(databaseConnects++, each.size() - 1));
            } finally {
                lock.unlock();
            }
        }

        private void execute(byte[] body) {
            if (ending) {
                return;
            }
            int flags = body[4] & 0xFF;
            int at = 5 + ((flags & 0x04) != 0 ? 8 : 0) + ((flags & 0x10) != 0 ? 16 : 0);
            Map<String, Object> bounds = null;
            if ((flags & 0x20) != 0) {
                bounds = new HashMap<>();
                bounds.put("maxStalenessMs", BigDecimal.valueOf(Bytes.i32(body, at) & 0xFFFF_FFFFL));
                long position = Bytes.i64(body, at + 4);
                bounds.put("minPosition", position < 0 ? null : BigDecimal.valueOf(position));
                at += 12;
            }
            String text = new String(body, at + 4, Bytes.i32(body, at), StandardCharsets.UTF_8);
            String word = text.indexOf(' ') < 0 ? text : text.substring(0, text.indexOf(' '));
            if (!word.equals("ROLLBACK")) {
                lock.lock();
                try {
                    declared.add(bounds == null ? "none" : bounds);
                    received.add(word);
                } finally {
                    lock.unlock();
                }
            }
            if (word.equals("BEGIN")) {
                scenario.began = System.nanoTime();
            }
            List<?> answer = word.equals("SHOW") && !asksWell(text)
                    ? List.of("User/INVALID_STATEMENT, nothing in doubt")
                    : scripted(word);
            ending = answer.contains("(close)");
            if (word.equals("COMMIT") || word.equals("SHOW")) {
                scenario.before = System.nanoTime();
            }
            answering.execute(() -> answer(body, word, answer));
        }

        private void answer(byte[] request, String word, List<?> answer) {
            if (word.equals("BEGIN")) {
                inside = true;
            } else if (word.equals("COMMIT") || word.equals("ROLLBACK")) {
                inside = false;
            }
            for (Object entry : answer) {
                if (entry instanceof Map<?, ?> act) {
                    act(request, act);
                    continue;
                }
                switch ((String) entry) {
                    case "(close)" -> endStream();
                    case "(deaf)" -> deaf = true;
                    case "(silent)" -> silent = true;
                    case "done" ->
                        write(addressed(
                                scenario.frame(inside ? "done, in the transaction" : "done, no transaction"), request));
                    default -> {
                        String name = (String) entry;
                        if (!name.contains("STATEMENT_DRAINED") || (features & ASKS_DRAINED) != 0) {
                            write(addressed(scenario.frame(name), request));
                        }
                    }
                }
            }
        }

        @SuppressWarnings("unchecked")
        private void act(byte[] request, Map<?, ?> act) {
            if (act.get("push") instanceof Map<?, ?> report) {
                push((Map<String, Object>) report);
            } else if (act.get("change") instanceof Map<?, ?> reports) {
                reports.keySet()
                        .forEach(changing -> scenario.server((String) changing).awaitWatch());
                scenario.change((Map<String, Object>) reports);
            } else if (act.get("waitMs") instanceof BigDecimal wait) {
                try {
                    Thread.sleep(wait.longValueExact());
                } catch (InterruptedException over) {
                    Thread.currentThread().interrupt();
                }
            } else {
                byte[] frame = addressed(scenario.frame((String) act.get("frame")), request);
                int left = ((BigDecimal) act.get("times")).intValueExact();
                while (left > 0 && !ended) {
                    int now = Math.min(left, 1_000);
                    ByteArrayOutputStream many = new ByteArrayOutputStream();
                    for (int each = 0; each < now; each++) {
                        many.writeBytes(frame);
                    }
                    write(many.toByteArray());
                    left -= now;
                }
            }
        }
    }

    /** A frame that carries the identifier of the request whose body is given, when its opcode says so. */
    private static byte[] addressed(byte[] frame, byte[] request) {
        byte[] copy = frame.clone();
        if ((copy[4] & 0x80) != 0) {
            System.arraycopy(request, 0, copy, 5, 4);
        }
        return copy;
    }

    /** For each statement received the bounds of a declared read, or {@code null} for any other. */
    public List<Object> declaredReads() {
        List<Object> reads = new ArrayList<>();
        declared.forEach(each -> reads.add(each instanceof Map<?, ?> ? each : null));
        return reads;
    }
}
