<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal;

/**
 * A server certificate's fingerprint, the one way the client names the key a TLS server presents: the SHA-256 of the
 * DER bytes of the certificate's `tbsCertificate.subjectPublicKeyInfo` exactly as the certificate encodes them, the SPKI
 * fingerprint of C. Evans, C. Palmer and R. Sleevi, RFC 7469, 2015, section 2.4 (see the PHP client decision's
 * References). It names the key rather than one certificate, so a renewal that reissues the key keeps it, and only a
 * new key changes it.
 *
 * The bytes are cut out of the certificate by walking its DER (RFC 5280, section 4.1), never by re-encoding the key, as
 * `openssl_pkey_get_details` would, which may write it otherwise: an RSA AlgorithmIdentifier without its NULL, or a
 * curve given by explicit parameters, hashes as the certificate writes it. Its text, which the server logs, `TlsOptions`
 * takes and a URL's `fingerprint` parameter carries, is 64 hexadecimal digits in either case with an optional `:`
 * between two pairs; its canonical text is the 64 digits in upper case.
 *
 * @internal
 */
final class CertificateFingerprint
{
    private const int INTEGER = 0x02;
    private const int SEQUENCE = 0x30;
    /** `tbsCertificate`'s optional `[0] EXPLICIT` version. */
    private const int VERSION = 0xA0;
    /** The text grammar: 32 pairs of hexadecimal digits, an optional `:` between two of them, and nothing else. */
    private const string TEXT = '/\A[0-9A-Fa-f]{2}(?::?[0-9A-Fa-f]{2}){31}\z/';

    private function __construct() {}

    /**
     * The fingerprint of a certificate OpenSSL holds, such as the one a server presented, taken from the DER that
     * OpenSSL exports it as, or null when that is no certificate whose `subjectPublicKeyInfo` can be found.
     */
    public static function ofCertificate(\OpenSSLCertificate $certificate): ?string
    {
        $pem = '';
        if (!openssl_x509_export($certificate, $pem) || !\is_string($pem)) {
            return null;
        }
        $der = base64_decode((string) preg_replace('/-----[A-Z ]+-----|[\t\n\x0B\f\r ]+/', '', $pem), true);
        return \is_string($der) ? self::compute($der) : null;
    }

    /** The fingerprint of a DER certificate, or null for bytes that are not one DER certificate of X.509's shape. */
    public static function compute(string $der): ?string
    {
        $subjectPublicKeyInfo = self::subjectPublicKeyInfo($der);
        return $subjectPublicKeyInfo === null ? null : hash('sha256', $subjectPublicKeyInfo, true);
    }

    /**
     * The DER bytes of a certificate's `subjectPublicKeyInfo` as the certificate encodes them: the element of
     * `tbsCertificate` after its optional `[0]` version, its serial number, its signature algorithm, its issuer, its
     * validity and its subject. Null for anything that is not one DER certificate of that shape, trailing bytes, a length
     * DER does not write and an indefinite length included.
     */
    public static function subjectPublicKeyInfo(string $der): ?string
    {
        $end = \strlen($der);
        $certificate = self::element($der, 0, $end);
        if ($certificate === null || $certificate[0] !== self::SEQUENCE || $certificate[2] !== $end) {
            return null;
        }
        $tbs = self::element($der, $certificate[1], $certificate[2]);
        if ($tbs === null || $tbs[0] !== self::SEQUENCE) {
            return null;
        }
        [, $position, $limit] = $tbs;
        $element = self::element($der, $position, $limit);
        if ($element !== null && $element[0] === self::VERSION) {
            $position = $element[2];
            $element = self::element($der, $position, $limit);
        }
        if ($element === null || $element[0] !== self::INTEGER) {
            return null;
        }
        $position = $element[2];
        // The signature algorithm, the issuer, the validity and the subject, then the subjectPublicKeyInfo.
        for ($index = 0; $index < 5; $index++) {
            $element = self::element($der, $position, $limit);
            if ($element === null || $element[0] !== self::SEQUENCE) {
                return null;
            }
            if ($index === 4) {
                return substr($der, $position, $element[2] - $position);
            }
            $position = $element[2];
        }
        return null;
    }

    /**
     * The 32 bytes a fingerprint's text names: 64 hexadecimal digits in either case with an optional `:` between two
     * pairs. Null for any other text, an empty one, a space, a leading, trailing or doubled `:` and a `:` inside a pair
     * included.
     */
    public static function parse(string $text): ?string
    {
        if (preg_match(self::TEXT, $text) !== 1) {
            return null;
        }
        return (string) hex2bin(str_replace(':', '', $text));
    }

    /** A fingerprint's canonical text: its 64 hexadecimal digits in upper case. */
    public static function canonical(string $fingerprint): string
    {
        return strtoupper(bin2hex($fingerprint));
    }

    /**
     * The DER element at `$offset`, which must end by `$end`: its tag, where its contents begin and where it ends; null
     * for a tag of the high-tag-number form, which no element read here has, an indefinite length, a length in more
     * bytes than it needs, and one past `$end`.
     *
     * @return ?array{int, int, int}
     */
    private static function element(string $der, int $offset, int $end): ?array
    {
        if ($offset + 2 > $end) {
            return null;
        }
        $tag = \ord($der[$offset]);
        $first = \ord($der[$offset + 1]);
        $contents = $offset + 2;
        if (($tag & 0x1F) === 0x1F) {
            return null;
        }
        if ($first < 0x80) {
            $length = $first;
        } else {
            $count = $first & 0x7F;
            if ($count === 0 || $count > 4 || $contents + $count > $end || \ord($der[$contents]) === 0) {
                return null;
            }
            $length = 0;
            for ($index = 0; $index < $count; $index++) {
                $length = ($length << 8) | \ord($der[$contents + $index]);
            }
            $contents += $count;
            if ($length < 0x80) {
                return null;
            }
        }
        if ($length > $end - $contents) {
            return null;
        }
        return [$tag, $contents, $contents + $length];
    }
}
