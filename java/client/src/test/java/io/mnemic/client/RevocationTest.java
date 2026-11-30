// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import com.sun.net.httpserver.HttpExchange;
import com.sun.net.httpserver.HttpServer;
import io.mnemic.client.internal.transport.Fingerprint;
import io.mnemic.client.testing.FakeServer;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.math.BigInteger;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.URLDecoder;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.GeneralSecurityException;
import java.security.KeyStore;
import java.security.PrivateKey;
import java.security.Signature;
import java.security.cert.CertificateFactory;
import java.security.cert.X509Certificate;
import java.time.Duration;
import java.time.Instant;
import java.time.ZoneOffset;
import java.time.format.DateTimeFormatter;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Base64;
import java.util.HexFormat;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import javax.net.ssl.KeyManagerFactory;
import javax.net.ssl.SSLContext;
import javax.net.ssl.SSLServerSocket;
import org.junit.jupiter.api.AfterAll;
import org.junit.jupiter.api.BeforeAll;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

/**
 * Revocation, checked online by default as the connection page's rule says: a certificate validated through its chain
 * is refused when its revocation is definitive or cannot be determined, and one trusted by its fingerprint only when it
 * is definitive.
 * The test's authority issues leaves whose CRL distribution point is a URL on loopback that serves an empty CRL, one
 * that revokes the leaf, or nothing, and some whose OCSP responder, on the same server and signing with the authority's
 * key, answers good, revoked or try later. A CRL is fetched only when OCSP gives no answer, which the server's count of
 * the requests for each path shows.
 */
class RevocationTest {
    private static final char[] PASSWORD = "changeit".toCharArray();

    @TempDir
    static Path folder;

    private static HttpServer crls;
    private static final Map<String, byte[]> SERVED = new ConcurrentHashMap<>();
    private static final Map<String, AtomicInteger> REQUESTED = new ConcurrentHashMap<>();
    private static X509Certificate authority;
    private static PrivateKey authorityKey;
    private static KeyStore good;
    private static KeyStore revoked;
    private static KeyStore unknown;
    private static KeyStore answered;
    private static KeyStore revokedByOcsp;
    private static KeyStore laterGood;
    private static KeyStore laterRevoked;

    /** What the OCSP responder answers for a certificate's serial number. */
    private enum Answer {
        GOOD,
        REVOKED,
        TRY_LATER
    }

    private static final Map<BigInteger, Answer> ANSWERS = new ConcurrentHashMap<>();

    private static String keytool(String... arguments) throws IOException, InterruptedException {
        List<String> command = new ArrayList<>(List.of(
                Path.of(System.getProperty("java.home"), "bin", "keytool").toString()));
        command.addAll(List.of(arguments));
        Process process = new ProcessBuilder(command).redirectErrorStream(true).start();
        String output = new String(process.getInputStream().readAllBytes(), StandardCharsets.UTF_8);
        if (!process.waitFor(60, TimeUnit.SECONDS) || process.exitValue() != 0) {
            throw new IllegalStateException("keytool " + List.of(arguments) + " failed: " + output);
        }
        return output;
    }

    private static List<String> store(String name) {
        return List.of(
                "-keystore",
                folder.resolve(name + ".p12").toString(),
                "-storetype",
                "PKCS12",
                "-storepass",
                "changeit",
                "-keypass",
                "changeit");
    }

    private static String[] with(List<String> store, String... arguments) {
        List<String> all = new ArrayList<>(List.of(arguments));
        all.addAll(store);
        return all.toArray(String[]::new);
    }

    /** The DER of a CRL distribution points extension naming one URI, as keytool takes an extension's value. */
    private static String distributionPoint(String uri) {
        byte[] name = uri.getBytes(StandardCharsets.US_ASCII);
        byte[] general = tagged(0x86, name);
        byte[] fullName = tagged(0xA0, general);
        byte[] pointName = tagged(0xA0, fullName);
        byte[] point = tagged(0x30, pointName);
        byte[] points = tagged(0x30, point);
        return HexFormat.ofDelimiter(":").formatHex(points);
    }

    /** A DER element of the tag given whose content is the parts given, one after another. */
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

    private static byte[] bytes(int... values) {
        byte[] all = new byte[values.length];
        for (int index = 0; index < values.length; index++) {
            all[index] = (byte) values[index];
        }
        return all;
    }

    /** A DER element read back: its tag, and its whole encoding's and its content's place in the bytes it is in. */
    private static final class Element {
        private final int tag;
        private final byte[] data;
        private final int start;
        private final int contentStart;
        private final int end;

        Element(int tag, byte[] data, int start, int contentStart, int end) {
            this.tag = tag;
            this.data = data;
            this.start = start;
            this.contentStart = contentStart;
            this.end = end;
        }

        int tag() {
            return tag;
        }

        byte[] encoding() {
            return Arrays.copyOfRange(data, start, end);
        }

        byte[] content() {
            return Arrays.copyOfRange(data, contentStart, end);
        }

        List<Element> children() {
            return elements(data, contentStart, end);
        }
    }

    private static List<Element> elements(byte[] data, int from, int to) {
        List<Element> found = new ArrayList<>();
        int at = from;
        while (at < to) {
            int start = at;
            int tag = data[at++] & 0xFF;
            int length = data[at++] & 0xFF;
            if (length >= 0x80) {
                int count = length & 0x7F;
                length = 0;
                for (int index = 0; index < count; index++) {
                    length = (length << 8) | (data[at++] & 0xFF);
                }
            }
            found.add(new Element(tag, data, start, at, at + length));
            at += length;
        }
        return found;
    }

    private static byte[] generalizedTime(Instant instant) {
        String text = DateTimeFormatter.ofPattern("yyyyMMddHHmmss'Z'")
                .withZone(ZoneOffset.UTC)
                .format(instant);
        return tagged(0x18, text.getBytes(StandardCharsets.US_ASCII));
    }

    /**
     * The responder's answer to an OCSP request for one certificate (RFC 6960 section 4.2.1): try later, or a basic
     * response the authority signs that names the request's certificate identifier and its status by its serial
     * number.
     */
    private static byte[] ocspResponse(byte[] request) throws GeneralSecurityException {
        Element tbsRequest =
                elements(request, 0, request.length).get(0).children().get(0);
        Element requestList = tbsRequest.children().stream()
                .filter(element -> element.tag() == 0x30)
                .findFirst()
                .orElseThrow();
        Element certificateId = requestList.children().get(0).children().get(0);
        BigInteger serial = new BigInteger(certificateId.children().get(3).content());
        Answer answer = ANSWERS.get(serial);
        if (answer == null) {
            throw new IllegalStateException("The responder was asked about the unknown serial " + serial + ".");
        }
        if (answer == Answer.TRY_LATER) {
            return tagged(0x30, bytes(0x0A, 0x01, 0x03));
        }
        Instant now = Instant.now();
        byte[] status = answer == Answer.GOOD
                ? bytes(0x80, 0x00)
                : tagged(0xA1, generalizedTime(now.minus(Duration.ofHours(1))));
        byte[] single = tagged(
                0x30,
                certificateId.encoding(),
                status,
                generalizedTime(now),
                tagged(0xA0, generalizedTime(now.plus(Duration.ofDays(1)))));
        byte[] responseData = tagged(
                0x30,
                tagged(0xA1, authority.getSubjectX500Principal().getEncoded()),
                generalizedTime(now),
                tagged(0x30, single));
        Signature signer = Signature.getInstance("SHA256withECDSA");
        signer.initSign(authorityKey);
        signer.update(responseData);
        byte[] ecdsaWithSha256 = tagged(0x30, tagged(0x06, bytes(0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 0x03, 0x02)));
        byte[] basic = tagged(0x30, responseData, ecdsaWithSha256, tagged(0x03, bytes(0x00), signer.sign()));
        byte[] idPkixOcspBasic = tagged(0x06, bytes(0x2B, 0x06, 0x01, 0x05, 0x05, 0x07, 0x30, 0x01, 0x01));
        return tagged(0x30, bytes(0x0A, 0x01, 0x00), tagged(0xA0, tagged(0x30, idPkixOcspBasic, tagged(0x04, basic))));
    }

    private static void answerOcsp(HttpExchange exchange) throws IOException {
        REQUESTED.computeIfAbsent("/ocsp", path -> new AtomicInteger()).incrementAndGet();
        byte[] request;
        if ("POST".equals(exchange.getRequestMethod())) {
            try (InputStream in = exchange.getRequestBody()) {
                request = in.readAllBytes();
            }
        } else {
            // A GET's path is the responder's URL and the request in base64, URL-encoded (RFC 6960 appendix A.1).
            String encoded = exchange.getRequestURI().getRawPath().substring("/ocsp/".length());
            request = Base64.getDecoder().decode(URLDecoder.decode(encoded, StandardCharsets.UTF_8));
        }
        byte[] body;
        try {
            body = ocspResponse(request);
        } catch (GeneralSecurityException | RuntimeException failure) {
            exchange.sendResponseHeaders(500, -1);
            exchange.close();
            throw new IOException(failure);
        }
        exchange.getResponseHeaders().add("Content-Type", "application/ocsp-response");
        exchange.sendResponseHeaders(200, body.length);
        try (OutputStream out = exchange.getResponseBody()) {
            out.write(body);
        }
        exchange.close();
    }

    private static String loopback(String path) {
        return "http://127.0.0.1:" + crls.getAddress().getPort() + path;
    }

    /**
     * A leaf the authority issues for localhost and 127.0.0.1, its CRL at the path given and, when asked, the OCSP
     * responder, with the chain to it.
     */
    private static KeyStore leaf(String name, String crlPath, boolean ocsp) throws Exception {
        keytool(with(
                store(name),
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
        keytool(with(store(name), "-certreq", "-alias", name, "-file", request.toString()));
        Path issued = folder.resolve(name + ".cer");
        List<String> issuing = new ArrayList<>(List.of(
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
                "2.5.29.31=" + distributionPoint(loopback(crlPath)),
                "-validity",
                "30"));
        if (ocsp) {
            issuing.addAll(List.of("-ext", "AIA=ocsp:uri:" + loopback("/ocsp")));
        }
        keytool(with(store("ca"), issuing.toArray(String[]::new)));
        keytool(with(
                store(name),
                "-importcert",
                "-noprompt",
                "-alias",
                "ca",
                "-file",
                folder.resolve("ca.cer").toString()));
        keytool(with(store(name), "-importcert", "-alias", name, "-file", issued.toString()));
        KeyStore keys = KeyStore.getInstance("PKCS12");
        try (InputStream in = Files.newInputStream(folder.resolve(name + ".p12"))) {
            keys.load(in, PASSWORD);
        }
        return keys;
    }

    private static byte[] crl(String name, BigInteger... revokedSerials) throws Exception {
        Path file = folder.resolve(name + ".crl");
        List<String> arguments = new ArrayList<>(List.of("-gencrl", "-alias", "ca", "-file", file.toString()));
        for (BigInteger serial : revokedSerials) {
            arguments.addAll(List.of("-id", serial.toString()));
        }
        keytool(with(store("ca"), arguments.toArray(String[]::new)));
        return Files.readAllBytes(file);
    }

    private static X509Certificate certificate(KeyStore keys, String alias) throws Exception {
        return (X509Certificate) keys.getCertificate(alias);
    }

    private static int requested(String path) {
        AtomicInteger count = REQUESTED.get(path);
        return count == null ? 0 : count.get();
    }

    @BeforeAll
    static void issueTheCertificates() throws Exception {
        crls = HttpServer.create(new InetSocketAddress(InetAddress.getLoopbackAddress(), 0), 0);
        crls.createContext("/", exchange -> {
            String path = exchange.getRequestURI().getPath();
            REQUESTED.computeIfAbsent(path, each -> new AtomicInteger()).incrementAndGet();
            byte[] body = SERVED.get(path);
            if (body == null) {
                exchange.sendResponseHeaders(404, -1);
            } else {
                exchange.getResponseHeaders().add("Content-Type", "application/pkix-crl");
                exchange.sendResponseHeaders(200, body.length);
                try (OutputStream out = exchange.getResponseBody()) {
                    out.write(body);
                }
            }
            exchange.close();
        });
        crls.createContext("/ocsp", RevocationTest::answerOcsp);
        crls.start();
        keytool(with(
                store("ca"),
                "-genkeypair",
                "-alias",
                "ca",
                "-keyalg",
                "EC",
                "-groupname",
                "secp256r1",
                "-dname",
                "CN=Test Authority",
                "-ext",
                "bc:c",
                "-validity",
                "30"));
        keytool(with(
                store("ca"),
                "-exportcert",
                "-alias",
                "ca",
                "-file",
                folder.resolve("ca.cer").toString()));
        try (InputStream in = Files.newInputStream(folder.resolve("ca.cer"))) {
            authority =
                    (X509Certificate) CertificateFactory.getInstance("X.509").generateCertificate(in);
        }
        KeyStore authorityStore = KeyStore.getInstance("PKCS12");
        try (InputStream in = Files.newInputStream(folder.resolve("ca.p12"))) {
            authorityStore.load(in, PASSWORD);
        }
        authorityKey = (PrivateKey) authorityStore.getKey("ca", PASSWORD);
        good = leaf("good", "/good.crl", false);
        revoked = leaf("revoked", "/revoked.crl", false);
        unknown = leaf("unknown", "/unknown.crl", false);
        answered = leaf("answered", "/unreachable.crl", true);
        revokedByOcsp = leaf("ocsp-revoked", "/ocsp-revoked.crl", true);
        laterGood = leaf("later-good", "/later-good.crl", true);
        laterRevoked = leaf("later-revoked", "/later-revoked.crl", true);
        SERVED.put("/good.crl", crl("good"));
        SERVED.put(
                "/revoked.crl", crl("revoked", certificate(revoked, "revoked").getSerialNumber()));
        SERVED.put("/ocsp-revoked.crl", crl("ocsp-revoked"));
        SERVED.put("/later-good.crl", crl("later-good"));
        SERVED.put(
                "/later-revoked.crl",
                crl("later-revoked", certificate(laterRevoked, "later-revoked").getSerialNumber()));
        ANSWERS.put(certificate(answered, "answered").getSerialNumber(), Answer.GOOD);
        ANSWERS.put(certificate(revokedByOcsp, "ocsp-revoked").getSerialNumber(), Answer.REVOKED);
        ANSWERS.put(certificate(laterGood, "later-good").getSerialNumber(), Answer.TRY_LATER);
        ANSWERS.put(certificate(laterRevoked, "later-revoked").getSerialNumber(), Answer.TRY_LATER);
    }

    @AfterAll
    static void stopTheCrlServer() {
        crls.stop(0);
    }

    private static FakeServer serverWith(KeyStore keys) throws Exception {
        KeyManagerFactory keyManagers = KeyManagerFactory.getInstance(KeyManagerFactory.getDefaultAlgorithm());
        keyManagers.init(keys, PASSWORD);
        SSLContext context = SSLContext.getInstance("TLS");
        context.init(keyManagers.getKeyManagers(), null, null);
        SSLServerSocket listener = (SSLServerSocket)
                context.getServerSocketFactory().createServerSocket(0, 50, InetAddress.getLoopbackAddress());
        return new FakeServer(listener, (session, opcode, body) -> {});
    }

    private static Connection connect(FakeServer server, TlsOptions tls) {
        return Mnemic.connect(
                "tcps://app:pw@localhost:" + server.port() + "/shop",
                ConnectionOptions.builder().tls(tls).build());
    }

    private static TlsOptions trusted() {
        return TlsOptions.builder().trustCertificates(List.of(authority)).build();
    }

    private static TlsOptions byFingerprint(KeyStore keys, String alias) throws Exception {
        return TlsOptions.builder()
                .fingerprint(
                        Fingerprint.text(Fingerprint.of(certificate(keys, alias).getEncoded())))
                .build();
    }

    private static void assertRevoked(ConnectionException refused) {
        assertTrue(
                String.valueOf(refused.getMessage()).contains("revoked")
                        || String.valueOf(refused.getCause())
                                .toLowerCase(Locale.ROOT)
                                .contains("revoked"),
                String.valueOf(refused));
    }

    @Test
    void aChainWhoseCrlListsNothingIsTrusted() throws Exception {
        try (FakeServer server = serverWith(good);
                Connection connection = connect(server, trusted())) {
            assertTrue(connection.isOpen());
        }
    }

    @Test
    void aChainWhoseCrlRevokesTheLeafIsRefused() throws Exception {
        try (FakeServer server = serverWith(revoked)) {
            assertRevoked(assertThrows(ConnectionException.class, () -> connect(server, trusted())));
        }
    }

    @Test
    void aChainWhoseRevocationCannotBeDeterminedIsRefusedUnlessTheCheckIsOff() throws Exception {
        try (FakeServer server = serverWith(unknown)) {
            assertThrows(ConnectionException.class, () -> connect(server, trusted()));
            TlsOptions unchecked = TlsOptions.builder()
                    .trustCertificates(List.of(authority))
                    .checkRevocation(false)
                    .build();
            try (Connection connection = connect(server, unchecked)) {
                assertTrue(connection.isOpen());
            }
        }
    }

    @Test
    void aCertificateTrustedByItsFingerprintIsRefusedOnlyOnADefinitiveRevocation() throws Exception {
        try (FakeServer server = serverWith(unknown);
                Connection connection = connect(server, byFingerprint(unknown, "unknown"))) {
            assertTrue(connection.isOpen(), "a revocation that cannot be determined does not refuse a fingerprint");
        }
        try (FakeServer server = serverWith(revoked)) {
            assertThrows(ConnectionException.class, () -> connect(server, byFingerprint(revoked, "revoked")));
        }
    }

    @Test
    void aCertificateOcspAnswersForFetchesNoCrl() throws Exception {
        int asked = requested("/ocsp");
        try (FakeServer server = serverWith(answered)) {
            try (Connection connection = connect(server, trusted())) {
                assertTrue(connection.isOpen());
            }
            try (Connection connection = connect(server, byFingerprint(answered, "answered"))) {
                assertTrue(connection.isOpen());
            }
        }
        assertTrue(requested("/ocsp") >= asked + 2, "OCSP was asked on each connect");
        assertEquals(0, requested("/unreachable.crl"), "a distribution point OCSP makes needless is never fetched");
    }

    @Test
    void aCertificateOcspReportsRevokedIsRefusedEvenWhenTrustedByItsFingerprint() throws Exception {
        try (FakeServer server = serverWith(revokedByOcsp)) {
            assertRevoked(assertThrows(ConnectionException.class, () -> connect(server, trusted())));
            assertRevoked(assertThrows(
                    ConnectionException.class, () -> connect(server, byFingerprint(revokedByOcsp, "ocsp-revoked"))));
        }
        assertEquals(0, requested("/ocsp-revoked.crl"), "OCSP's answer is definitive; its CRL is never fetched");
    }

    @Test
    void aCertificateOcspGivesNoAnswerForIsCheckedByItsCrlFetchedOnceUntilItsNextUpdate() throws Exception {
        try (FakeServer server = serverWith(laterGood)) {
            for (int attempt = 0; attempt < 2; attempt++) {
                try (Connection connection = connect(server, trusted())) {
                    assertTrue(connection.isOpen());
                }
            }
        }
        assertEquals(1, requested("/later-good.crl"), "the list is fetched when OCSP gives no answer, then kept");
        try (FakeServer server = serverWith(laterRevoked)) {
            assertRevoked(assertThrows(ConnectionException.class, () -> connect(server, trusted())));
        }
        assertEquals(1, requested("/later-revoked.crl"));
    }
}
