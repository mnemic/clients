// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.transport;

import io.mnemic.client.TlsOptions;
import java.io.IOException;
import java.io.InterruptedIOException;
import java.net.Socket;
import java.net.SocketTimeoutException;
import java.security.GeneralSecurityException;
import java.security.KeyStore;
import java.security.cert.CertificateException;
import java.security.cert.TrustAnchor;
import java.security.cert.X509Certificate;
import java.util.Arrays;
import java.util.HashSet;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Optional;
import java.util.Set;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CompletionException;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.TimeoutException;
import javax.net.ssl.KeyManager;
import javax.net.ssl.KeyManagerFactory;
import javax.net.ssl.SNIHostName;
import javax.net.ssl.SSLContext;
import javax.net.ssl.SSLEngine;
import javax.net.ssl.SSLParameters;
import javax.net.ssl.SSLSocket;
import javax.net.ssl.TrustManager;
import javax.net.ssl.TrustManagerFactory;
import javax.net.ssl.X509ExtendedTrustManager;
import org.jspecify.annotations.Nullable;

/**
 * TLS 1.2 and 1.3 over a connected socket, validated by the platform, a trust store, authorities or a certificate
 * fingerprint.
 */
public final class Tls {
    private static final String[] PROTOCOLS = {"TLSv1.3", "TLSv1.2"};

    private Tls() {}

    /**
     * How a {@code tcps://} connection trusts its server: the context its handshake runs, and whether it trusts the
     * server by a fingerprint, which replaces the host-name check as it replaces the chain's.
     *
     * @param context the context of the handshake
     * @param byFingerprint whether the context trusts the server by its fingerprint alone
     */
    public record Trust(SSLContext context, boolean byFingerprint) {}

    /** How the ways a {@code tcps://} connection is given to trust its server contradict each other. */
    public enum Contradiction {
        /**
         * A fingerprint, the URL's or the options', beside a trust store or authorities, which it would replace: each
         * would decide alone which certificate to trust.
         */
        BESIDE_AUTHORITIES,
        /** The URL's fingerprint and the options' name different keys. */
        ANOTHER_KEY
    }

    /**
     * The combination rule of the conventions, which {@link TlsOptions}, {@link #fingerprints(ConnectionUrl, TlsOptions)}
     * and the code generator each refuse by in their own words: a fingerprint, the URL's or the options', beside a trust
     * store or authorities contradicts them, and then two fingerprints that name different bytes, whatever their
     * spelling, contradict each other. A fingerprint alone, the same one in both, and authorities alone do not.
     *
     * @param url the connection URL, or {@code null} for options given without one
     * @param option the options' fingerprint, or {@code null} for none
     * @param authorities whether the options name a trust store or authorities
     * @return the contradiction, or {@code null} for none
     */
    public static @Nullable Contradiction contradiction(
            @Nullable ConnectionUrl url, byte @Nullable [] option, boolean authorities) {
        return contradictionOf(url, option == null ? List.of() : List.of(Fingerprint.text(option)), authorities);
    }

    /**
     * The same rule for a client of several servers, whose URL and options may each name several fingerprints: the same
     * ones, in any order, do not contradict each other.
     *
     * @param options the canonical texts of the options' fingerprints
     */
    public static @Nullable Contradiction contradictionOf(
            @Nullable ConnectionUrl url, List<String> options, boolean authorities) {
        List<String> named = url == null ? List.of() : url.fingerprints();
        if (authorities && !(named.isEmpty() && options.isEmpty())) {
            return Contradiction.BESIDE_AUTHORITIES;
        }
        if (!named.isEmpty() && !options.isEmpty() && !new HashSet<>(named).equals(new HashSet<>(options))) {
            return Contradiction.ANOTHER_KEY;
        }
        return null;
    }

    /**
     * The fingerprints a {@code tcps://} connection to a URL trusts its server by, one of which the server's must be, or
     * none when it trusts an authority: the URL's, the options', or those both name, whatever their spelling, decided by
     * {@link #contradictionOf(ConnectionUrl, List, boolean)} before any socket opens.
     *
     * @throws IllegalArgumentException when the URL's fingerprint and the options' name different bytes, or the URL's
     *     stands beside a trust store or authorities of the options: each would decide alone which certificate to
     *     trust
     */
    public static List<String> fingerprints(ConnectionUrl url, TlsOptions options) {
        List<String> option = options.fingerprints();
        boolean authorities = options.trustStore().isPresent()
                || !options.trustedCertificates().isEmpty();
        Contradiction contradiction = contradictionOf(url, option, authorities);
        if (contradiction != null) {
            throw new IllegalArgumentException(
                    switch (contradiction) {
                        case BESIDE_AUTHORITIES ->
                            "The connection URL's fingerprint replaces the trust store and the"
                                    + " authorities its TlsOptions name; give one way to trust the server.";
                        case ANOTHER_KEY ->
                            "The connection URL's fingerprint and the fingerprint of its TlsOptions"
                                    + " name different keys; give the fingerprint once, or the same one in both.";
                    });
        }
        return url.fingerprints().isEmpty() ? option : url.fingerprints();
    }

    /**
     * How a {@code tcps://} connection to a URL with a set of options trusts its server: by the fingerprints
     * {@link #fingerprints(ConnectionUrl, TlsOptions)} finds, or else by the server's chain and host name.
     *
     * @param told the fingerprint another server of the group told for this one, trusted beside the application's own and
     *     never without them; none
     * @throws IllegalArgumentException when the URL's fingerprint and the options contradict each other
     * @throws GeneralSecurityException when a key or trust store cannot be used
     */
    public static Trust trust(ConnectionUrl url, TlsOptions options, @Nullable String told)
            throws GeneralSecurityException {
        Set<String> fingerprints = new LinkedHashSet<>(fingerprints(url, options));
        if (told != null && !fingerprints.isEmpty()) {
            fingerprints.add(told);
        }
        KeyManager[] keys = null;
        Optional<KeyStore> keyStore = options.keyStore();
        if (keyStore.isPresent()) {
            KeyManagerFactory factory = KeyManagerFactory.getInstance(KeyManagerFactory.getDefaultAlgorithm());
            factory.init(keyStore.get(), options.keyPassword());
            keys = factory.getKeyManagers();
        }
        TrustManager[] trust;
        if (!fingerprints.isEmpty()) {
            trust = new TrustManager[] {new FingerprintTrustManager(fingerprints, options.checksRevocation())};
        } else {
            KeyStore store = options.trustStore().orElse(null);
            if (store == null && !options.trustedCertificates().isEmpty()) {
                store = KeyStore.getInstance(KeyStore.getDefaultType());
                try {
                    store.load(null, null);
                } catch (IOException impossible) {
                    throw new GeneralSecurityException(impossible);
                }
                List<X509Certificate> authorities = options.trustedCertificates();
                for (int index = 0; index < authorities.size(); index++) {
                    store.setCertificateEntry("authority-" + index, authorities.get(index));
                }
            }
            // No store is the platform's: cacerts, or the one javax.net.ssl.trustStore names.
            TrustManagerFactory factory = TrustManagerFactory.getInstance(TrustManagerFactory.getDefaultAlgorithm());
            factory.init(store);
            X509ExtendedTrustManager chain = null;
            for (TrustManager each : factory.getTrustManagers()) {
                if (each instanceof X509ExtendedTrustManager extended) {
                    chain = extended;
                }
            }
            if (chain == null) {
                throw new GeneralSecurityException("The platform offers no X.509 trust manager.");
            }
            trust = new TrustManager[] {options.checksRevocation() ? new RevocationTrustManager(chain) : chain};
        }
        SSLContext context = SSLContext.getInstance("TLS");
        context.init(keys, trust, null);
        return new Trust(context, !fingerprints.isEmpty());
    }

    /**
     * Runs the TLS handshake over a connected socket before a deadline, sending the host as the server name when it is
     * a name, and checking the host name against the certificate unless a fingerprint replaces that check.
     *
     * <p>The deadline bounds the whole handshake, the certificate's revocation check and every fetch it makes included,
     * not each read. The handshake runs on a virtual thread of its own, which the caller waits for. When the deadline
     * passes first or the caller is interrupted, the caller closes the TCP socket, which ends the handshake's own reads
     * and writes on any thread, and interrupts the handshake's thread, which ends a revocation fetch it waits for, since
     * an interrupt closes the socket a virtual thread waits on (JEP 444); the thread then ends on its own, at once, or,
     * in a name lookup of a responder's host, which no interrupt stops, when the lookup returns, and its outcome is
     * dropped. The handshake's end and the caller's giving up race to complete one future, so a handshake that ends as
     * the deadline passes is either handed to the caller or closed, never both.
     *
     * @param deadline the {@link System#nanoTime()} by which the handshake has ended
     * @throws SocketTimeoutException when the deadline passes before the handshake ends
     * @throws InterruptedIOException when the calling thread is interrupted before the handshake ends, which keeps its
     *     interrupt
     * @throws IOException when the handshake fails or the server is not trusted
     */
    public static SSLSocket handshake(Socket plain, ConnectionUrl url, Trust trust, long deadline) throws IOException {
        SSLSocket socket =
                (SSLSocket) trust.context().getSocketFactory().createSocket(plain, url.host(), url.port(), true);
        SSLParameters parameters = socket.getSSLParameters();
        parameters.setProtocols(PROTOCOLS);
        if (isAddress(url.host())) {
            // A host that is an IP address is sent as no server name (RFC 6066 section 3); the certificate's addresses
            // are checked against it instead.
            parameters.setServerNames(List.of());
        } else {
            // JSSE sends a name without a dot, such as localhost, as no server name on its own; the URL's host is sent.
            try {
                parameters.setServerNames(List.of(new SNIHostName(url.host())));
            } catch (IllegalArgumentException notAHostName) {
                parameters.setServerNames(List.of());
            }
        }
        parameters.setEndpointIdentificationAlgorithm(trust.byFingerprint() ? null : "HTTPS");
        socket.setSSLParameters(parameters);
        CompletableFuture<SSLSocket> handshaken = new CompletableFuture<>();
        Thread handshaking = Thread.ofVirtual()
                .name("mnemic-handshake-" + url.authority())
                .start(() -> {
                    try {
                        socket.startHandshake();
                        handshaken.complete(socket);
                    } catch (IOException | RuntimeException | Error failure) {
                        handshaken.completeExceptionally(failure);
                    }
                });
        try {
            return handshaken.get(Math.max(0, deadline - System.nanoTime()), TimeUnit.NANOSECONDS);
        } catch (TimeoutException late) {
            if (abandon(handshaken, plain, handshaking)) {
                SocketTimeoutException timedOut =
                        new SocketTimeoutException("The handshake timeout passed before the TLS handshake ended.");
                timedOut.initCause(late);
                throw timedOut;
            }
        } catch (InterruptedException interruption) {
            Thread.currentThread().interrupt();
            if (abandon(handshaken, plain, handshaking)) {
                InterruptedIOException interrupted = new InterruptedIOException("The TLS handshake was interrupted.");
                interrupted.initCause(interruption);
                throw interrupted;
            }
        } catch (ExecutionException failed) {
            throw thrown(failed.getCause());
        }
        // The handshake ended as its caller gave up waiting for it, so its outcome stands.
        try {
            return handshaken.join();
        } catch (CompletionException failed) {
            throw thrown(failed.getCause());
        }
    }

    /**
     * Gives up a handshake its caller stopped waiting for, unless it ended first: closes the TCP socket under it and
     * interrupts the thread that runs it.
     *
     * @return whether the handshake was given up; {@code false} when it had ended and its outcome stands
     */
    private static boolean abandon(CompletableFuture<SSLSocket> handshaken, Socket plain, Thread handshaking) {
        if (!handshaken.cancel(false)) {
            return false;
        }
        Sockets.closeQuietly(plain);
        handshaking.interrupt();
        return true;
    }

    /** A failure a handshake's thread ended with, as itself: returned when it is an {@link IOException}, else thrown. */
    private static IOException thrown(@Nullable Throwable failure) {
        if (failure instanceof IOException io) {
            return io;
        }
        if (failure instanceof RuntimeException runtime) {
            throw runtime;
        }
        if (failure instanceof Error error) {
            throw error;
        }
        return new IOException("The TLS handshake failed.", failure);
    }

    /** Whether a URL's host is an IP address, IPv6 as the brackets held it or IPv4 in dotted decimal. */
    static boolean isAddress(String host) {
        if (host.indexOf(':') >= 0) {
            return true;
        }
        String[] parts = host.split("\\.", -1);
        if (parts.length != 4) {
            return false;
        }
        for (String part : parts) {
            if (part.isEmpty()
                    || part.length() > 3
                    || !part.chars().allMatch(c -> c >= '0' && c <= '9')
                    || Integer.parseInt(part) > 255) {
                return false;
            }
        }
        return true;
    }

    /**
     * Validates the server's chain and host name as the platform's trust manager does, then checks the chain's
     * revocation online, refusing it when a revocation is definitive or cannot be determined.
     */
    static final class RevocationTrustManager extends X509ExtendedTrustManager {
        private final X509ExtendedTrustManager chain;
        private final Set<TrustAnchor> anchors;

        RevocationTrustManager(X509ExtendedTrustManager chain) throws GeneralSecurityException {
            this.chain = chain;
            Set<TrustAnchor> found = new HashSet<>();
            for (X509Certificate issuer : chain.getAcceptedIssuers()) {
                found.add(new TrustAnchor(issuer, null));
            }
            if (found.isEmpty()) {
                throw new GeneralSecurityException("The trust store holds no certificate authority.");
            }
            this.anchors = Set.copyOf(found);
        }

        private void revocation(X509Certificate[] presented) throws CertificateException {
            for (TrustAnchor anchor : anchors) {
                if (anchor.getTrustedCert().equals(presented[0])) {
                    // A certificate trusted as its own authority has nothing above it to revoke it.
                    return;
                }
            }
            Revocation.check(presented, anchors, false);
        }

        @Override
        public void checkServerTrusted(X509Certificate[] presented, String authType, Socket socket)
                throws CertificateException {
            chain.checkServerTrusted(presented, authType, socket);
            revocation(presented);
        }

        @Override
        public void checkServerTrusted(X509Certificate[] presented, String authType, SSLEngine engine)
                throws CertificateException {
            chain.checkServerTrusted(presented, authType, engine);
            revocation(presented);
        }

        @Override
        public void checkServerTrusted(X509Certificate[] presented, String authType) throws CertificateException {
            chain.checkServerTrusted(presented, authType);
            revocation(presented);
        }

        @Override
        public void checkClientTrusted(X509Certificate[] presented, String authType, Socket socket)
                throws CertificateException {
            throw new CertificateException("A client trusts no client certificate.");
        }

        @Override
        public void checkClientTrusted(X509Certificate[] presented, String authType, SSLEngine engine)
                throws CertificateException {
            throw new CertificateException("A client trusts no client certificate.");
        }

        @Override
        public void checkClientTrusted(X509Certificate[] presented, String authType) throws CertificateException {
            throw new CertificateException("A client trusts no client certificate.");
        }

        @Override
        public X509Certificate[] getAcceptedIssuers() {
            return chain.getAcceptedIssuers();
        }
    }

    /**
     * Trusts exactly the leaf certificate with the fingerprint given, the SHA-256 of the {@code subjectPublicKeyInfo}
     * bytes its own DER encoding holds ({@link Fingerprint}), within its validity period; it replaces the chain and
     * host-name checks, so it extends {@link X509ExtendedTrustManager} for JSSE to apply no others.
     */
    static final class FingerprintTrustManager extends X509ExtendedTrustManager {
        private final Set<String> fingerprints;
        private final boolean checkRevocation;

        FingerprintTrustManager(Set<String> fingerprints, boolean checkRevocation) {
            this.fingerprints = fingerprints;
            this.checkRevocation = checkRevocation;
        }

        private void check(X509Certificate @Nullable [] chain) throws CertificateException {
            if (chain == null || chain.length == 0) {
                throw new CertificateException("The server presented no certificate.");
            }
            X509Certificate leaf = chain[0];
            String actual = Fingerprint.text(Fingerprint.of(leaf.getEncoded()));
            if (!fingerprints.contains(actual)) {
                throw new CertificateException("The server's certificate has the fingerprint " + actual
                        + ", not the trusted " + String.join(" or ", fingerprints) + ".");
            }
            leaf.checkValidity();
            if (checkRevocation && chain.length >= 2) {
                // The chain the server presents above the certificate its fingerprint names is where a revocation can
                // come from; only a definitive one refuses it.
                Revocation.check(
                        Arrays.copyOf(chain, chain.length - 1),
                        Set.of(new TrustAnchor(chain[chain.length - 1], null)),
                        true);
            }
        }

        @Override
        public void checkServerTrusted(X509Certificate[] chain, String authType, Socket socket)
                throws CertificateException {
            check(chain);
        }

        @Override
        public void checkServerTrusted(X509Certificate[] chain, String authType, SSLEngine engine)
                throws CertificateException {
            check(chain);
        }

        @Override
        public void checkServerTrusted(X509Certificate[] chain, String authType) throws CertificateException {
            check(chain);
        }

        @Override
        public void checkClientTrusted(X509Certificate[] chain, String authType, Socket socket)
                throws CertificateException {
            throw new CertificateException("A client trusts no client certificate.");
        }

        @Override
        public void checkClientTrusted(X509Certificate[] chain, String authType, SSLEngine engine)
                throws CertificateException {
            throw new CertificateException("A client trusts no client certificate.");
        }

        @Override
        public void checkClientTrusted(X509Certificate[] chain, String authType) throws CertificateException {
            throw new CertificateException("A client trusts no client certificate.");
        }

        @Override
        public X509Certificate[] getAcceptedIssuers() {
            return new X509Certificate[0];
        }
    }
}
