// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.internal.transport.ConnectionUrl;
import io.mnemic.client.internal.transport.Fingerprint;
import io.mnemic.client.internal.transport.Tls;
import io.mnemic.client.testing.FakeServer;
import java.io.IOException;
import java.io.InputStream;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.SocketTimeoutException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.GeneralSecurityException;
import java.security.KeyStore;
import java.security.MessageDigest;
import java.security.cert.X509Certificate;
import java.util.ArrayList;
import java.util.HexFormat;
import java.util.List;
import java.util.Locale;
import java.util.concurrent.TimeUnit;
import javax.net.ssl.KeyManagerFactory;
import javax.net.ssl.SSLContext;
import javax.net.ssl.SSLServerSocket;
import javax.net.ssl.TrustManagerFactory;
import org.junit.jupiter.api.BeforeAll;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

/**
 * TLS against a scripted TLS server on loopback, with certificates the JDK's {@code keytool} makes for the test: a
 * fingerprint right, wrong, of the whole certificate rather than its key and on an expired certificate, in the options,
 * the URL or both, the conventions' combination rule before any socket opens, the platform's trust store, an authority
 * with the host-name check, and a client certificate for mutual TLS.
 */
class TlsTest {
    private static final char[] PASSWORD = "changeit".toCharArray();

    @TempDir
    static Path folder;

    private static KeyStore server;
    private static KeyStore expired;
    private static KeyStore otherName;
    private static KeyStore client;

    private static void keytool(String... arguments) throws IOException, InterruptedException {
        String executable =
                Path.of(System.getProperty("java.home"), "bin", "keytool").toString();
        List<String> command = new ArrayList<>(List.of(executable));
        command.addAll(List.of(arguments));
        Process process = new ProcessBuilder(command).redirectErrorStream(true).start();
        String output = new String(process.getInputStream().readAllBytes(), java.nio.charset.StandardCharsets.UTF_8);
        if (!process.waitFor(60, TimeUnit.SECONDS) || process.exitValue() != 0) {
            throw new IllegalStateException("keytool failed: " + output);
        }
    }

    private static KeyStore make(String name, String subject, String san, String... validity) throws Exception {
        Path file = folder.resolve(name + ".p12");
        List<String> arguments = new ArrayList<>(List.of(
                "-genkeypair",
                "-alias",
                name,
                "-keyalg",
                "EC",
                "-groupname",
                "secp256r1",
                "-dname",
                subject,
                "-keystore",
                file.toString(),
                "-storetype",
                "PKCS12",
                "-storepass",
                "changeit",
                "-keypass",
                "changeit"));
        if (san != null) {
            arguments.addAll(List.of("-ext", "SAN=" + san));
        }
        arguments.addAll(List.of(validity.length == 0 ? new String[] {"-validity", "30"} : validity));
        keytool(arguments.toArray(String[]::new));
        KeyStore store = KeyStore.getInstance("PKCS12");
        try (InputStream in = Files.newInputStream(file)) {
            store.load(in, PASSWORD);
        }
        return store;
    }

    @BeforeAll
    static void makeCertificates() throws Exception {
        server = make("server", "CN=localhost", "dns:localhost,ip:127.0.0.1");
        expired = make(
                "expired",
                "CN=localhost",
                "dns:localhost,ip:127.0.0.1",
                "-startdate",
                "2020/01/01 00:00:00",
                "-validity",
                "2");
        otherName = make("othername", "CN=other.example", "dns:other.example");
        client = make("client", "CN=client", null);
    }

    private static X509Certificate certificate(KeyStore store) throws GeneralSecurityException {
        return (X509Certificate) store.getCertificate(store.aliases().nextElement());
    }

    /**
     * A certificate's fingerprint, the SHA-256 of its {@code subjectPublicKeyInfo}, computed apart from the client: the
     * test's keys are EC keys on a named curve, which the JDK encodes exactly as {@code keytool} wrote them into the
     * certificate (the kit's {@code fingerprints.json} holds the encodings where that is not so).
     */
    private static String fingerprint(KeyStore store) throws GeneralSecurityException {
        return sha256(certificate(store).getPublicKey().getEncoded());
    }

    private static String sha256(byte[] bytes) throws GeneralSecurityException {
        return HexFormat.of()
                .withUpperCase()
                .formatHex(MessageDigest.getInstance("SHA-256").digest(bytes));
    }

    /** The fingerprint with a colon between every two pairs, in lower case. */
    private static String withColons(String digits) {
        StringBuilder spelled = new StringBuilder();
        for (int index = 0; index < digits.length(); index += 2) {
            spelled.append(index == 0 ? "" : ":").append(digits, index, index + 2);
        }
        return spelled.toString().toLowerCase(Locale.ROOT);
    }

    /** A scripted server that runs TLS with a key store and, when given one, asks for a client certificate. */
    private static FakeServer serverWith(KeyStore keys, KeyStore clientAuthority) throws Exception {
        KeyManagerFactory keyManagers = KeyManagerFactory.getInstance(KeyManagerFactory.getDefaultAlgorithm());
        keyManagers.init(keys, PASSWORD);
        SSLContext context = SSLContext.getInstance("TLS");
        javax.net.ssl.TrustManager[] trust = null;
        if (clientAuthority != null) {
            KeyStore anchors = KeyStore.getInstance("PKCS12");
            anchors.load(null, null);
            anchors.setCertificateEntry("client", certificate(clientAuthority));
            TrustManagerFactory factory = TrustManagerFactory.getInstance(TrustManagerFactory.getDefaultAlgorithm());
            factory.init(anchors);
            trust = factory.getTrustManagers();
        }
        context.init(keyManagers.getKeyManagers(), trust, null);
        SSLServerSocket listener = (SSLServerSocket)
                context.getServerSocketFactory().createServerSocket(0, 50, InetAddress.getLoopbackAddress());
        listener.setNeedClientAuth(clientAuthority != null);
        return new FakeServer(listener, (session, opcode, body) -> {});
    }

    private static String url(FakeServer server, String host) {
        return "tcps://app:pw@" + host + ":" + server.port() + "/shop";
    }

    private static ConnectionOptions options(TlsOptions tls) {
        return ConnectionOptions.builder()
                .tls(tls)
                .connectTimeout(java.time.Duration.ofSeconds(10))
                .build();
    }

    @Test
    void aSelfSignedCertificateIsTrustedByItsFingerprintWhateverTheHostName() throws Exception {
        try (FakeServer fake = serverWith(otherName, null);
                Connection connection = Mnemic.connect(
                        url(fake, "127.0.0.1"),
                        options(TlsOptions.builder()
                                .fingerprint(fingerprint(otherName))
                                .build()))) {
            assertTrue(connection.ping().toNanos() > 0);
        }
    }

    @Test
    void aFingerprintInLowerCaseWithColonsBetweenItsPairsIsTheFingerprint() throws Exception {
        try (FakeServer fake = serverWith(server, null);
                Connection connection = Mnemic.connect(
                        url(fake, "localhost"),
                        options(TlsOptions.builder()
                                .fingerprint(withColons(fingerprint(server)))
                                .build()))) {
            assertTrue(connection.isOpen());
        }
    }

    @Test
    void aWrongFingerprintRefusesTheServer() throws Exception {
        try (FakeServer fake = serverWith(server, null)) {
            ConnectionException refused = assertThrows(
                    ConnectionException.class,
                    () -> Mnemic.connect(
                            url(fake, "localhost"),
                            options(TlsOptions.builder()
                                    .fingerprint(fingerprint(client))
                                    .build())));
            assertEquals(RequestOutcome.NOT_SENT, refused.outcome());
            assertTrue(causes(refused).stream()
                    .anyMatch(cause -> String.valueOf(cause.getMessage()).contains("fingerprint")));
        }
    }

    /**
     * The SHA-256 of the whole certificate, which some tools call its fingerprint, names one certificate rather than
     * its key, so it is refused: the server's own fingerprint is the one its renewals keep.
     */
    @Test
    void theHashOfTheWholeCertificateIsRefused() throws Exception {
        String whole = sha256(certificate(server).getEncoded());
        String expected = "has the fingerprint " + fingerprint(server);
        try (FakeServer fake = serverWith(server, null)) {
            ConnectionException refused = assertThrows(
                    ConnectionException.class,
                    () -> Mnemic.connect(
                            url(fake, "localhost"),
                            options(TlsOptions.builder().fingerprint(whole).build())));
            assertEquals(RequestOutcome.NOT_SENT, refused.outcome());
            assertTrue(
                    causes(refused).stream()
                            .anyMatch(
                                    cause -> String.valueOf(cause.getMessage()).contains(expected)),
                    refused.toString());
        }
    }

    @Test
    void aCertificateOutsideItsValidityIsRefusedWhateverItsFingerprint() throws Exception {
        try (FakeServer fake = serverWith(expired, null)) {
            assertThrows(
                    ConnectionException.class,
                    () -> Mnemic.connect(
                            url(fake, "localhost"),
                            options(TlsOptions.builder()
                                    .fingerprint(fingerprint(expired))
                                    .build())));
        }
    }

    /** A URL's {@code ?fingerprint=}, in any spelling the grammar allows, trusts the server as the option does. */
    @Test
    void aUrlsFingerprintTrustsTheServer() throws Exception {
        try (FakeServer fake = serverWith(otherName, null)) {
            for (String spelled : List.of(fingerprint(otherName), withColons(fingerprint(otherName)))) {
                try (Connection connection = Mnemic.connect(
                        url(fake, "127.0.0.1") + "?fingerprint=" + spelled, options(TlsOptions.platform()))) {
                    assertTrue(connection.ping().toNanos() > 0);
                }
            }
        }
    }

    @Test
    void theSameFingerprintInTheUrlAndTheOptionsTrustsTheServer() throws Exception {
        try (FakeServer fake = serverWith(server, null);
                Connection connection = Mnemic.connect(
                        url(fake, "localhost") + "?fingerprint=" + fingerprint(server),
                        options(TlsOptions.builder()
                                .fingerprint(withColons(fingerprint(server)))
                                .build()))) {
            assertTrue(connection.isOpen());
        }
    }

    /**
     * A refusal of the URL and the options together, before any socket opens: a listener that would accept the
     * connection sees none, and the refusal is no refusal of the URL's grammar.
     */
    private static void refusedBeforeAnySocketOpens(String query, TlsOptions tls) throws Exception {
        try (ServerSocket listener = new ServerSocket(0, 50, InetAddress.getLoopbackAddress())) {
            String url = "tcps://app:pw@localhost:" + listener.getLocalPort() + "/shop" + query;
            IllegalArgumentException refused =
                    assertThrows(IllegalArgumentException.class, () -> Mnemic.connect(url, options(tls)));
            assertFalse(refused instanceof ConnectionUrl.Refused, refused.getMessage());
            IllegalArgumentException pooled = assertThrows(
                    IllegalArgumentException.class,
                    () -> Mnemic.pool(
                            url, PoolOptions.builder().connection(options(tls)).build()));
            assertEquals(refused.getMessage(), pooled.getMessage());
            listener.setSoTimeout(200);
            assertThrows(SocketTimeoutException.class, listener::accept, "a socket opened");
        }
    }

    @Test
    void differentFingerprintsInTheUrlAndTheOptionsAreRefusedBeforeAnySocketOpens() throws Exception {
        refusedBeforeAnySocketOpens(
                "?fingerprint=" + fingerprint(server),
                TlsOptions.builder().fingerprint(fingerprint(client)).build());
    }

    /**
     * A URL's fingerprint beside the options' own way to trust the server, a trust store or authorities, which it would
     * replace, is refused as the two given to the options are: each would decide alone which certificate to trust.
     */
    @Test
    void aUrlsFingerprintBesideTheOptionsTrustStoreOrAuthoritiesIsRefusedBeforeAnySocketOpens() throws Exception {
        KeyStore anchors = KeyStore.getInstance("PKCS12");
        anchors.load(null, null);
        anchors.setCertificateEntry("server", certificate(server));
        for (TlsOptions tls : List.of(
                TlsOptions.builder()
                        .trustCertificates(List.of(certificate(server)))
                        .build(),
                TlsOptions.builder().trustStore(anchors).build())) {
            refusedBeforeAnySocketOpens("?fingerprint=" + fingerprint(server), tls);
        }
    }

    /**
     * The one rule the options, a connection, a pool and the code generator decide by, each in its own words: a
     * fingerprint, the URL's or the options', beside a trust store or authorities contradicts them, before two
     * fingerprints of different keys do; the same bytes in any spelling are one fingerprint, and a fingerprint alone,
     * authorities alone or neither is no contradiction.
     */
    @Test
    void everyWayToTrustTheServerCombinesByOneRule() {
        String key = "AB".repeat(32);
        String same = withColons(key);
        String other = "CD".repeat(32);
        ConnectionUrl none = ConnectionUrl.parse("tcps://app:pw@h/shop");
        ConnectionUrl named = ConnectionUrl.parse("tcps://app:pw@h/shop?fingerprint=" + key.toLowerCase(Locale.ROOT));
        record Row(ConnectionUrl url, String option, boolean authorities, Tls.Contradiction expected) {}
        List<Row> rows = List.of(
                new Row(null, null, false, null),
                new Row(null, null, true, null),
                new Row(null, same, false, null),
                new Row(null, same, true, Tls.Contradiction.BESIDE_AUTHORITIES),
                new Row(none, null, false, null),
                new Row(none, null, true, null),
                new Row(none, same, false, null),
                new Row(none, same, true, Tls.Contradiction.BESIDE_AUTHORITIES),
                new Row(named, null, false, null),
                new Row(named, null, true, Tls.Contradiction.BESIDE_AUTHORITIES),
                new Row(named, same, false, null),
                new Row(named, same, true, Tls.Contradiction.BESIDE_AUTHORITIES),
                new Row(named, other, false, Tls.Contradiction.ANOTHER_KEY),
                new Row(named, other, true, Tls.Contradiction.BESIDE_AUTHORITIES));
        for (Row row : rows) {
            byte[] option = row.option() == null ? null : Fingerprint.parse(row.option());
            assertEquals(
                    row.expected(),
                    Tls.contradiction(row.url(), option, row.authorities()),
                    row.url() + ", option " + row.option() + ", authorities " + row.authorities());
        }
    }

    @Test
    void thePlatformTrustStoreRefusesASelfSignedServer() throws Exception {
        try (FakeServer fake = serverWith(server, null)) {
            assertThrows(
                    ConnectionException.class,
                    () -> Mnemic.connect(url(fake, "localhost"), options(TlsOptions.platform())));
        }
    }

    @Test
    void anAuthorityTrustsTheServerAndTheHostNameIsChecked() throws Exception {
        TlsOptions trusted = TlsOptions.builder()
                .trustCertificates(List.of(certificate(server)))
                .build();
        try (FakeServer fake = serverWith(server, null)) {
            try (Connection connection = Mnemic.connect(url(fake, "localhost"), options(trusted))) {
                assertTrue(connection.isOpen());
            }
            try (Connection connection = Mnemic.connect(url(fake, "127.0.0.1"), options(trusted))) {
                assertTrue(connection.isOpen());
            }
        }
        TlsOptions trustedOther = TlsOptions.builder()
                .trustCertificates(List.of(certificate(otherName)))
                .build();
        try (FakeServer fake = serverWith(otherName, null)) {
            assertThrows(
                    ConnectionException.class, () -> Mnemic.connect(url(fake, "127.0.0.1"), options(trustedOther)));
        }
    }

    /** The server names a handshake to one listener sent, the host given or none for an address. */
    private static List<String> serverNamesSentTo(String host) throws Exception {
        KeyManagerFactory keyManagers = KeyManagerFactory.getInstance(KeyManagerFactory.getDefaultAlgorithm());
        keyManagers.init(server, PASSWORD);
        SSLContext context = SSLContext.getInstance("TLS");
        context.init(keyManagers.getKeyManagers(), null, null);
        try (SSLServerSocket listener = (SSLServerSocket)
                context.getServerSocketFactory().createServerSocket(0, 50, InetAddress.getLoopbackAddress())) {
            java.util.concurrent.CompletableFuture<List<String>> names = new java.util.concurrent.CompletableFuture<>();
            Thread.ofVirtual().start(() -> {
                try (javax.net.ssl.SSLSocket accepted = (javax.net.ssl.SSLSocket) listener.accept()) {
                    accepted.startHandshake();
                    names.complete(((javax.net.ssl.ExtendedSSLSession) accepted.getSession())
                            .getRequestedServerNames().stream()
                                    .map(name ->
                                            new String(name.getEncoded(), java.nio.charset.StandardCharsets.US_ASCII))
                                    .toList());
                } catch (IOException failure) {
                    names.completeExceptionally(failure);
                }
            });
            TlsOptions trusted =
                    TlsOptions.builder().fingerprint(fingerprint(server)).build();
            try (Connection connection = Mnemic.connect(
                    "tcps://app:pw@" + host + ":" + listener.getLocalPort() + "/shop", options(trusted))) {
                connection.isOpen();
            } catch (ConnectionException closed) {
                // The listener closes once the handshake is done, before any Connect-Ok.
            }
            return names.get(20, TimeUnit.SECONDS);
        }
    }

    @Test
    void theHostIsTheServerNameAndAnAddressSendsNone() throws Exception {
        assertEquals(List.of("localhost"), serverNamesSentTo("localhost"));
        assertEquals(List.of(), serverNamesSentTo("127.0.0.1"));
    }

    @Test
    void mutualTlsPresentsTheClientCertificate() throws Exception {
        try (FakeServer fake = serverWith(server, client)) {
            assertThrows(
                    ConnectionException.class,
                    () -> Mnemic.connect(
                            url(fake, "localhost"),
                            options(TlsOptions.builder()
                                    .fingerprint(fingerprint(server))
                                    .build())));
            TlsOptions mutual = TlsOptions.builder()
                    .fingerprint(fingerprint(server))
                    .clientCertificate(client, PASSWORD)
                    .build();
            try (Connection connection = Mnemic.connect(url(fake, "localhost"), options(mutual))) {
                assertTrue(connection.ping().toNanos() > 0);
            }
        }
    }

    /**
     * The option reads a fingerprint by the one grammar, so a space, which the server's log never prints, is refused
     * as every other malformed text is, and so are a fingerprint and authorities together.
     */
    @Test
    void aMalformedFingerprintOrTwoWaysOfTrustAreRefusedBeforeAnyConnection() {
        String digits = "0".repeat(64);
        for (String malformed : List.of(
                "abc",
                "g".repeat(64),
                "00 ".repeat(31) + "00",
                digits + " ",
                ":" + digits,
                digits.substring(0, 2) + "::" + digits.substring(2),
                "0:" + digits.substring(1))) {
            IllegalArgumentException refused = assertThrows(
                    IllegalArgumentException.class, () -> TlsOptions.builder().fingerprint(malformed), malformed);
            assertTrue(refused.getMessage().contains("fingerprint"), refused.getMessage());
        }
        assertThrows(
                IllegalArgumentException.class,
                () -> TlsOptions.builder()
                        .fingerprint(digits)
                        .trustCertificates(List.of(certificateOrFail()))
                        .build());
    }

    private static X509Certificate certificateOrFail() {
        try {
            return certificate(server);
        } catch (GeneralSecurityException failure) {
            throw new AssertionError(failure);
        }
    }

    private static List<Throwable> causes(Throwable failure) {
        List<Throwable> chain = new ArrayList<>();
        for (Throwable cause = failure; cause != null && !chain.contains(cause); cause = cause.getCause()) {
            chain.add(cause);
        }
        return chain;
    }
}
