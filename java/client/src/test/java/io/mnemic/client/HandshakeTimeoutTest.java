// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
import static org.junit.jupiter.api.Assertions.assertTrue;

import com.sun.management.HotSpotDiagnosticMXBean;
import io.mnemic.client.testing.FakeServer;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.lang.management.ManagementFactory;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.net.SocketTimeoutException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.KeyStore;
import java.security.cert.CertificateFactory;
import java.security.cert.X509Certificate;
import java.time.Duration;
import java.util.ArrayList;
import java.util.HexFormat;
import java.util.List;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicLong;
import java.util.concurrent.atomic.AtomicReference;
import java.util.function.Supplier;
import java.util.stream.Stream;
import javax.net.ssl.KeyManagerFactory;
import javax.net.ssl.SSLContext;
import javax.net.ssl.SSLServerSocket;
import org.junit.jupiter.api.AfterAll;
import org.junit.jupiter.api.BeforeAll;
import org.junit.jupiter.api.io.TempDir;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.Arguments;
import org.junit.jupiter.params.provider.MethodSource;
import org.junit.jupiter.params.provider.ValueSource;

/**
 * The handshake timeout bounds the whole TLS handshake, the server certificate's revocation check and every fetch it
 * makes included, not each read. Against a server that never answers, one that trickles a record a byte at a time so
 * that every read ends well inside the bound, and servers whose certificate names an OCSP responder or a CRL
 * distribution point that accepts and never answers, a connect fails at the bound, not later, with a
 * {@link ConnectionException} a {@link SocketTimeoutException} causes, which the conventions' telemetry reports as
 * {@code Timeout}; the client closes every socket it opened, to the server and to the responder or distribution point,
 * and the thread that ran the handshake ends. An interrupt of the connecting thread during the revocation check, a
 * platform thread's or a virtual thread's, cancels the connect as promptly, with a {@link CancelledException} and the
 * interrupt still set.
 */
class HandshakeTimeoutTest {
    private static final char[] PASSWORD = "changeit".toCharArray();

    /** The handshake timeout every connect here is given. */
    private static final Duration BOUND = Duration.ofSeconds(2);

    /** How much later than the bound a connect may fail, and the client close a socket, on a loaded host. */
    private static final Duration SLACK = Duration.ofSeconds(2);

    /** How often a trickling server sends a byte, well inside the bound. */
    private static final Duration TRICKLE_EVERY = Duration.ofMillis(200);

    /** How long a trickling server trickles before it gives up, far past the bound. */
    private static final Duration TRICKLE_FOR = Duration.ofSeconds(30);

    @TempDir
    static Path folder;

    private static X509Certificate authority;
    private static Stall ocspResponder;
    private static Stall distributionPoint;
    private static KeyStore ocspLeaf;
    private static KeyStore crlLeaf;
    private static final AtomicInteger DUMPS = new AtomicInteger();

    /**
     * A listener on loopback that accepts every connection and answers none: it reads what the client sends and, when it
     * trickles, sends a TLS handshake record's header announcing 16 KiB, as a ServerHello's record does, then the body a
     * byte at a time. It knows when the client closed each connection, which ends its read.
     */
    private static final class Stall implements AutoCloseable {
        private final ServerSocket listener;
        private final boolean trickles;
        private final List<Socket> accepted = new CopyOnWriteArrayList<>();
        private final List<CountDownLatch> closed = new CopyOnWriteArrayList<>();

        Stall(boolean trickles) throws IOException {
            this.listener = new ServerSocket(0, 50, InetAddress.getLoopbackAddress());
            this.trickles = trickles;
            Thread.ofVirtual().name("stall-accept").start(this::accept);
        }

        int port() {
            return listener.getLocalPort();
        }

        String http(String path) {
            return "http://127.0.0.1:" + port() + path;
        }

        int accepted() {
            return accepted.size();
        }

        private void accept() {
            while (!listener.isClosed()) {
                try {
                    Socket socket = listener.accept();
                    CountDownLatch ended = new CountDownLatch(1);
                    accepted.add(socket);
                    closed.add(ended);
                    Thread.ofVirtual().name("stall-serve").start(() -> serve(socket, ended));
                } catch (IOException listenerClosed) {
                    return;
                }
            }
        }

        private void serve(Socket socket, CountDownLatch ended) {
            try (socket) {
                InputStream in = socket.getInputStream();
                byte[] buffer = new byte[4096];
                if (in.read(buffer) < 0) {
                    return;
                }
                if (trickles) {
                    Thread.ofVirtual().name("stall-trickle").start(() -> trickle(socket));
                }
                while (in.read(buffer) >= 0) {
                    // Whatever more the client sends is read and dropped, until it closes its side.
                }
            } catch (IOException clientLeft) {
                // The client reset the connection, which closes it as well as its close does.
            } finally {
                ended.countDown();
            }
        }

        private static void trickle(Socket socket) {
            try {
                OutputStream out = socket.getOutputStream();
                out.write(new byte[] {0x16, 0x03, 0x03, 0x40, 0x00});
                out.flush();
                long until = System.nanoTime() + TRICKLE_FOR.toNanos();
                while (System.nanoTime() < until) {
                    Thread.sleep(TRICKLE_EVERY.toMillis());
                    out.write(0);
                    out.flush();
                }
            } catch (IOException | InterruptedException ended) {
                // The client closed the connection, or the test closed the stall.
            }
        }

        /** Whether the client closed every connection it opened to the stall within a time. */
        boolean everyConnectionClosedWithin(Duration time) throws InterruptedException {
            long deadline = System.nanoTime() + time.toNanos();
            for (CountDownLatch ended : closed) {
                if (!ended.await(Math.max(0, deadline - System.nanoTime()), TimeUnit.NANOSECONDS)) {
                    return false;
                }
            }
            return true;
        }

        @Override
        public void close() throws IOException {
            listener.close();
            for (Socket socket : accepted) {
                socket.close();
            }
        }
    }

    private static void keytool(String... arguments) throws IOException, InterruptedException {
        List<String> command = new ArrayList<>(List.of(
                Path.of(System.getProperty("java.home"), "bin", "keytool").toString()));
        command.addAll(List.of(arguments));
        Process process = new ProcessBuilder(command).redirectErrorStream(true).start();
        String output = new String(process.getInputStream().readAllBytes(), StandardCharsets.UTF_8);
        if (!process.waitFor(60, TimeUnit.SECONDS) || process.exitValue() != 0) {
            throw new IllegalStateException("keytool " + List.of(arguments) + " failed: " + output);
        }
    }

    private static String[] in(String store, String... arguments) {
        List<String> all = new ArrayList<>(List.of(arguments));
        all.addAll(List.of(
                "-keystore",
                folder.resolve(store + ".p12").toString(),
                "-storetype",
                "PKCS12",
                "-storepass",
                "changeit",
                "-keypass",
                "changeit"));
        return all.toArray(String[]::new);
    }

    /** A DER element of the tag given whose content is the parts given, one after another, shorter than 64 KiB. */
    private static byte[] tagged(int tag, byte[]... parts) {
        ByteArrayOutputStream content = new ByteArrayOutputStream();
        for (byte[] part : parts) {
            content.writeBytes(part);
        }
        int length = content.size();
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        out.write(tag);
        if (length < 0x80) {
            out.write(length);
        } else if (length < 0x100) {
            out.write(0x81);
            out.write(length);
        } else {
            out.write(0x82);
            out.write(length >> 8);
            out.write(length & 0xFF);
        }
        out.writeBytes(content.toByteArray());
        return out.toByteArray();
    }

    /** The DER of a CRL distribution points extension naming one URI, as keytool takes an extension's value. */
    private static String distributionPointExtension(String uri) {
        byte[] point = tagged(0x30, tagged(0xA0, tagged(0xA0, tagged(0x86, uri.getBytes(StandardCharsets.US_ASCII)))));
        return "2.5.29.31=" + HexFormat.ofDelimiter(":").formatHex(tagged(0x30, point));
    }

    /** A leaf the authority issues for localhost and 127.0.0.1 with the extension given, and the chain to it. */
    private static KeyStore leaf(String name, String extension) throws Exception {
        keytool(in(
                name,
                "-genkeypair",
                "-alias",
                name,
                "-keyalg",
                "EC",
                "-groupname",
                "secp256r1",
                "-dname",
                "CN=localhost",
                "-validity",
                "30"));
        Path request = folder.resolve(name + ".csr");
        Path issued = folder.resolve(name + ".cer");
        keytool(in(name, "-certreq", "-alias", name, "-file", request.toString()));
        keytool(in(
                "ca",
                "-gencert",
                "-alias",
                "ca",
                "-infile",
                request.toString(),
                "-outfile",
                issued.toString(),
                "-ext",
                "SAN=dns:localhost,ip:127.0.0.1",
                "-ext",
                extension,
                "-validity",
                "30"));
        keytool(in(
                name,
                "-importcert",
                "-noprompt",
                "-alias",
                "ca",
                "-file",
                folder.resolve("ca.cer").toString()));
        keytool(in(name, "-importcert", "-alias", name, "-file", issued.toString()));
        KeyStore keys = KeyStore.getInstance("PKCS12");
        try (InputStream file = Files.newInputStream(folder.resolve(name + ".p12"))) {
            keys.load(file, PASSWORD);
        }
        return keys;
    }

    @BeforeAll
    static void issueTheCertificates() throws Exception {
        ocspResponder = new Stall(false);
        distributionPoint = new Stall(false);
        keytool(in(
                "ca",
                "-genkeypair",
                "-alias",
                "ca",
                "-keyalg",
                "EC",
                "-groupname",
                "secp256r1",
                "-dname",
                "CN=Stalling Authority",
                "-ext",
                "bc:c",
                "-validity",
                "30"));
        keytool(in(
                "ca",
                "-exportcert",
                "-alias",
                "ca",
                "-file",
                folder.resolve("ca.cer").toString()));
        try (InputStream file = Files.newInputStream(folder.resolve("ca.cer"))) {
            authority =
                    (X509Certificate) CertificateFactory.getInstance("X.509").generateCertificate(file);
        }
        // Each leaf names one stalled source and nothing else, and a URL no other test's certificate names, since the
        // client keeps the lists it fetched for the whole process.
        ocspLeaf = leaf("ocsp-stalled", "AIA=ocsp:uri:" + ocspResponder.http("/ocsp"));
        crlLeaf = leaf("crl-stalled", distributionPointExtension(distributionPoint.http("/stalled.crl")));
        // One handshake without the revocation check first, so that loading the JDK's TLS takes none of a bound.
        try (FakeServer warm = serverWith(ocspLeaf);
                Connection connection = Mnemic.connect(
                        url(warm.port()),
                        ConnectionOptions.builder()
                                .tls(TlsOptions.builder()
                                        .trustCertificates(List.of(authority))
                                        .checkRevocation(false)
                                        .build())
                                .build())) {
            assertTrue(connection.isOpen());
        }
    }

    @AfterAll
    static void stopTheStalls() throws IOException {
        ocspResponder.close();
        distributionPoint.close();
    }

    /** A TLS server on loopback presenting a leaf, which answers whatever the client sends after the handshake. */
    private static FakeServer serverWith(KeyStore keys) throws Exception {
        KeyManagerFactory keyManagers = KeyManagerFactory.getInstance(KeyManagerFactory.getDefaultAlgorithm());
        keyManagers.init(keys, PASSWORD);
        SSLContext context = SSLContext.getInstance("TLS");
        context.init(keyManagers.getKeyManagers(), null, null);
        SSLServerSocket listener = (SSLServerSocket)
                context.getServerSocketFactory().createServerSocket(0, 50, InetAddress.getLoopbackAddress());
        return new FakeServer(listener, (session, opcode, body) -> {});
    }

    private static ConnectionOptions options() {
        return ConnectionOptions.builder()
                .tls(TlsOptions.builder().trustCertificates(List.of(authority)).build())
                .handshakeTimeout(BOUND)
                .build();
    }

    private static String url(int port) {
        return "tcps://app:pw@localhost:" + port + "/shop";
    }

    /** What a connect stalls on: the server itself, or a source of its certificate's revocation. */
    private interface Staller {
        /** The server's port, opened for the test. */
        int open() throws Exception;

        /** Whether the client closed every connection it opened for the connect within a time. */
        boolean closedWithin(Duration time) throws InterruptedException;

        /** Whether the connect reached the stall, so that the time it took is the stall's. */
        boolean reached();

        void close() throws IOException;
    }

    /** A staller that is the server itself, silent or trickling. */
    private static Staller server(boolean trickles) {
        return new Staller() {
            private Stall stall;

            @Override
            public int open() throws IOException {
                stall = new Stall(trickles);
                return stall.port();
            }

            @Override
            public boolean closedWithin(Duration time) throws InterruptedException {
                return stall.everyConnectionClosedWithin(time);
            }

            @Override
            public boolean reached() {
                return stall.accepted() > 0;
            }

            @Override
            public void close() throws IOException {
                stall.close();
            }
        };
    }

    /** A staller that is a source of the revocation of a TLS server's certificate, which never answers. */
    private static Staller revocation(Supplier<KeyStore> leaf, Supplier<Stall> source) {
        return new Staller() {
            private FakeServer server;
            private int before;

            @Override
            public int open() throws Exception {
                before = source.get().accepted();
                server = serverWith(leaf.get());
                return server.port();
            }

            @Override
            public boolean closedWithin(Duration time) throws InterruptedException {
                if (!source.get().everyConnectionClosedWithin(time)) {
                    return false;
                }
                for (FakeServer.Session session : server.sessions()) {
                    session.awaitClientClosed();
                }
                return true;
            }

            @Override
            public boolean reached() {
                return source.get().accepted() > before;
            }

            @Override
            public void close() throws IOException {
                server.close();
            }
        };
    }

    static Stream<Arguments> stalls() {
        return Stream.of(
                Arguments.of("a server that never answers", server(false)),
                Arguments.of("a server that trickles a record a byte at a time", server(true)),
                Arguments.of("an OCSP responder that never answers", revocation(() -> ocspLeaf, () -> ocspResponder)),
                Arguments.of(
                        "a CRL distribution point that never answers",
                        revocation(() -> crlLeaf, () -> distributionPoint)));
    }

    private static List<Throwable> causes(Throwable failure) {
        List<Throwable> chain = new ArrayList<>();
        for (Throwable cause = failure; cause != null && !chain.contains(cause); cause = cause.getCause()) {
            chain.add(cause);
        }
        return chain;
    }

    /**
     * Whether the thread that runs a handshake with a server's port is alive, as a thread dump lists it: the JVM lists
     * every virtual thread started with the {@link Thread} API.
     */
    private static boolean handshakeThreadAlive(int port) throws IOException {
        Path dump = folder.resolve("threads-" + DUMPS.incrementAndGet() + ".json");
        ManagementFactory.getPlatformMXBean(HotSpotDiagnosticMXBean.class)
                .dumpThreads(dump.toString(), HotSpotDiagnosticMXBean.ThreadDumpFormat.JSON);
        try {
            return Files.readString(dump).contains("\"mnemic-handshake-localhost:" + port + "\"");
        } finally {
            Files.delete(dump);
        }
    }

    /** Waits up to a time for a condition, checked every 20 milliseconds. */
    private static boolean eventually(Duration time, Condition condition) throws Exception {
        long deadline = System.nanoTime() + time.toNanos();
        while (!condition.holds()) {
            if (System.nanoTime() >= deadline) {
                return false;
            }
            Thread.sleep(20);
        }
        return true;
    }

    @FunctionalInterface
    private interface Condition {
        boolean holds() throws Exception;
    }

    @ParameterizedTest(name = "{0}")
    @MethodSource("stalls")
    void aStalledHandshakeFailsAtTheBoundAndLeavesNothingOpen(String what, Staller staller) throws Exception {
        int port = staller.open();
        try {
            AtomicReference<Throwable> ended = new AtomicReference<>();
            AtomicLong took = new AtomicLong();
            Thread connecting = Thread.ofVirtual().start(() -> {
                long started = System.nanoTime();
                try {
                    Mnemic.connect(url(port), options()).close();
                    ended.set(new AssertionError("connected"));
                } catch (RuntimeException failure) {
                    ended.set(failure);
                }
                took.set(System.nanoTime() - started);
            });
            assertTrue(
                    eventually(BOUND, () -> staller.reached() && handshakeThreadAlive(port)),
                    what + ": the handshake reached what stalls it, on a thread of its own");
            assertTrue(connecting.join(TRICKLE_FOR.plus(Duration.ofSeconds(30))), what);
            Duration failedAfter = Duration.ofNanos(took.get());
            assertTrue(
                    failedAfter.compareTo(BOUND) >= 0 && failedAfter.compareTo(BOUND.plus(SLACK)) <= 0,
                    what + ": the connect failed after " + failedAfter + ", not at the bound of " + BOUND);
            ConnectionException timedOut = assertInstanceOf(ConnectionException.class, ended.get(), what);
            assertEquals(RequestOutcome.NOT_SENT, timedOut.outcome(), what);
            assertTrue(
                    causes(timedOut).stream().anyMatch(SocketTimeoutException.class::isInstance),
                    what + ": a timeout causes the failure, the conventions' Timeout: " + causes(timedOut));
            assertTrue(timedOut.getMessage().contains(BOUND.toString()), what + ": " + timedOut.getMessage());
            assertTrue(staller.closedWithin(SLACK), what + ": the client closed every socket it opened");
            assertTrue(
                    eventually(SLACK, () -> !handshakeThreadAlive(port)),
                    what + ": the thread that ran the handshake ended");
        } finally {
            staller.close();
        }
    }

    @ParameterizedTest(name = "on a virtual thread: {0}")
    @ValueSource(booleans = {false, true})
    void anInterruptDuringTheRevocationCheckCancelsTheConnectAtOnce(boolean virtual) throws Exception {
        int before = ocspResponder.accepted();
        try (FakeServer server = serverWith(ocspLeaf)) {
            AtomicReference<Throwable> ended = new AtomicReference<>();
            AtomicBoolean stillInterrupted = new AtomicBoolean();
            Runnable connecting = () -> {
                try (Connection connection = Mnemic.connect(
                        url(server.port()),
                        options().toBuilder()
                                .handshakeTimeout(Duration.ofSeconds(60))
                                .build())) {
                    ended.set(new AssertionError("connected to " + connection));
                } catch (RuntimeException failure) {
                    ended.set(failure);
                }
                stillInterrupted.set(Thread.currentThread().isInterrupted());
            };
            Thread thread = virtual
                    ? Thread.ofVirtual().start(connecting)
                    : Thread.ofPlatform().start(connecting);
            long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(20);
            while (ocspResponder.accepted() == before && System.nanoTime() < deadline) {
                Thread.sleep(5);
            }
            assertTrue(ocspResponder.accepted() > before, "the handshake reached the responder");
            assertTrue(handshakeThreadAlive(server.port()), "the handshake runs on a thread of its own");
            long interrupted = System.nanoTime();
            thread.interrupt();
            assertTrue(thread.join(Duration.ofSeconds(30)));
            Duration took = Duration.ofNanos(System.nanoTime() - interrupted);
            CancelledException cancelled = assertInstanceOf(CancelledException.class, ended.get());
            assertTrue(cancelled.getMessage().contains("interrupted"), cancelled.getMessage());
            assertTrue(took.compareTo(SLACK) <= 0, "the connect ended " + took + " after the interrupt");
            assertTrue(stillInterrupted.get(), "the interrupt is still set");
            assertTrue(ocspResponder.everyConnectionClosedWithin(SLACK), "the client closed the responder's socket");
            for (FakeServer.Session session : server.sessions()) {
                session.awaitClientClosed();
            }
            assertTrue(
                    eventually(SLACK, () -> !handshakeThreadAlive(server.port())),
                    "the thread that ran the handshake ended");
        }
    }
}
