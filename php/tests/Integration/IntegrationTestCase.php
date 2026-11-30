<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Integration;

use Mnemic\Connection;
use Mnemic\ConnectionOptions;
use Mnemic\ConnectionUrl;
use Mnemic\TlsOptions;
use PHPUnit\Framework\TestCase;

/**
 * A test against the running servers the environment names, which fails, never skips, when a variable is missing:
 * `MNEMIC_TEST_URL`, a plaintext server's `tcp://` URL whose user may create and drop databases, `MNEMIC_TEST_TLS_URL`
 * and `MNEMIC_TEST_TLS_FINGERPRINT`, a TLS server's URL and its certificate's fingerprint, as its startup log prints
 * it. Each test creates the databases it uses under names unique to its run and drops them when it ends.
 */
abstract class IntegrationTestCase extends TestCase
{
    /** @var list<string> */
    private array $databases = [];
    /** @var list<Connection> */
    private array $opened = [];

    protected function tearDown(): void
    {
        foreach ($this->opened as $connection) {
            $connection->close();
        }
        $this->opened = [];
        if ($this->databases !== []) {
            $server = Connection::connect(self::url(''), new ConnectionOptions(heartbeatInterval: 0));
            foreach ($this->databases as $database) {
                try {
                    $server->execute('DROP DATABASE [' . $database . ']');
                } catch (\Throwable) {
                    // A database the test dropped itself is gone already.
                }
            }
            $server->close();
            $this->databases = [];
        }
    }

    protected static function environment(string $name): string
    {
        $value = getenv($name);
        if (!\is_string($value) || trim($value) === '') {
            throw new \RuntimeException(\sprintf('%s is not set: the integration tests need a running Mnemic server (see php/AGENTS.md).', $name));
        }
        return trim($value);
    }

    /** The plaintext server's URL, bound to `$database`, empty for a server-level connection. */
    protected static function url(string $database): ConnectionUrl
    {
        return self::bound(ConnectionUrl::parse(self::environment('MNEMIC_TEST_URL')), $database);
    }

    protected static function tlsUrl(string $database = ''): ConnectionUrl
    {
        return self::bound(ConnectionUrl::parse(self::environment('MNEMIC_TEST_TLS_URL')), $database);
    }

    /** The TLS server's certificate fingerprint, `MNEMIC_TEST_TLS_FINGERPRINT`, as its 64 digits in upper case. */
    protected static function fingerprint(): string
    {
        return strtoupper(bin2hex(TlsOptions::parseFingerprint(self::environment('MNEMIC_TEST_TLS_FINGERPRINT'))));
    }

    /** The certificate the TLS server presents, read without verifying it. */
    protected static function tlsCertificate(): \OpenSSLCertificate
    {
        $url = self::tlsUrl();
        $context = stream_context_create(['ssl' => ['verify_peer' => false, 'verify_peer_name' => false, 'capture_peer_cert' => true]]);
        $stream = stream_socket_client('tls://' . $url->host . ':' . $url->port, $errorCode, $errorText, 10, \STREAM_CLIENT_CONNECT, $context);
        self::assertIsResource($stream, (string) $errorText);
        $options = stream_context_get_options($stream);
        fclose($stream);
        $certificate = \is_array($options['ssl'] ?? null) ? ($options['ssl']['peer_certificate'] ?? null) : null;
        self::assertInstanceOf(\OpenSSLCertificate::class, $certificate);
        return $certificate;
    }

    protected static function unique(string $prefix): string
    {
        return $prefix . '_' . bin2hex(random_bytes(6));
    }

    /** A fresh database on the plaintext server, dropped when the test ends. */
    protected function database(string $prefix): string
    {
        $name = self::unique($prefix);
        $server = Connection::connect(self::url(''), new ConnectionOptions(heartbeatInterval: 0));
        $server->execute('CREATE DATABASE [' . $name . ']');
        $server->close();
        $this->databases[] = $name;
        return $name;
    }

    protected function connect(string $database = '', ?ConnectionOptions $options = null): Connection
    {
        $connection = Connection::connect(self::url($database), $options ?? new ConnectionOptions());
        $this->opened[] = $connection;
        return $connection;
    }

    /**
     * A database with the statements run on it, and a connection to it.
     *
     * @param list<string> $statements
     */
    protected function prepared(string $prefix, array $statements, ?ConnectionOptions $options = null): Connection
    {
        $connection = $this->connect($this->database($prefix), $options);
        foreach ($statements as $statement) {
            $connection->execute($statement);
        }
        return $connection;
    }

    private static function bound(ConnectionUrl $url, string $database): ConnectionUrl
    {
        return new ConnectionUrl($url->tls, $url->host, $url->port, $url->user, $url->password, $database, $url->fingerprint);
    }
}
