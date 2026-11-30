// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.transport;

import java.io.IOException;
import java.io.InputStream;
import java.net.HttpURLConnection;
import java.net.URI;
import java.net.URLConnection;
import java.security.GeneralSecurityException;
import java.security.InvalidAlgorithmParameterException;
import java.security.Provider;
import java.security.cert.CRL;
import java.security.cert.CRLSelector;
import java.security.cert.CertPath;
import java.security.cert.CertPathBuilder;
import java.security.cert.CertPathValidator;
import java.security.cert.CertPathValidatorException;
import java.security.cert.CertSelector;
import java.security.cert.CertStore;
import java.security.cert.CertStoreSpi;
import java.security.cert.Certificate;
import java.security.cert.CertificateException;
import java.security.cert.CertificateFactory;
import java.security.cert.CollectionCertStoreParameters;
import java.security.cert.PKIXBuilderParameters;
import java.security.cert.PKIXParameters;
import java.security.cert.PKIXRevocationChecker;
import java.security.cert.TrustAnchor;
import java.security.cert.X509CRL;
import java.security.cert.X509CRLSelector;
import java.security.cert.X509CertSelector;
import java.security.cert.X509Certificate;
import java.time.Duration;
import java.time.Instant;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collection;
import java.util.EnumSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.ConcurrentHashMap;
import org.jspecify.annotations.Nullable;

/**
 * A certificate chain's revocation, checked online as the connection page's {@code Revocation} rule says, by the JDK's
 * PKIX revocation checker: OCSP where a certificate names a responder and, only where OCSP gives no answer, the CRLs
 * its distribution points name. The checker reads those first from {@link #ON_DEMAND}, which fetches the lists of the
 * certificate being checked over HTTP only when the checker asks for them, within the client's bounds, and keeps each
 * until its next update; the checker fetches from the distribution points itself, within the JDK's bounds, only where
 * that store gave it no list that covers the certificate. A chain validated through its trust anchors is refused when a
 * certificate's revocation is definitive or cannot be determined; one trusted by its fingerprint only when it is
 * definitive.
 */
final class Revocation {
    private Revocation() {}

    /** How long fetching one CRL may take to connect, and then to read. */
    private static final Duration FETCH = Duration.ofSeconds(5);

    /** The largest CRL the client fetches. */
    private static final int MOST_BYTES = 16 * 1024 * 1024;

    /** CRLs fetched, by their URL, until their next update. */
    private static final Map<String, X509CRL> FETCHED = new ConcurrentHashMap<>();

    /**
     * The CRLs of the certificate the revocation checker is checking, fetched when it asks, which it does only once it
     * falls back from OCSP to CRLs. Its provider is registered nowhere, so nothing but the client's own validations
     * sees it.
     */
    private static final CertStore ON_DEMAND = onDemand();

    /**
     * Checks the revocation of every certificate of a chain below its anchor.
     *
     * @param chain the chain, the leaf first
     * @param anchors where the chain ends
     * @param definitiveOnly whether only a definitive revocation refuses the chain, as for a certificate trusted by its
     *     fingerprint
     * @throws CertificateException when the chain is refused
     */
    static void check(X509Certificate[] chain, Set<TrustAnchor> anchors, boolean definitiveOnly)
            throws CertificateException {
        CertStore presented;
        CertPath path;
        try {
            presented = CertStore.getInstance("Collection", new CollectionCertStoreParameters(Arrays.asList(chain)));
            // The path from the leaf to an anchor, built without revocation, which the validator then checks.
            X509CertSelector target = new X509CertSelector();
            target.setCertificate(chain[0]);
            PKIXBuilderParameters building = new PKIXBuilderParameters(anchors, target);
            building.addCertStore(presented);
            building.setRevocationEnabled(false);
            path = CertPathBuilder.getInstance("PKIX").build(building).getCertPath();
        } catch (GeneralSecurityException unbuilt) {
            throw new CertificateException("The server's certificate chain leads to no trusted authority.", unbuilt);
        }
        try {
            CertPathValidator validator = CertPathValidator.getInstance("PKIX");
            PKIXRevocationChecker checker = (PKIXRevocationChecker) validator.getRevocationChecker();
            // No option: OCSP first, the CRLs where it gives no answer, and a status neither determines fails.
            checker.setOptions(EnumSet.noneOf(PKIXRevocationChecker.Option.class));
            PKIXParameters validating = new PKIXParameters(anchors);
            validating.addCertStore(presented);
            validating.addCertStore(ON_DEMAND);
            validating.setRevocationEnabled(true);
            validating.addCertPathChecker(checker);
            validator.validate(path, validating);
        } catch (CertPathValidatorException refused) {
            boolean revoked = refused.getReason() == CertPathValidatorException.BasicReason.REVOKED;
            if (definitiveOnly && !revoked) {
                // A certificate trusted by its fingerprint stays trusted when its revocation cannot be determined.
                return;
            }
            throw new CertificateException(
                    (revoked
                                    ? "The server's certificate is revoked: "
                                    : "The server's certificate's revocation cannot be determined: ")
                            + refused.getMessage(),
                    refused);
        } catch (GeneralSecurityException failure) {
            throw new CertificateException("The server's certificate's revocation could not be checked.", failure);
        }
    }

    /**
     * The CRLs a selector matches among those of the distribution points of the certificate it names as the one being
     * checked, as the revocation checker names it; none for a selector that names no certificate.
     */
    private static List<X509CRL> crlsOf(@Nullable CRLSelector selector) {
        if (!(selector instanceof X509CRLSelector x509)) {
            return List.of();
        }
        X509Certificate checking = x509.getCertificateChecking();
        if (checking == null) {
            return List.of();
        }
        List<X509CRL> crls = new ArrayList<>();
        for (String url : distributionPoints(checking)) {
            X509CRL crl = fetched(url);
            if (crl != null && x509.match(crl)) {
                crls.add(crl);
            }
        }
        return crls;
    }

    private static CertStore onDemand() {
        try {
            return new FetchingStore(new FetchingSpi());
        } catch (InvalidAlgorithmParameterException impossible) {
            // A CertStoreSpi refuses only parameters it does not take, and this one takes none.
            throw new IllegalStateException(impossible);
        }
    }

    /** The store of the CRLs {@link #crlsOf} fetches, holding no certificate. */
    private static final class FetchingStore extends CertStore {
        FetchingStore(FetchingSpi spi) {
            super(spi, new Origin(), "MnemicDistributionPoints", null);
        }
    }

    /** What {@link FetchingStore} answers. */
    private static final class FetchingSpi extends CertStoreSpi {
        FetchingSpi() throws InvalidAlgorithmParameterException {
            super(null);
        }

        @Override
        public Collection<? extends Certificate> engineGetCertificates(@Nullable CertSelector selector) {
            return List.of();
        }

        @Override
        public Collection<? extends CRL> engineGetCRLs(@Nullable CRLSelector selector) {
            return crlsOf(selector);
        }
    }

    /**
     * The provider {@link FetchingStore} names, which a {@link CertStore} needs, registered nowhere: the JDK's
     * providers are shared by every user of its cryptography in the process.
     */
    private static final class Origin extends Provider {
        private static final long serialVersionUID = 1L;

        Origin() {
            super("MnemicRevocation", "1", "The Mnemic client's CRLs, fetched when its revocation checks ask for them");
        }
    }

    /** A CRL from its URL, fetched once until its next update; {@code null} when it cannot be fetched or read. */
    private static @Nullable X509CRL fetched(String url) {
        X509CRL cached = FETCHED.get(url);
        Instant now = Instant.now();
        if (cached != null
                && cached.getNextUpdate() != null
                && cached.getNextUpdate().toInstant().isAfter(now)) {
            return cached;
        }
        try {
            URLConnection connection = URI.create(url).toURL().openConnection();
            connection.setConnectTimeout((int) FETCH.toMillis());
            connection.setReadTimeout((int) FETCH.toMillis());
            if (connection instanceof HttpURLConnection http && http.getResponseCode() != 200) {
                return null;
            }
            byte[] body;
            try (InputStream in = connection.getInputStream()) {
                body = in.readNBytes(MOST_BYTES + 1);
            }
            if (body.length > MOST_BYTES) {
                return null;
            }
            CRL crl = CertificateFactory.getInstance("X.509").generateCRL(new java.io.ByteArrayInputStream(body));
            if (crl instanceof X509CRL x509) {
                if (x509.getNextUpdate() != null) {
                    FETCHED.put(url, x509);
                }
                return x509;
            }
            return null;
        } catch (IOException | GeneralSecurityException | IllegalArgumentException unavailable) {
            return null;
        }
    }

    /**
     * The HTTP URLs of a certificate's CRL distribution points, from the DER of its extension 2.5.29.31: each point's
     * full name's uniform resource identifiers.
     */
    static List<String> distributionPoints(X509Certificate certificate) {
        byte[] extension = certificate.getExtensionValue("2.5.29.31");
        List<String> urls = new ArrayList<>();
        if (extension == null) {
            return urls;
        }
        try {
            Der outer = new Der(extension, 0, extension.length);
            Der.Element octets = outer.next(0x04);
            Der points = new Der(extension, octets.start, octets.end);
            Der.Element sequence = points.next(0x30);
            Der each = new Der(extension, sequence.start, sequence.end);
            while (each.more()) {
                Der.Element point = each.next(0x30);
                Der fields = new Der(extension, point.start, point.end);
                while (fields.more()) {
                    Der.Element field = fields.next(-1);
                    if (field.tag != 0xA0) {
                        continue;
                    }
                    Der name = new Der(extension, field.start, field.end);
                    while (name.more()) {
                        Der.Element choice = name.next(-1);
                        if (choice.tag != 0xA0) {
                            continue;
                        }
                        Der generals = new Der(extension, choice.start, choice.end);
                        while (generals.more()) {
                            Der.Element general = generals.next(-1);
                            if (general.tag == 0x86) {
                                String url = new String(
                                        extension,
                                        general.start,
                                        general.end - general.start,
                                        java.nio.charset.StandardCharsets.US_ASCII);
                                if (url.startsWith("http://") || url.startsWith("https://")) {
                                    urls.add(url);
                                }
                            }
                        }
                    }
                }
            }
        } catch (IllegalArgumentException malformed) {
            return List.of();
        }
        return urls;
    }

    /** A reader of DER elements between two offsets: each tag, and its content's place. */
    private static final class Der {
        record Element(int tag, int start, int end) {}

        private final byte[] data;
        private int at;
        private final int end;

        Der(byte[] data, int start, int end) {
            this.data = data;
            this.at = start;
            this.end = end;
        }

        boolean more() {
            return at < end;
        }

        Element next(int expected) {
            if (at + 2 > end) {
                throw new IllegalArgumentException("A DER element is cut short.");
            }
            int tag = data[at++] & 0xFF;
            if (expected >= 0 && tag != expected) {
                throw new IllegalArgumentException("A DER element has another tag.");
            }
            int length = data[at++] & 0xFF;
            if (length >= 0x80) {
                int count = length & 0x7F;
                if (count == 0 || count > 3 || at + count > end) {
                    throw new IllegalArgumentException("A DER length is malformed.");
                }
                length = 0;
                for (int index = 0; index < count; index++) {
                    length = (length << 8) | (data[at++] & 0xFF);
                }
            }
            if (at + length > end) {
                throw new IllegalArgumentException("A DER element runs past its parent.");
            }
            Element element = new Element(tag, at, at + length);
            at += length;
            return element;
        }
    }
}
