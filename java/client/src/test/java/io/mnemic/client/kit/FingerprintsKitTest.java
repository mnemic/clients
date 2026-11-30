// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.kit;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotEquals;

import io.mnemic.client.internal.transport.Fingerprint;
import io.mnemic.client.testing.Kit;
import java.util.Base64;
import java.util.List;
import java.util.Map;
import java.util.stream.Stream;
import org.junit.jupiter.api.Named;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.Arguments;
import org.junit.jupiter.params.provider.MethodSource;

/**
 * Every certificate of the kit's {@code fingerprints.json}: its fingerprint computed from the DER of its PEM, as a
 * connection computes it from the certificate a server presents. The certificates are read as bytes, never through the
 * JDK's {@code CertificateFactory}, which re-encodes a key it parsed and parses no curve given by explicit parameters.
 */
class FingerprintsKitTest {
    private static final List<Map<String, Object>> CERTIFICATES =
            Kit.objects(Kit.load("fingerprints.json"), "certificates");

    static Stream<Arguments> certificates() {
        return CERTIFICATES.stream().map(entry -> Arguments.of(Named.of(Kit.string(entry, "name"), entry)));
    }

    /** The DER a PEM certificate holds: the base64 between its {@code BEGIN} and {@code END} lines. */
    static byte[] der(String pem) {
        String body = pem.replace("-----BEGIN CERTIFICATE-----", "")
                .replace("-----END CERTIFICATE-----", "")
                .replaceAll("\\s", "");
        return Base64.getDecoder().decode(body);
    }

    private static String fingerprint(String name) throws Exception {
        for (Map<String, Object> entry : CERTIFICATES) {
            if (Kit.string(entry, "name").equals(name)) {
                return Fingerprint.text(Fingerprint.of(der(Kit.string(entry, "pem"))));
            }
        }
        throw new AssertionError("fingerprints.json holds no certificate " + name);
    }

    @ParameterizedTest
    @MethodSource("certificates")
    void computesTheCertificatesFingerprint(Map<String, Object> entry) throws Exception {
        byte[] certificate = der(Kit.string(entry, "pem"));
        assertEquals(Kit.string(entry, "fingerprint"), Fingerprint.text(Fingerprint.of(certificate)));
    }

    /**
     * The kit's pairs that tell a walk of the certificate's bytes from a hash of anything else: one key renewed into
     * two certificates shares a fingerprint, and an RSA key written without the NULL of its AlgorithmIdentifier has
     * another than the same key written with it, which a re-encoded key would hide.
     */
    @Test
    void aRenewalKeepsTheFingerprintAndTheKeysOwnEncodingDecidesIt() throws Exception {
        assertEquals(fingerprint("renewed-first"), fingerprint("renewed-second"));
        assertNotEquals(fingerprint("rsa-2048"), fingerprint("rsa-2048-without-null"));
    }
}
