// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import io.mnemic.client.internal.transport.Fingerprint;
import io.mnemic.client.internal.transport.Tls;
import java.security.KeyStore;
import java.security.cert.X509Certificate;
import java.util.Arrays;
import java.util.Collection;
import java.util.List;
import java.util.Objects;
import java.util.Optional;
import org.jspecify.annotations.Nullable;

/**
 * How a {@code tcps://} connection trusts its server and, for mutual TLS, presents itself. TLS is 1.2 or 1.3 only.
 *
 * <p>By default the server's chain and host name are validated against the Java platform's trust store (the JDK's
 * {@code cacerts}, or the one {@code javax.net.ssl.trustStore} names), as for any TLS service. A server that runs its own
 * certificate is trusted by its {@linkplain Builder#fingerprint(String) fingerprint}, the SHA-256 of the
 * certificate's public key as its {@code subjectPublicKeyInfo} bytes hold it, which the server's startup log prints and
 * its renewals keep; it replaces the chain and host-name checks, and a certificate outside its validity period is
 * refused all the same. A connection URL's {@code ?fingerprint=} names it too, and a fingerprint given both there and
 * here must name the same bytes, or the connection is refused before a socket opens; so is a URL's fingerprint beside
 * a trust store or authorities, which it would replace.
 *
 * <p>Revocation is checked online by default, by OCSP where a certificate names a responder and, only where OCSP gives
 * no answer, by the CRLs its distribution points name, fetched over HTTP then: a certificate validated through its
 * chain is refused when its revocation is definitive or cannot be determined, and one trusted by its fingerprint, when
 * the server presents the chain above it, only when its revocation is definitive.
 * {@link Builder#checkRevocation(boolean)} turns the check off.
 */
public final class TlsOptions {
    private static final TlsOptions PLATFORM = new Builder().build();

    private final byte @Nullable [] fingerprint;
    private final @Nullable KeyStore trustStore;
    private final List<X509Certificate> trustedCertificates;
    private final @Nullable KeyStore keyStore;
    private final char @Nullable [] keyPassword;
    private final boolean checkRevocation;

    private TlsOptions(Builder builder) {
        this.fingerprint = builder.fingerprint;
        this.trustStore = builder.trustStore;
        this.trustedCertificates = List.copyOf(builder.trustedCertificates);
        this.keyStore = builder.keyStore;
        this.keyPassword = builder.keyPassword;
        this.checkRevocation = builder.checkRevocation;
    }

    /** Whether the server certificate's revocation is checked online; {@code true} by default. */
    public boolean checksRevocation() {
        return checkRevocation;
    }

    /** Validation against the platform's trust store, without a client certificate. */
    public static TlsOptions platform() {
        return PLATFORM;
    }

    /** Options to build. */
    public static Builder builder() {
        return new Builder();
    }

    /** The fingerprint of the server's certificate, the SHA-256 of its {@code subjectPublicKeyInfo}: 32 bytes. */
    public Optional<byte[]> fingerprint() {
        return Optional.ofNullable(fingerprint).map(byte[]::clone);
    }

    /** The trust store that replaces the platform's. */
    public Optional<KeyStore> trustStore() {
        return Optional.ofNullable(trustStore);
    }

    /** The certificate authorities that replace the platform's trust store. */
    public List<X509Certificate> trustedCertificates() {
        return trustedCertificates;
    }

    /** The key store holding the client certificate and its key, for mutual TLS. */
    public Optional<KeyStore> keyStore() {
        return Optional.ofNullable(keyStore);
    }

    /** The password of the client key, for mutual TLS. */
    public char @Nullable [] keyPassword() {
        return keyPassword == null ? null : keyPassword.clone();
    }

    /** Builds {@link TlsOptions}. */
    public static final class Builder {
        private byte @Nullable [] fingerprint;
        private @Nullable KeyStore trustStore;
        private List<X509Certificate> trustedCertificates = List.of();
        private @Nullable KeyStore keyStore;
        private char @Nullable [] keyPassword;
        private boolean checkRevocation = true;

        private Builder() {}

        /**
         * Whether the server certificate's revocation is checked online, as it is by default; {@code false} checks
         * none, for a network that reaches no OCSP responder or CRL.
         */
        public Builder checkRevocation(boolean check) {
            this.checkRevocation = check;
            return this;
        }

        /**
         * Trusts exactly the server certificate with this fingerprint: the SHA-256 of the DER bytes of its
         * {@code subjectPublicKeyInfo}, as the server's startup log prints it after {@code certificate fingerprint}, 64
         * hexadecimal digits in either case with an optional {@code :} between two pairs. It replaces the chain and
         * host-name checks, and the server's renewals of its certificate over the same key keep it.
         *
         * @throws IllegalArgumentException for text of another form, a space included, before any connection opens
         */
        public Builder fingerprint(String fingerprint) {
            byte[] parsed = Fingerprint.parse(fingerprint);
            if (parsed == null) {
                throw new IllegalArgumentException(Fingerprint.MALFORMED);
            }
            this.fingerprint = parsed;
            return this;
        }

        /** Validates the server's chain against this trust store instead of the platform's. */
        public Builder trustStore(KeyStore store) {
            this.trustStore = Objects.requireNonNull(store, "store");
            return this;
        }

        /** Validates the server's chain against these certificate authorities instead of the platform's. */
        public Builder trustCertificates(Collection<? extends X509Certificate> authorities) {
            this.trustedCertificates = List.copyOf(authorities);
            return this;
        }

        /**
         * Presents the client certificate a key store holds, for a server that asks for one (mutual TLS).
         *
         * @param store a key store, such as a PKCS #12 file loaded with {@link KeyStore#getInstance(String)}
         * @param password the key's password
         */
        public Builder clientCertificate(KeyStore store, char[] password) {
            this.keyStore = Objects.requireNonNull(store, "store");
            this.keyPassword = password.clone();
            return this;
        }

        /**
         * The options.
         *
         * @throws IllegalArgumentException for a fingerprint together with a trust store or authorities, which it
         *     replaces
         */
        public TlsOptions build() {
            if (Tls.contradiction(null, fingerprint, trustStore != null || !trustedCertificates.isEmpty()) != null) {
                throw new IllegalArgumentException(
                        "A fingerprint replaces the trust store and the authorities; name one way to trust the server.");
            }
            if (trustStore != null && !trustedCertificates.isEmpty()) {
                throw new IllegalArgumentException("Name a trust store or certificate authorities, not both.");
            }
            return new TlsOptions(this);
        }
    }

    @Override
    public String toString() {
        return "TlsOptions[fingerprint=" + (fingerprint == null ? "none" : Fingerprint.text(fingerprint))
                + ", trustStore=" + (trustStore != null) + ", authorities=" + trustedCertificates.size()
                + ", clientCertificate=" + (keyStore != null) + ", checkRevocation=" + checkRevocation + "]";
    }

    @Override
    public boolean equals(Object other) {
        return other instanceof TlsOptions that
                && Arrays.equals(fingerprint, that.fingerprint)
                && Objects.equals(trustStore, that.trustStore)
                && trustedCertificates.equals(that.trustedCertificates)
                && Objects.equals(keyStore, that.keyStore)
                && Arrays.equals(keyPassword, that.keyPassword)
                && checkRevocation == that.checkRevocation;
    }

    @Override
    public int hashCode() {
        return Objects.hash(Arrays.hashCode(fingerprint), trustStore, trustedCertificates, keyStore, checkRevocation);
    }
}
