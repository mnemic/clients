<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

use Mnemic\Exception\ValueException;
use Mnemic\Internal\CertificateFingerprint;
use Mnemic\Internal\HoldsSecret;

/**
 * How a `tcps://` connection trusts its server and proves itself: TLS 1.2 or 1.3 always, and by default the server's
 * certificate validated through its chain to an authority the operating system trusts, for the URL's host.
 *
 * A fingerprint, the SHA-256 of the server certificate's public key as the server's startup log prints it, replaces
 * the chain and host-name checks with two: the fingerprint of the certificate the server presents is the one given, and
 * the current time lies within the certificate's validity period. A URL's `?fingerprint=` gives it as well: options
 * without one take the URL's, and options whose fingerprint names another key, or that name authorities, are refused
 * beside it before a socket opens. Authorities in a PEM file or a directory replace the system's. A client certificate
 * and its key, PEM files, serve mutual TLS.
 *
 * @property-read ?string $passphrase the passphrase of the private key; no dump, export or serialization of the options
 *                                    shows it
 */
final readonly class TlsOptions
{
    use HoldsSecret;

    private const string SECRET = 'passphrase';

    /** The server certificate's fingerprint, the first where several are given. */
    public ?string $fingerprint;
    /** That fingerprint's 32 bytes, when one is given. */
    public ?string $fingerprintBytes;
    /** @var list<string> the 32 bytes of each fingerprint given; a server's certificate matches one of them */
    public array $trusted;

    /**
     * @param string|list<string>|null $fingerprint the server certificate's fingerprint, the SHA-256 of its
     *                                              `subjectPublicKeyInfo`: 64 hexadecimal digits in either case, with an
     *                                              optional `:` between two pairs; or, for several servers, a list of them,
     *                                              of which each server's certificate matches one
     */
    public function __construct(
        string|array|null $fingerprint = null,
        /** A PEM file of the authorities to trust in place of the system's. */
        public ?string $caFile = null,
        /** A directory of hashed PEM authorities to trust in place of the system's. */
        public ?string $caPath = null,
        /** A PEM file of the client certificate, and its key unless `$privateKey` names another, for mutual TLS. */
        public ?string $certificate = null,
        /** A PEM file of the client certificate's private key. */
        public ?string $privateKey = null,
        #[\SensitiveParameter]
        ?string $passphrase = null,
        /** The name to send and to verify the certificate for, in place of the URL's host. */
        public ?string $serverName = null,
    ) {
        $this->secret = self::hidden($passphrase);
        $fingerprints = $fingerprint === null ? [] : (array) $fingerprint;
        $this->fingerprint = $fingerprints[0] ?? null;
        $this->trusted = array_map(self::parseFingerprint(...), $fingerprints);
        $this->fingerprintBytes = $this->trusted[0] ?? null;
        if ($fingerprint === []) {
            throw new ValueException('A list of fingerprints names one at least; without any, authorities decide.');
        }
        if ($fingerprint !== null && ($caFile !== null || $caPath !== null)) {
            throw new ValueException('A fingerprint replaces the authorities, so it is given without a CA file or directory.');
        }
        if ($privateKey !== null && $certificate === null) {
            throw new ValueException('A private key is given with the client certificate it belongs to.');
        }
        foreach (['CA file' => $caFile, 'CA directory' => $caPath, 'client certificate' => $certificate, 'private key' => $privateKey, 'server name' => $serverName] as $what => $value) {
            if ($value === '') {
                throw new ValueException(\sprintf('The %s is not empty.', $what));
            }
        }
    }

    /**
     * The 32 bytes a certificate fingerprint names: 64 hexadecimal digits in either case, with an optional `:` between
     * two pairs, read as a URL's `fingerprint` parameter is read once percent-decoded; a space, a leading, trailing or
     * doubled `:` and a `:` inside a pair are refused.
     */
    public static function parseFingerprint(string $fingerprint): string
    {
        return CertificateFingerprint::parse($fingerprint)
            ?? throw new ValueException('A certificate fingerprint is 64 hexadecimal digits in either case, with an optional : between two pairs.');
    }

    /** @return array<string, mixed> */
    public function __debugInfo(): array
    {
        $fingerprints = array_map(CertificateFingerprint::canonical(...), $this->trusted);
        return ['fingerprint' => \count($fingerprints) > 1 ? $fingerprints : $this->fingerprint, 'caFile' => $this->caFile, 'caPath' => $this->caPath, 'certificate' => $this->certificate, 'privateKey' => $this->privateKey, 'serverName' => $this->serverName];
    }
}
