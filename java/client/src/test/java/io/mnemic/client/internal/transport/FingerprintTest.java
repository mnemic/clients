// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.transport;

import static org.junit.jupiter.api.Assertions.assertArrayEquals;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;

import io.mnemic.client.testing.Kit;
import java.io.ByteArrayInputStream;
import java.security.cert.CertificateFactory;
import java.security.cert.CertificateParsingException;
import java.security.cert.X509Certificate;
import java.util.Arrays;
import java.util.Base64;
import java.util.HexFormat;
import java.util.List;
import java.util.Map;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.ValueSource;

/**
 * The fingerprint's one grammar, every spelling it allows and the ones it refuses, and the walk of a certificate's DER
 * to its {@code subjectPublicKeyInfo}, which refuses every input that is not one DER certificate of that shape and
 * throws nothing else.
 */
class FingerprintTest {
    private static final String DIGITS = "5C8FF8EBC0FDA8176E71306CCD79810780031F5D787BCEA74C5B4549AB9BC3B6";

    private static final List<Map<String, Object>> KIT = Kit.objects(Kit.load("fingerprints.json"), "certificates");

    private static final List<byte[]> CERTIFICATES =
            KIT.stream().map(entry -> der(Kit.string(entry, "pem"))).toList();

    private static byte[] der(String pem) {
        return Base64.getMimeDecoder()
                .decode(pem.replace("-----BEGIN CERTIFICATE-----", "").replace("-----END CERTIFICATE-----", ""));
    }

    /** The digits with a colon between every two pairs. */
    private static String colons(String digits) {
        StringBuilder text = new StringBuilder();
        for (int index = 0; index < digits.length(); index += 2) {
            text.append(index == 0 ? "" : ":").append(digits, index, index + 2);
        }
        return text.toString();
    }

    @Test
    void theGrammarReadsEverySpellingItAllowsAsTheSameBytes() {
        byte[] expected = HexFormat.of().parseHex(DIGITS);
        for (String spelling : List.of(
                DIGITS,
                DIGITS.toLowerCase(java.util.Locale.ROOT),
                colons(DIGITS),
                colons(DIGITS).toLowerCase(java.util.Locale.ROOT),
                DIGITS.substring(0, 8) + ":" + DIGITS.substring(8, 16) + ":" + DIGITS.substring(16))) {
            byte[] parsed = Fingerprint.parse(spelling);
            assertNotNull(parsed, spelling);
            assertArrayEquals(expected, parsed, spelling);
        }
        assertEquals(DIGITS, Fingerprint.text(expected));
    }

    @ParameterizedTest
    @ValueSource(
            strings = {
                "",
                "5C8FF8EBC0FDA8176E71306CCD79810780031F5D787BCEA74C5B4549AB9BC3B",
                "5C8FF8EBC0FDA8176E71306CCD79810780031F5D787BCEA74C5B4549AB9BC3B6A",
                "5C8FF8EBC0FDA8176E71306CCD79810780031F5D787BCEA74C5B4549AB9BC3B6AB",
                "G5C8FF8EBC0FDA8176E71306CCD79810780031F5D787BCEA74C5B4549AB9BC3B",
                ":5C8FF8EBC0FDA8176E71306CCD79810780031F5D787BCEA74C5B4549AB9BC3B6",
                "5C8FF8EBC0FDA8176E71306CCD79810780031F5D787BCEA74C5B4549AB9BC3B6:",
                "5C::8FF8EBC0FDA8176E71306CCD79810780031F5D787BCEA74C5B4549AB9BC3B6",
                "5:C8FF8EBC0FDA8176E71306CCD79810780031F5D787BCEA74C5B4549AB9BC3B6",
                "5C 8FF8EBC0FDA8176E71306CCD79810780031F5D787BCEA74C5B4549AB9BC3B6",
                " 5C8FF8EBC0FDA8176E71306CCD79810780031F5D787BCEA74C5B4549AB9BC3B6",
                "5C8FF8EBC0FDA8176E71306CCD79810780031F5D787BCEA74C5B4549AB9BC3B6 ",
                "5C-8F-F8-EB-C0-FD-A8-17-6E-71-30-6C-CD-79-81-07-80-03-1F-5D-78-7B-CE-A7-4C-5B-45-49-AB-9B-C3-B6",
                "０5C8FF8EBC0FDA8176E71306CCD79810780031F5D787BCEA74C5B4549AB9BC3B",
                "٥C8FF8EBC0FDA8176E71306CCD79810780031F5D787BCEA74C5B4549AB9BC3B6"
            })
    void theGrammarRefusesEveryOtherText(String text) {
        assertNull(Fingerprint.parse(text), text);
    }

    @Test
    void theWalkFindsTheSubjectPublicKeyInfoTheJdkReadsFromANamedCurvesCertificate() throws Exception {
        // ecdsa-p256 names its curve, which the JDK re-encodes as the certificate writes it: the two must agree.
        byte[] certificate = KIT.stream()
                .filter(entry -> Kit.string(entry, "name").equals("ecdsa-p256"))
                .map(entry -> der(Kit.string(entry, "pem")))
                .findFirst()
                .orElseThrow();
        X509Certificate parsed = (X509Certificate)
                CertificateFactory.getInstance("X.509").generateCertificate(new ByteArrayInputStream(certificate));
        assertArrayEquals(
                java.security.MessageDigest.getInstance("SHA-256")
                        .digest(parsed.getPublicKey().getEncoded()),
                Fingerprint.of(certificate));
    }

    /** Every input that is not one DER certificate is refused as unparsable, never with another exception. */
    @Test
    void aCertificateCutShortOrExtendedIsRefused() {
        for (byte[] certificate : CERTIFICATES) {
            for (int length = 0; length < certificate.length; length++) {
                byte[] cut = Arrays.copyOf(certificate, length);
                assertThrows(CertificateParsingException.class, () -> Fingerprint.of(cut), "cut at " + length);
            }
            byte[] extended = Arrays.copyOf(certificate, certificate.length + 1);
            assertThrows(CertificateParsingException.class, () -> Fingerprint.of(extended), "a byte after it");
        }
    }

    private static byte[] bytes(int... values) {
        byte[] bytes = new byte[values.length];
        for (int index = 0; index < values.length; index++) {
            bytes[index] = (byte) values[index];
        }
        return bytes;
    }

    /** The smallest certificate shape: its {@code tbsCertificate} a serial number, four SEQUENCEs and a key. */
    private static final int[] TBS = {
        0x02, 0x01, 0x01, 0x30, 0x00, 0x30, 0x00, 0x30, 0x00, 0x30, 0x00, 0x30, 0x02, 0x05, 0x00
    };

    private static int[] concat(int[]... parts) {
        return Arrays.stream(parts).flatMapToInt(Arrays::stream).toArray();
    }

    /** A SEQUENCE around a {@code tbsCertificate} of these contents, both with the shortest lengths. */
    private static byte[] certificate(int... tbs) {
        return bytes(concat(new int[] {0x30, tbs.length + 2, 0x30, tbs.length}, tbs));
    }

    @Test
    void theSixthElementOfTheTbsCertificateIsHashedAfterAVersionOrWithout() throws Exception {
        byte[] key = java.security.MessageDigest.getInstance("SHA-256").digest(bytes(0x30, 0x02, 0x05, 0x00));
        assertArrayEquals(key, Fingerprint.of(certificate(TBS)));
        assertArrayEquals(key, Fingerprint.of(certificate(concat(new int[] {0xA0, 0x03, 0x02, 0x01, 0x02}, TBS))));
    }

    /**
     * Encodings DER does not allow, or a certificate does not have, each in an otherwise well-formed certificate: an
     * indefinite length, a long-form length under 128 or with a leading zero, a length of five octets or beyond what
     * an int holds, a length past its enclosing element, bytes after the certificate, a high tag number, a
     * {@code tbsCertificate} that is no SEQUENCE or opens with neither a version nor a serial number, one that ends
     * before its {@code subjectPublicKeyInfo}, and a {@code subjectPublicKeyInfo} that is no SEQUENCE.
     */
    @Test
    void anEncodingDerOrACertificateDoesNotAllowIsRefused() {
        int[] inner = concat(new int[] {0x30, TBS.length}, TBS);
        List<byte[]> refused = List.of(
                bytes(),
                bytes(0x30),
                bytes(concat(new int[] {0x30, 0x80}, inner, new int[] {0x00, 0x00})),
                bytes(concat(new int[] {0x30, 0x81, inner.length}, inner)),
                bytes(concat(new int[] {0x30, 0x82, 0x00, inner.length}, inner)),
                bytes(concat(new int[] {0x30, 0x85, 0x00, 0x00, 0x00, 0x00, inner.length}, inner)),
                bytes(concat(new int[] {0x30, 0x84, 0xFF, 0xFF, 0xFF, 0xFF}, inner)),
                bytes(concat(new int[] {0x30, 0x84, 0x7F, 0xFF, 0xFF, 0xFF}, inner)),
                bytes(concat(new int[] {0x30, inner.length + 1}, inner)),
                bytes(concat(new int[] {0x30, inner.length}, inner, new int[] {0x00})),
                bytes(concat(new int[] {0x3F, inner.length}, inner)),
                bytes(concat(new int[] {0x30, inner.length, 0x31, TBS.length}, TBS)),
                certificate(concat(new int[] {0x04}, Arrays.copyOfRange(TBS, 1, TBS.length))),
                certificate(Arrays.copyOf(TBS, TBS.length - 4)),
                certificate(concat(Arrays.copyOf(TBS, TBS.length - 4), new int[] {0x31, 0x02, 0x05, 0x00})),
                certificate(concat(Arrays.copyOf(TBS, TBS.length - 4), new int[] {0x30, 0x03, 0x05, 0x00})));
        for (byte[] input : refused) {
            assertThrows(
                    CertificateParsingException.class,
                    () -> Fingerprint.of(input),
                    HexFormat.of().formatHex(input));
        }
    }
}
