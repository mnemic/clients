<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Kit;

use Mnemic\Internal\CertificateFingerprint;
use Mnemic\Tests\Support\Kit;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;

/**
 * Every certificate of the kit's `fingerprints.json`, its fingerprint computed from the DER of its PEM, as the walk of
 * the certificate's own bytes takes it, and from the certificate as OpenSSL holds it, as the client takes the one a
 * server presents.
 */
final class FingerprintsKitTest extends TestCase
{
    /**
     * @return array<string, array{array<string, mixed>}>
     */
    public static function certificates(): array
    {
        return Kit::cases('fingerprints.json', 'certificates');
    }

    /**
     * @param array<string, mixed> $entry
     */
    #[DataProvider('certificates')]
    public function testTheFingerprintIsTheHashOfTheSubjectPublicKeyInfoTheCertificateHolds(array $entry): void
    {
        $pem = Kit::string($entry['pem']);
        $der = base64_decode((string) preg_replace('/-----[A-Z ]+-----|[\t\n\x0B\f\r ]+/', '', $pem), true);
        self::assertIsString($der);
        self::assertSame($entry['fingerprint'], strtoupper(bin2hex(CertificateFingerprint::compute($der) ?? '')), 'from the DER');
        $certificate = openssl_x509_read($pem);
        self::assertInstanceOf(\OpenSSLCertificate::class, $certificate);
        self::assertSame($entry['fingerprint'], strtoupper(bin2hex(CertificateFingerprint::ofCertificate($certificate) ?? '')), 'as OpenSSL holds it');
    }
}
