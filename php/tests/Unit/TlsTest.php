<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\Connection;
use Mnemic\ConnectionOptions;
use Mnemic\Exception\CertificateException;
use Mnemic\Exception\ConnectionFailedException;
use Mnemic\Exception\ValueException;
use Mnemic\Internal\Failures;
use Mnemic\Pool;
use Mnemic\PoolOptions;
use Mnemic\Tests\Support\Certificates;
use Mnemic\Tests\Support\Engine;
use Mnemic\Tests\Support\EngineWaiter;
use Mnemic\TlsOptions;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;

/**
 * TLS against the in-process engine with a test authority's certificates: a fingerprint, the SHA-256 of the
 * certificate's public key, replaces the chain and host-name checks, given in the options or the URL, and the two must
 * name the same key; authorities given in a file validate the chain, an address host is checked against the
 * certificate's addresses alone, a server name replaces the host, a client certificate serves mutual TLS, and a
 * certificate nobody vouches for is refused before anything is sent.
 */
final class TlsTest extends TestCase
{
    /** @var array<string, Engine> */
    private static array $engines = [];

    public static function tearDownAfterClass(): void
    {
        foreach (self::$engines as $engine) {
            $engine->close();
        }
        self::$engines = [];
        Certificates::remove();
    }

    private static function engine(string $certificate, bool $mutual = false): Engine
    {
        $certificates = Certificates::get();
        $key = $certificate . ($mutual ? ' mutual' : '');
        if (!isset(self::$engines[$key])) {
            $tls = ['local_cert' => $certificate, 'local_pk' => $certificates->serverKey, 'crypto_method' => \STREAM_CRYPTO_METHOD_TLSv1_2_SERVER | \STREAM_CRYPTO_METHOD_TLSv1_3_SERVER];
            $tls += $mutual ? ['verify_peer' => true, 'verify_peer_name' => false, 'cafile' => $certificates->authority] : ['verify_peer' => false];
            self::$engines[$key] = new Engine($tls);
        }
        self::$engines[$key]->reset();
        return self::$engines[$key];
    }

    /** A connection to the engine's `tcps://` URL, with `$query` after it. */
    private static function connect(Engine $engine, ?TlsOptions $tls, string $query = ''): Connection
    {
        return Connection::connect($engine->url('shop', true) . $query, new ConnectionOptions(tls: $tls, heartbeatInterval: 0, waiter: new EngineWaiter($engine)));
    }

    /** A fingerprint other than `$fingerprint`, its first digit changed. */
    private static function another(string $fingerprint): string
    {
        return ($fingerprint[0] === '0' ? '1' : '0') . substr($fingerprint, 1);
    }

    public function testACertificateIsTrustedByTheFingerprintOfItsPublicKeyWithoutAnAuthority(): void
    {
        $engine = self::engine(Certificates::get()->server);
        $connection = self::connect($engine, new TlsOptions(fingerprint: implode(':', str_split(strtoupper(Certificates::get()->serverFingerprint), 2))));
        self::assertSame(1, $connection->execute('INSERT')->affectedCount);
        $connection->close();
    }

    public function testTheHashOfTheWholeCertificateIsNoFingerprintAndIsRefused(): void
    {
        $engine = self::engine(Certificates::get()->server);
        try {
            self::connect($engine, new TlsOptions(fingerprint: Certificates::get()->serverCertificateHash));
            self::fail("The hash of the whole certificate was trusted as its public key's fingerprint.");
        } catch (CertificateException $error) {
            self::assertStringContainsString(strtoupper(Certificates::get()->serverFingerprint), $error->getMessage());
        }
        self::assertSame(0, $engine->connects);
    }

    public function testACertificateWhoseFingerprintIsAnotherIsRefusedBeforeThePasswordIsSent(): void
    {
        $engine = self::engine(Certificates::get()->server);
        try {
            self::connect($engine, new TlsOptions(fingerprint: str_repeat('ab', 32)));
            self::fail('A certificate of another fingerprint was trusted.');
        } catch (CertificateException $error) {
            self::assertStringContainsString('the connection trusts', $error->getMessage());
        }
        self::assertSame(0, $engine->connects);
    }

    public function testAFingerprintInTheUrlTrustsTheServer(): void
    {
        $fingerprint = Certificates::get()->serverFingerprint;
        $engine = self::engine(Certificates::get()->server);
        $connection = self::connect($engine, null, '?fingerprint=' . $fingerprint);
        self::assertSame(1, $connection->execute('INSERT')->affectedCount);
        $connection->close();
        try {
            self::connect($engine, null, '?fingerprint=' . self::another($fingerprint));
            self::fail("A certificate of another fingerprint than the URL's was trusted.");
        } catch (CertificateException $error) {
            self::assertStringContainsString('the connection trusts', $error->getMessage());
        }
        self::assertSame(1, $engine->connects);
    }

    public function testAFingerprintInTheUrlAndTheOptionsIsTrustedWhenBothNameTheSameKeyInAnySpelling(): void
    {
        $fingerprint = Certificates::get()->serverFingerprint;
        $engine = self::engine(Certificates::get()->server);
        $connection = self::connect($engine, new TlsOptions(fingerprint: implode(':', str_split(strtoupper($fingerprint), 2))), '?fingerprint=' . strtolower($fingerprint));
        self::assertSame(1, $connection->execute('INSERT')->affectedCount);
        $connection->close();
    }

    public function testAUrlFingerprintAppliesToOptionsThatGiveNoneAndKeepsTheirClientCertificate(): void
    {
        $certificates = Certificates::get();
        $engine = self::engine($certificates->server, true);
        $connection = self::connect($engine, new TlsOptions(certificate: $certificates->client, privateKey: $certificates->clientKey), '?fingerprint=' . $certificates->serverFingerprint);
        self::assertSame(1, $connection->execute('INSERT')->affectedCount);
        $connection->close();
    }

    /**
     * The options a URL's fingerprint is refused beside, and what the refusal says.
     *
     * @return array<string, array{TlsOptions, string}>
     */
    public static function refusedBesideAUrlFingerprint(): array
    {
        return [
            'a fingerprint that names another key' => [new TlsOptions(fingerprint: str_repeat('cd', 32)), 'different keys'],
            'a CA file' => [new TlsOptions(caFile: 'authority.pem'), 'authorities'],
            'a CA directory' => [new TlsOptions(caPath: 'authorities'), 'authorities'],
        ];
    }

    /**
     * The server at 127.0.0.1:1 accepts no connection, so a refusal that is no `ValueException` would show that a
     * socket was tried.
     */
    #[DataProvider('refusedBesideAUrlFingerprint')]
    public function testAUrlFingerprintBesideOptionsThatDecideOtherwiseIsRefusedBeforeASocketOpens(TlsOptions $tls, string $says): void
    {
        try {
            Connection::connect('tcps://app:secret@127.0.0.1:1/shop?fingerprint=' . str_repeat('ab', 32), new ConnectionOptions(tls: $tls, connectTimeout: 0.5));
            self::fail('The connection was opened.');
        } catch (ValueException $refused) {
            self::assertStringContainsString($says, $refused->getMessage());
        }
    }

    /**
     * Caught rather than expected: PHPUnit 13 deprecates expectExceptionMessage(), whose replacement PHPUnit 12 lacks, and
     * composer.json allows both.
     */
    public function testAPoolRefusesFingerprintsThatNameDifferentKeysBeforeItOpensAnything(): void
    {
        try {
            new Pool('tcps://app:secret@127.0.0.1:1/shop?fingerprint=' . str_repeat('ab', 32), new PoolOptions(new ConnectionOptions(tls: new TlsOptions(fingerprint: str_repeat('cd', 32)))));
            self::fail('The pool was made.');
        } catch (ValueException $refused) {
            self::assertStringContainsString('different keys', $refused->getMessage());
        }
    }

    public function testAnAuthorityFromAFileValidatesTheChainAndTheAddress(): void
    {
        $engine = self::engine(Certificates::get()->server);
        $connection = self::connect($engine, new TlsOptions(caFile: Certificates::get()->authority));
        self::assertSame(1, $connection->execute('INSERT')->affectedCount);
        $connection->close();
    }

    public function testACertificateThatNamesAnotherAddressIsRefused(): void
    {
        $engine = self::engine(Certificates::get()->elsewhere);
        try {
            self::connect($engine, new TlsOptions(caFile: Certificates::get()->authority));
            self::fail('A certificate for another address was trusted.');
        } catch (CertificateException $error) {
            self::assertStringContainsString('127.0.0.1', $error->getMessage());
        }
        self::assertSame(0, $engine->connects);
    }

    public function testAServerNameReplacesTheHostInTheCertificatesCheck(): void
    {
        $engine = self::engine(Certificates::get()->server);
        $connection = self::connect($engine, new TlsOptions(caFile: Certificates::get()->authority, serverName: 'localhost'));
        $connection->close();
        self::assertRefusedInTheHandshake($engine, new TlsOptions(caFile: Certificates::get()->authority, serverName: 'other.example'));
    }

    public function testACertificateNoTrustedAuthorityIssuedIsRefused(): void
    {
        self::assertRefusedInTheHandshake(self::engine(Certificates::get()->server), new TlsOptions());
    }

    /** What the platform refuses in the handshake is no `CertificateException`: the code generator asks its CA file next. */
    private static function assertRefusedInTheHandshake(Engine $engine, TlsOptions $tls): void
    {
        $connects = $engine->connects;
        try {
            self::connect($engine, $tls);
            self::fail('The certificate was trusted.');
        } catch (ConnectionFailedException $error) {
            self::assertSame(ConnectionFailedException::class, $error::class);
            self::assertTrue(Failures::untrusted($error), $error->getMessage());
        }
        self::assertSame($connects, $engine->connects, 'the password was sent');
    }

    public function testAClientCertificateServesMutualTls(): void
    {
        $certificates = Certificates::get();
        $engine = self::engine($certificates->server, true);
        $connection = self::connect($engine, new TlsOptions(fingerprint: $certificates->serverFingerprint, certificate: $certificates->client, privateKey: $certificates->clientKey));
        self::assertSame(1, $connection->execute('INSERT')->affectedCount);
        $connection->close();
        $this->expectException(ConnectionFailedException::class);
        self::connect($engine, new TlsOptions(fingerprint: $certificates->serverFingerprint));
    }

    public function testTlsOptionsAreRefusedOnAPlainUrlAndAFingerprintBesideAuthorities(): void
    {
        try {
            Connection::connect('tcp://app:secret@127.0.0.1:1/shop', new ConnectionOptions(tls: new TlsOptions(fingerprint: str_repeat('ab', 32))));
            self::fail('TLS options were taken for a tcp:// URL.');
        } catch (ValueException $error) {
            self::assertStringContainsString('tcp://', $error->getMessage());
        }
        $this->expectException(ValueException::class);
        new TlsOptions(fingerprint: str_repeat('ab', 32), caFile: 'authority.pem');
    }

    public function testAFingerprintIs64HexadecimalDigitsInEitherCaseWithAnOptionalColonBetweenTwoPairs(): void
    {
        $bytes = (string) hex2bin(str_repeat('ab', 32));
        $pairs = str_split(str_repeat('AB', 32), 2);
        foreach ([str_repeat('ab', 32), str_repeat('AB', 32), str_repeat('aB', 32), implode(':', $pairs), 'AB:AB' . str_repeat('AB', 28) . ':AB:AB'] as $fingerprint) {
            self::assertSame($bytes, TlsOptions::parseFingerprint($fingerprint), $fingerprint);
            self::assertSame($bytes, (new TlsOptions(fingerprint: $fingerprint))->fingerprintBytes, $fingerprint);
        }
    }

    /**
     * @return array<string, array{string}>
     */
    public static function refusedFingerprints(): array
    {
        $pairs = str_split(str_repeat('ab', 32), 2);
        return [
            'an empty one' => [''],
            '63 digits' => [str_repeat('a', 63)],
            '65 digits' => [str_repeat('a', 65)],
            '66 digits' => [str_repeat('a', 66)],
            'a digit that is not hexadecimal' => ['g' . str_repeat('a', 63)],
            'spaces between pairs' => [implode(' ', $pairs)],
            'a space before it' => [' ' . str_repeat('ab', 32)],
            'a colon before it' => [':' . implode(':', $pairs)],
            'a colon after it' => [implode(':', $pairs) . ':'],
            'two colons in a row' => ['ab::' . implode(':', \array_slice($pairs, 1))],
            'a colon inside a pair' => ['a:b' . str_repeat('ab', 31)],
            'a colon between every two digits' => [implode(':', str_split(str_repeat('ab', 32)))],
            'a dash between pairs' => [implode('-', $pairs)],
            'a line feed after it' => [str_repeat('ab', 32) . "\n"],
        ];
    }

    #[DataProvider('refusedFingerprints')]
    public function testAFingerprintOfAnyOtherFormIsRefused(string $fingerprint): void
    {
        try {
            new TlsOptions(fingerprint: $fingerprint);
            self::fail('The fingerprint was taken.');
        } catch (ValueException $error) {
            self::assertStringContainsString('64 hexadecimal digits', $error->getMessage());
        }
        $this->expectException(ValueException::class);
        TlsOptions::parseFingerprint($fingerprint);
    }
}
