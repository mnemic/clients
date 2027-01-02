<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\ConnectionOptions;
use Mnemic\ConnectionUrl;
use Mnemic\Internal\Socket;
use Mnemic\Internal\StreamWait;
use Mnemic\Transport\SelectWaiter;
use PHPUnit\Framework\TestCase;

/**
 * A name's addresses are raced, as RFC 8305 has it: the families interleaved, and the next attempt started 250
 * milliseconds after the last, so an address that never answers holds the next one back for a moment only, never for
 * the connect timeout, and the attempt it left is closed.
 */
final class AddressRacingTest extends TestCase
{
    /** TEST-NET-1 (RFC 5737): routed, and answered by no host, so a connect to it waits for its timeout. */
    private const SILENT = '192.0.2.1';

    protected function tearDown(): void
    {
        Socket::$resolveForTests = null;
    }

    public function testAnAddressThatNeverAnswersHoldsTheNextOneBackForAMomentOnly(): void
    {
        $errorCode = 0;
        $errorText = '';
        $listener = stream_socket_server('tcp://127.0.0.1:0', $errorCode, $errorText);
        self::assertIsResource($listener, (string) $errorText);
        $name = stream_socket_get_name($listener, false);
        self::assertIsString($name);
        $colon = strrpos($name, ':');
        self::assertIsInt($colon);
        $port = (int) substr($name, $colon + 1);
        Socket::$resolveForTests = static fn(string $host): array => [self::SILENT, '127.0.0.1'];

        $started = microtime(true);
        $socket = StreamWait::run(Socket::opening(ConnectionUrl::parse('tcp://app:secret@db.example:' . $port . '/shop'), new ConnectionOptions(connectTimeout: 5.0)), new SelectWaiter(), null);
        $took = microtime(true) - $started;
        $socket->close();
        fclose($listener);

        self::assertLessThan(2.0, $took, \sprintf('the answering address waited %.2F s', $took));
    }

    public function testANameWithoutTheSocketsExtensionIsTriedAtItsFirstAddressAndAtEachIpv4One(): void
    {
        $listener = stream_socket_server('tcp://127.0.0.1:0');
        self::assertIsResource($listener);
        $name = (string) stream_socket_get_name($listener, false);
        $port = (int) substr($name, (int) strrpos($name, ':') + 1);
        Socket::$resolveForTests = static fn(string $host): ?array => null;

        $steps = Socket::opening(ConnectionUrl::parse('tcp://app:secret@localhost:' . $port . '/shop'), new ConnectionOptions(connectTimeout: 5.0));
        $socket = StreamWait::run($steps, new SelectWaiter(), null);
        self::assertSame('localhost:' . $port, $socket->address);
        $socket->close();
        fclose($listener);
    }

    public function testTheFamiliesAreInterleavedInTheFirstFamilysOrder(): void
    {
        self::assertSame(['::1', '127.0.0.1', 'fe80::1', '127.0.0.2'], Socket::interleave(['::1', 'fe80::1', '127.0.0.1', '127.0.0.2']));
        self::assertSame(['127.0.0.1', '::1', '127.0.0.2'], Socket::interleave(['127.0.0.1', '127.0.0.2', '::1']));
    }
}
