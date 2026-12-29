<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal;

use Mnemic\ConnectionOptions;
use Mnemic\ConnectionUrl;
use Mnemic\Exception\CertificateException;
use Mnemic\Exception\ConnectionFailedException;
use Mnemic\Exception\TimeoutException;
use Mnemic\TlsOptions;
use Mnemic\Transport\Waiter;

/**
 * One connection's stream: TCP to every address its host resolves to in turn, TLS 1.2 or 1.3 over it for `tcps://`,
 * and reads and writes that never block, which the connection waits for through its waiter.
 *
 * @internal
 */
final class Socket
{
    /**
     * The CA bundles of the Linux and BSD distributions, as Go's `crypto/x509` lists them, which a build of OpenSSL whose
     * own default locations hold no certificates trusts instead, so the default verifies the server everywhere.
     */
    private const array SYSTEM_BUNDLES = [
        '/etc/ssl/certs/ca-certificates.crt',
        '/etc/pki/tls/certs/ca-bundle.crt',
        '/etc/ssl/ca-bundle.pem',
        '/etc/pki/tls/cacert.pem',
        '/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem',
        '/etc/ssl/cert.pem',
        '/usr/local/etc/ssl/cert.pem',
        '/usr/local/share/certs/ca-root-nss.crt',
    ];

    /**
     * A test's observer of every read that returned bytes, null in use: the debug seam through which a test counts
     * the reads made where the client must make none, in a destructor or a generator's cleanup.
     *
     * @var ?\Closure(): void
     */
    public static ?\Closure $readObserver = null;

    /**
     * The addresses a host resolves to in place of the resolver's, which a test sets to race an address that never
     * answers, and restores; null for those of a PHP without ext-sockets.
     *
     * @var ?\Closure(string): ?list<string>
     */
    public static ?\Closure $resolveForTests = null;

    /**
     * The TLS streams this process inherited from the one it was forked from, which nothing uses any more. They are kept,
     * since PHP ends the TLS session of each stream it frees, which is its parent's.
     *
     * @var array<int, resource>
     */
    private static array $inherited = [];

    /** How long an attempt that has neither connected nor failed holds the next one back (RFC 8305, section 5). */
    private const ATTEMPT_DELAY = 0.25;

    /**
     * @param resource $stream
     */
    private function __construct(
        private mixed $stream,
        /** The server as a URL's authority writes it. */
        public readonly string $address,
        /** The process that opened it. */
        private readonly int $process,
        private readonly bool $secure,
    ) {}

    public function __destruct()
    {
        if ($this->isInherited()) {
            $this->close();
        }
    }

    /**
     * Open the TCP connection the URL names within the connect timeout, and run TLS over it within the handshake
     * timeout for `tcps://`, checking a fingerprint, from the options or the URL, the validity period and an IP address
     * host's certificate before anything is sent.
     *
     * @return \Generator<int, StreamWait, void, self>
     */
    public static function opening(ConnectionUrl $url, ConnectionOptions $options, OpenTerms $terms = new OpenTerms()): \Generator
    {
        $tls = TlsTrust::resolve($url, $terms->tls ?? $options->tls, $terms->fingerprint);
        if ($tls !== null && !\extension_loaded('openssl')) {
            throw new ConnectionFailedException('A tcps:// connection needs the openssl extension, which this PHP lacks.');
        }
        $waiter = $options->waiter;
        $context = stream_context_create([
            'socket' => ['tcp_nodelay' => true],
            'ssl' => $tls !== null ? self::sslOptions($url->host, $tls) : [],
        ]);
        $terms->check();
        $process = self::process();
        $stream = yield from self::connect($url->host, $url->port, $context, $waiter, $terms->until($waiter->now(), $options->connectTimeout, false), $terms);
        $socket = new self($stream, self::authority($url->host, $url->port), $process, $tls !== null);
        if ($tls !== null) {
            try {
                yield from $socket->handshake($url->host, $tls, $waiter, $terms->until($waiter->now(), $options->tlsHandshakeTimeout, false), $terms);
            } catch (\Throwable $error) {
                $socket->close();
                throw $error;
            }
        }
        return $socket;
    }

    /**
     * The addresses in the order they are tried (RFC 8305, section 4): the resolver's first address's family first,
     * then the families taking turns, each in the resolver's order.
     *
     * @param list<string> $addresses
     *
     * @return list<string>
     */
    public static function interleave(array $addresses): array
    {
        if (\count($addresses) < 2) {
            return $addresses;
        }
        $firstIsV6 = str_contains($addresses[0], ':');
        $first = [];
        $second = [];
        foreach ($addresses as $address) {
            if (str_contains($address, ':') === $firstIsV6) {
                $first[] = $address;
            } else {
                $second[] = $address;
            }
        }
        $ordered = [];
        for ($index = 0; $index < max(\count($first), \count($second)); $index++) {
            if ($index < \count($first)) {
                $ordered[] = $first[$index];
            }
            if ($index < \count($second)) {
                $ordered[] = $second[$index];
            }
        }
        return $ordered;
    }

    /** The server as a URL's authority writes it: `host:port`, an IPv6 address in brackets. */
    public static function authority(string $host, int $port): string
    {
        return (str_contains($host, ':') ? '[' . $host . ']' : $host) . ':' . $port;
    }

    /** Whether a URL's host is an IP address, which a certificate names among its addresses and TLS sends no name for. */
    public static function isAddress(string $host): bool
    {
        return ConnectionUrl::addressBytes($host) !== null;
    }

    /** @return resource */
    public function stream(): mixed
    {
        return $this->stream;
    }

    /**
     * What the stream holds now, without waiting: bytes, '' when nothing arrived, or null at the end of the stream.
     *
     * @throws \RuntimeException when the stream failed
     */
    public function read(): ?string
    {
        if (!\is_resource($this->stream)) {
            return null;
        }
        [$data, $message] = Io::call(fn(): string|false => fread($this->stream, 65_536));
        if ($data === false) {
            if (feof($this->stream)) {
                return null;
            }
            throw new \RuntimeException('Reading the connection failed' . ($message === null ? '.' : ': ' . $message));
        }
        if ($data === '') {
            return feof($this->stream) ? null : '';
        }
        if (self::$readObserver !== null) {
            (self::$readObserver)();
        }
        return $data;
    }

    /**
     * Write what the stream takes now, without waiting; the number of bytes it took.
     *
     * @throws \RuntimeException when the stream failed
     */
    public function write(string $data): int
    {
        if (!\is_resource($this->stream)) {
            throw new \RuntimeException('The connection is closed.');
        }
        [$written, $message] = Io::call(fn(): int|false => fwrite($this->stream, $data));
        if ($written === false || ($written === 0 && $message !== null && !self::wouldBlock($message))) {
            throw new \RuntimeException('Writing to the connection failed' . ($message === null ? '.' : ': ' . $message));
        }
        return $written;
    }

    /** Whether another process opened it, which this one was forked from and which goes on with it. */
    public function isInherited(): bool
    {
        return self::process() !== $this->process;
    }

    /** The number of this process, or 0 on a PHP whose settings disable the function that tells it. */
    private static function process(): int
    {
        return \function_exists('getmypid') ? (int) getmypid() : 0;
    }

    /** Close the stream, after a TLS close_notify on a TLS connection; one that another process opened stays open there. */
    public function close(): void
    {
        if ($this->secure && $this->isInherited()) {
            self::$inherited[get_resource_id($this->stream)] ??= $this->stream;
        } elseif (\is_resource($this->stream)) {
            Io::call(fn(): bool => fclose($this->stream));
        }
    }

    private static function wouldBlock(string $message): bool
    {
        return preg_match('/errno=(11|35|10035)\b|temporarily unavailable|would block/i', $message) === 1;
    }

    /**
     * @return array<string, mixed>
     */
    private static function sslOptions(string $host, TlsOptions $tls): array
    {
        $name = $tls->serverName ?? $host;
        $named = !self::isAddress($name);
        $ssl = [
            'crypto_method' => \STREAM_CRYPTO_METHOD_TLSv1_2_CLIENT | \STREAM_CRYPTO_METHOD_TLSv1_3_CLIENT,
            // RFC 6066 sends no server name for an address, which the certificate's addresses must hold instead.
            'SNI_enabled' => $named,
            'peer_name' => $name,
            'disable_compression' => true,
            'capture_peer_cert' => true,
        ];
        if ($tls->trusted !== []) {
            // The fingerprint replaces the chain and the host name; its own two checks run once the handshake is done.
            $ssl += ['verify_peer' => false, 'verify_peer_name' => false, 'allow_self_signed' => true];
        } else {
            // An address is checked against the certificate's addresses below, never its common name, which PHP's
            // own check falls back to.
            $ssl += ['verify_peer' => true, 'verify_peer_name' => $named, 'allow_self_signed' => false];
            if ($tls->caFile !== null) {
                $ssl['cafile'] = $tls->caFile;
            }
            if ($tls->caPath !== null) {
                $ssl['capath'] = $tls->caPath;
            }
            if ($tls->caFile === null && $tls->caPath === null) {
                $bundle = self::systemBundle();
                if ($bundle !== null) {
                    $ssl['cafile'] = $bundle;
                }
            }
        }
        if ($tls->certificate !== null) {
            $ssl['local_cert'] = $tls->certificate;
            if ($tls->privateKey !== null) {
                $ssl['local_pk'] = $tls->privateKey;
            }
            if ($tls->passphrase !== null) {
                $ssl['passphrase'] = $tls->passphrase;
            }
        }
        return $ssl;
    }

    /**
     * The system's CA bundle for a build whose OpenSSL finds none of its own, or null to keep the platform's
     * verification: on Windows PHP validates through the Windows certificate store, which checks revocation, and
     * elsewhere OpenSSL reads its default locations, `SSL_CERT_FILE`, `SSL_CERT_DIR` or `openssl.cafile` first.
     */
    private static function systemBundle(): ?string
    {
        if (\PHP_OS_FAMILY === 'Windows') {
            return null;
        }
        $locations = openssl_get_cert_locations();
        $configured = [
            getenv('SSL_CERT_FILE'),
            getenv('SSL_CERT_DIR'),
            \ini_get('openssl.cafile'),
            \ini_get('openssl.capath'),
        ];
        foreach ($configured as $value) {
            if (\is_string($value) && $value !== '') {
                return null;
            }
        }
        $file = $locations['default_cert_file'];
        $dir = $locations['default_cert_dir'];
        $hashed = $dir === '' ? false : glob($dir . '/*.0');
        if (($file !== '' && is_file($file)) || ($hashed !== false && $hashed !== [])) {
            return null;
        }
        foreach (self::SYSTEM_BUNDLES as $bundle) {
            if (is_file($bundle) && is_readable($bundle)) {
                return $bundle;
            }
        }
        return null;
    }

    /**
     * @param resource $context
     *
     * @return \Generator<int, StreamWait, void, resource>
     */
    private static function connect(string $host, int $port, mixed $context, Waiter $waiter, float $deadline, OpenTerms $terms): \Generator
    {
        $timeout = max(0.001, $deadline - $waiter->now());
        $addresses = self::addresses($host);
        $failures = [];
        if ($addresses === []) {
            throw new ConnectionFailedException(\sprintf('The host %s resolves to no address.', $host));
        }
        // The addresses race as RFC 8305 (Happy Eyeballs v2) has it: the families interleaved, the next attempt started
        // 250 milliseconds after the last or as soon as it fails, and the first to connect kept while the others close.
        $addresses = self::interleave($addresses);
        $count = \count($addresses);
        /** @var list<array{string, resource}> $pending */
        $pending = [];
        $next = 0;
        $nextStart = $waiter->now();
        try {
            while (($now = $waiter->now()) < $deadline) {
                if ($next < $count && ($pending === [] || $now >= $nextStart)) {
                    $address = $addresses[$next++];
                    $target = 'tcp://' . self::authority($address, $port);
                    [$stream, $message] = Io::call(static function () use ($target, $context): mixed {
                        $errorCode = 0;
                        $errorText = '';
                        return stream_socket_client($target, $errorCode, $errorText, 0, \STREAM_CLIENT_CONNECT | \STREAM_CLIENT_ASYNC_CONNECT, $context);
                    });
                    if (\is_resource($stream)) {
                        $pending[] = [$address, $stream];
                        $nextStart = $now + self::ATTEMPT_DELAY;
                    } else {
                        $failures[] = $address . ': ' . ($message ?? 'refused');
                        $nextStart = $now;
                    }
                    continue;
                }
                if ($pending === []) {
                    break;
                }
                // Every attempt under way is checked at once.
                foreach ($pending as $at => [$address, $stream]) {
                    $read = [];
                    $write = [$stream];
                    $except = [$stream];
                    [$ready] = Io::call(static fn(): int|false => stream_select($read, $write, $except, 0, 0));
                    if (!\is_int($ready) || $ready === 0) {
                        continue;
                    }
                    unset($pending[$at]);
                    $pending = array_values($pending);
                    if (stream_socket_get_name($stream, true) !== false) {
                        return self::prepare($stream);
                    }
                    Io::call(static fn(): bool => fclose($stream));
                    $failures[] = $address . ': refused';
                    $nextStart = $waiter->now();
                    continue 2;
                }
                yield new StreamWait(array_column($pending, 1), Waiter::WRITE, $next < $count ? min($deadline, $nextStart) : $deadline);
                $terms->check();
            }
        } finally {
            foreach ($pending as [, $stream]) {
                Io::call(static fn(): bool => fclose($stream));
            }
        }
        foreach ($pending as [$address]) {
            $failures[] = $address . ': no answer in time';
        }
        $timedOut = $waiter->now() >= $deadline;
        throw new ConnectionFailedException(
            \sprintf('The connection to %s failed: %s.', self::authority($host, $port), implode('; ', $failures !== [] ? $failures : ['no answer in time'])),
            0,
            $timedOut ? new TimeoutException(\sprintf('Opening the TCP connection took longer than %.3F s.', $timeout)) : null,
        );
    }

    /**
     * The addresses a host names, in the resolver's order: the host itself when it is an address, and otherwise every IPv6
     * and IPv4 address of the name through ext-sockets' `getaddrinfo`. Without that extension it is the name, whose first
     * address PHP's own connect takes, and then its IPv4 addresses, all that PHP itself lists.
     *
     * PHP resolves a name only by calls that block the process.
     *
     * @return list<string>
     */
    private static function addresses(string $host): array
    {
        $given = self::$resolveForTests === null ? null : (self::$resolveForTests)($host);
        if ($given !== null) {
            return $given;
        }
        if (self::isAddress($host)) {
            return [$host];
        }
        if (self::$resolveForTests !== null || !\function_exists('socket_addrinfo_lookup')) {
            [$listed] = Io::call(static fn(): array|false => gethostbynamel($host));
            return [$host, ...array_values(array_filter($listed === false ? [] : $listed, \is_string(...)))];
        }
        [$infos] = Io::call(static fn(): array|false => socket_addrinfo_lookup($host, null, ['ai_socktype' => \SOCK_STREAM]));
        if ($infos === false) {
            return [];
        }
        $addresses = [];
        foreach ($infos as $info) {
            $explained = socket_addrinfo_explain($info);
            $socketAddress = \is_array($explained['ai_addr'] ?? null) ? $explained['ai_addr'] : [];
            $address = $socketAddress['sin6_addr'] ?? $socketAddress['sin_addr'] ?? null;
            if (\is_string($address) && !\in_array($address, $addresses, true)) {
                $addresses[] = $address;
            }
        }
        return $addresses;
    }

    /**
     * @param resource $stream
     *
     * @return resource
     */
    private static function prepare(mixed $stream): mixed
    {
        stream_set_blocking($stream, false);
        // A timeout of zero keeps feof from waiting on a stream that has nothing to read yet.
        stream_set_timeout($stream, 0);
        stream_set_read_buffer($stream, 0);
        return $stream;
    }

    /** @return \Generator<int, StreamWait, void, void> */
    private function handshake(string $host, TlsOptions $tls, Waiter $waiter, float $deadline, OpenTerms $terms): \Generator
    {
        $timeout = max(0.001, $deadline - $waiter->now());
        $method = \STREAM_CRYPTO_METHOD_TLSv1_2_CLIENT | \STREAM_CRYPTO_METHOD_TLSv1_3_CLIENT;
        while (true) {
            if ($this->isInherited()) {
                throw new ConnectionFailedException('The connection to ' . $this->address . ' was being opened as this process was forked.');
            }
            [$done, $message] = Io::call(fn(): bool|int => stream_socket_enable_crypto($this->stream, true, $method));
            if ($done === true) {
                break;
            }
            if ($done === false) {
                throw new ConnectionFailedException('The TLS handshake with ' . $this->address . ' failed: ' . self::opensslMessage($message));
            }
            if ($waiter->now() >= $deadline) {
                throw new ConnectionFailedException(
                    'The TLS handshake with ' . $this->address . ' did not complete in time.',
                    0,
                    new TimeoutException(\sprintf('The TLS handshake took longer than %.3F s.', $timeout)),
                );
            }
            yield new StreamWait([$this->stream], Waiter::READ, $deadline);
            $terms->check();
        }
        $meta = stream_get_meta_data($this->stream);
        $protocol = $meta['crypto']['protocol'] ?? null;
        if ($protocol !== 'TLSv1.2' && $protocol !== 'TLSv1.3') {
            throw new ConnectionFailedException(\sprintf('The server negotiated %s; only TLS 1.2 and 1.3 are accepted.', \is_string($protocol) ? $protocol : 'an unknown protocol'));
        }
        $options = stream_context_get_options($this->stream);
        $certificate = \is_array($options['ssl'] ?? null) ? ($options['ssl']['peer_certificate'] ?? null) : null;
        if (!$certificate instanceof \OpenSSLCertificate) {
            throw new CertificateException('The server presented no certificate.');
        }
        if ($tls->trusted !== []) {
            self::checkFingerprint($certificate, $tls->trusted);
        } elseif (self::isAddress($tls->serverName ?? $host)) {
            self::checkAddress($certificate, $tls->serverName ?? $host);
        }
    }

    private static function opensslMessage(?string $message): string
    {
        $text = $message ?? 'the server refused it';
        return trim(preg_replace('/[\t\n\x0B\f\r ]+/', ' ', $text) ?? $text);
    }

    /**
     * The fingerprint's two checks: the certificate's fingerprint is one given, and now lies in its validity.
     *
     * @param list<string> $trusted
     */
    private static function checkFingerprint(\OpenSSLCertificate $certificate, array $trusted): void
    {
        $presented = CertificateFingerprint::ofCertificate($certificate);
        if ($presented === null) {
            throw new CertificateException('The server certificate is no X.509 certificate a fingerprint can be taken of.');
        }
        if (!\in_array($presented, $trusted, true)) {
            throw new CertificateException(\sprintf(
                "The server certificate's fingerprint is %s, not the %s the connection trusts.",
                CertificateFingerprint::canonical($presented),
                implode(' or the ', array_map(CertificateFingerprint::canonical(...), $trusted)),
            ));
        }
        self::checkValidity($certificate);
    }

    private static function checkValidity(\OpenSSLCertificate $certificate): void
    {
        $parsed = openssl_x509_parse($certificate);
        $from = \is_array($parsed) ? ($parsed['validFrom_time_t'] ?? null) : null;
        $to = \is_array($parsed) ? ($parsed['validTo_time_t'] ?? null) : null;
        if (!\is_int($from) || !\is_int($to)) {
            throw new CertificateException('The server certificate states no validity period.');
        }
        $now = time();
        if ($now < $from || $now > $to) {
            throw new CertificateException(\sprintf('The server certificate is valid from %s to %s, not now.', gmdate('Y-m-d\TH:i:s\Z', $from), gmdate('Y-m-d\TH:i:s\Z', $to)));
        }
    }

    /** A certificate for an address names it among its subject alternative names' addresses. */
    private static function checkAddress(\OpenSSLCertificate $certificate, string $address): void
    {
        $parsed = openssl_x509_parse($certificate);
        $extensions = \is_array($parsed) && \is_array($parsed['extensions'] ?? null) ? $parsed['extensions'] : [];
        $names = $extensions['subjectAltName'] ?? '';
        $wanted = ConnectionUrl::addressBytes($address);
        foreach (explode(',', \is_string($names) ? $names : '') as $entry) {
            $entry = trim($entry);
            if (str_starts_with($entry, 'IP Address:') && ConnectionUrl::addressBytes(trim(substr($entry, 11))) === $wanted) {
                return;
            }
        }
        throw new CertificateException(\sprintf('The server certificate names no address %s.', $address));
    }
}
