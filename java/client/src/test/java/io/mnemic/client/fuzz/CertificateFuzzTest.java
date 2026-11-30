// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.fuzz;

import io.mnemic.client.internal.transport.Fingerprint;
import io.mnemic.client.testing.Kit;
import java.security.cert.CertificateParsingException;
import java.util.Arrays;
import java.util.Base64;
import java.util.List;
import net.jqwik.api.Arbitraries;
import net.jqwik.api.Arbitrary;
import net.jqwik.api.Combinators;
import net.jqwik.api.ForAll;
import net.jqwik.api.Property;
import net.jqwik.api.Provide;
import net.jqwik.api.constraints.Size;

/**
 * The certificate walk a fingerprint is computed by, fed random bytes and the kit's certificates mutated, flipped, cut
 * and extended: each either yields a fingerprint or is refused as a {@link CertificateParsingException}, and throws
 * nothing else, since a server's certificate is untrusted input.
 */
class CertificateFuzzTest {
    private static final List<byte[]> CERTIFICATES = Kit.objects(Kit.load("fingerprints.json"), "certificates").stream()
            .map(entry -> Base64.getMimeDecoder()
                    .decode(Kit.string(entry, "pem")
                            .replace("-----BEGIN CERTIFICATE-----", "")
                            .replace("-----END CERTIFICATE-----", "")))
            .toList();

    private static void refusesOnlyAsUnparsable(byte[] certificate) {
        try {
            Fingerprint.of(certificate);
        } catch (CertificateParsingException refused) {
            // Refused as an untrusted certificate must be.
        }
    }

    @Provide
    Arbitrary<byte[]> mutatedCertificates() {
        Arbitrary<List<int[]>> edits = Combinators.combine(
                        Arbitraries.integers().between(0, 3),
                        Arbitraries.integers().between(0, 4096),
                        Arbitraries.integers().between(0, 255))
                .as((kind, position, value) -> new int[] {kind, position, value})
                .list()
                .ofMinSize(1)
                .ofMaxSize(4);
        return Combinators.combine(Arbitraries.of(CERTIFICATES), edits).as((input, list) -> {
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

    @Property
    void aMutatedKitCertificateYieldsAFingerprintOrIsRefused(@ForAll("mutatedCertificates") byte[] certificate) {
        refusesOnlyAsUnparsable(certificate);
    }

    @Property
    void randomBytesYieldAFingerprintOrAreRefused(@ForAll @Size(max = 400) byte[] certificate) {
        refusesOnlyAsUnparsable(certificate);
    }
}
