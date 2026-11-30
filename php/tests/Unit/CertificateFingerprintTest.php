<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\Internal\CertificateFingerprint;
use Mnemic\Tests\Support\Kit;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;

/**
 * What the kit's `fingerprints.json` leaves out: bytes that are no DER certificate have no fingerprint, so the walk to
 * the `subjectPublicKeyInfo` fails closed rather than hashing what it found.
 */
final class CertificateFingerprintTest extends TestCase
{
    /** The DER of the kit's ECDSA P-256 certificate. */
    private static function certificate(): string
    {
        foreach (Kit::entries('fingerprints.json', 'certificates') as $entry) {
            if ($entry['name'] === 'ecdsa-p256') {
                return (string) base64_decode((string) preg_replace('/-----[A-Z ]+-----|[\t\n\x0B\f\r ]+/', '', Kit::string($entry['pem'])), true);
            }
        }
        throw new \RuntimeException('The kit holds no ecdsa-p256 certificate.');
    }

    /**
     * @return array<string, array{string}>
     */
    public static function notCertificates(): array
    {
        $der = self::certificate();
        return [
            'no bytes' => [''],
            'a byte after the certificate' => [$der . "\x00"],
            'the certificate cut short' => [substr($der, 0, -1)],
            'a SET in place of the SEQUENCE' => ["\x31" . substr($der, 1)],
            'an INTEGER alone' => ["\x02\x01\x00"],
            'a length in the long form below 128' => ["\x30\x81\x03\x02\x01\x00"],
            'an indefinite length' => ["\x30\x80\x02\x01\x00\x00\x00"],
            'a tbsCertificate that is no SEQUENCE' => ["\x30\x05\x02\x03\x01\x02\x03"],
            'a tbsCertificate of a serial number alone' => ["\x30\x05\x30\x03\x02\x01\x01"],
            'a tbsCertificate whose subjectPublicKeyInfo is no SEQUENCE' => ["\x30\x12\x30\x10\x02\x01\x01\x30\x00\x30\x00\x30\x00\x30\x00\x02\x03\x01\x02\x03"],
        ];
    }

    #[DataProvider('notCertificates')]
    public function testBytesThatAreNoCertificateHaveNoFingerprint(string $der): void
    {
        self::assertNull(CertificateFingerprint::compute($der));
    }

    public function testTheFingerprintHashesTheSubjectPublicKeyInfoAsTheCertificateWritesIt(): void
    {
        $spki = "\x30\x03\x02\x01\x07";
        $der = "\x30\x17\x30\x15\xA0\x03\x02\x01\x02\x02\x01\x01\x30\x00\x30\x00\x30\x00\x30\x00" . $spki;
        self::assertSame(hash('sha256', $spki, true), CertificateFingerprint::compute($der));
        self::assertSame(hash('sha256', $spki, true), CertificateFingerprint::compute("\x30\x12\x30\x10\x02\x01\x01\x30\x00\x30\x00\x30\x00\x30\x00" . $spki), 'a version 1 certificate, which has no [0] version');
    }
}
