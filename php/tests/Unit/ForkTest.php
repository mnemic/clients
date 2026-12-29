<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\Connection;
use Mnemic\ConnectionOptions;
use Mnemic\Exception\ConnectionClosedException;
use Mnemic\Pool;
use Mnemic\PoolOptions;
use Mnemic\Tests\Support\Certificates;
use Mnemic\TlsOptions;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\Attributes\RequiresPhpExtension;
use PHPUnit\Framework\TestCase;

/**
 * A process that forks: its child has a copy of every connection, over the same sockets. The child leaves them to its parent,
 * says nothing on them and opens its own. The server is a process of its own (tests/Support/group-server.php).
 */
#[RequiresPhpExtension('pcntl')]
final class ForkTest extends TestCase
{
    /** @var ?array{resource, array<int, resource>} the server's process, and its pipes */
    private ?array $server = null;

    protected function tearDown(): void
    {
        if ($this->server !== null) {
            [$process, $pipes] = $this->server;
            array_map(fclose(...), $pipes);
            proc_terminate($process, \SIGKILL);
            proc_close($process);
            $this->server = null;
        }
    }

    /** @return iterable<string, array{bool, bool}> */
    public static function servers(): iterable
    {
        yield 'one server' => [false, false];
        yield 'one server, with TLS' => [true, false];
        yield 'a server group' => [false, true];
        yield 'a server group, with TLS' => [true, true];
    }

    #[DataProvider('servers')]
    public function testAChildUsesThePoolOverConnectionsOfItsOwn(bool $tls, bool $group): void
    {
        $pool = new Pool($this->url($tls, $group), new PoolOptions(self::options($tls)));
        $pool->execute('WORK');
        self::assertSame(1, $this->open());
        self::assertSame('done, done, 2 open', $this->inAChild(function () use ($pool): string {
            $pool->execute('WORK');
            $pool->batch(['INSERT 1', 'INSERT 2']);
            return 'done, done, ' . $this->open() . ' open';
        }));
        $pool->execute('WORK');
        self::assertSame(1, $this->open(), 'the parent goes on with the connection it had');
        $pool->close();
        self::assertSame(0, $this->open());
    }

    #[DataProvider('servers')]
    public function testAChildSaysNothingOnWhatItInherited(bool $tls, bool $group): void
    {
        $url = $this->url($tls, $group);
        $connection = Connection::connect($url, self::options($tls));
        $held = Connection::connect($url, self::options($tls));
        $transaction = $held->begin();
        $pool = new Pool($url, new PoolOptions(self::options($tls)));
        $lease = $pool->acquire();
        $lease->execute('BEGIN TRANSACTION');
        $rows = $pool->query('ROWS');
        self::assertSame(4, $this->open());
        self::assertSame('left alone', $this->inAChild(static function () use ($connection, &$held, &$transaction, &$pool, &$lease, &$rows): string {
            // What nobody holds any more is ended by its destructor, what is closed by hand at once.
            $connection->close();
            $transaction = $held = $rows = $lease = null;
            $pool?->close();
            $pool = null;
            gc_collect_cycles();
            return 'left alone';
        }));
        self::assertTrue(isset($held, $transaction, $pool, $lease, $rows), 'the parent has its own');
        self::assertSame(4, $this->open());
        $connection->execute('WORK');
        $transaction->execute('WORK');
        $transaction->commit();
        self::assertNotSame([], $rows->toList());
        $lease->execute('ROLLBACK');
        $lease->release();
        $pool->close();
        $connection->close();
        $held->close();
        self::assertSame(0, $this->open());
    }

    #[DataProvider('servers')]
    public function testAConnectionNoPoolOpenedFailsInAChildBeforeAnythingIsSent(bool $tls, bool $group): void
    {
        $connection = Connection::connect($this->url($tls, $group), self::options($tls));
        self::assertSame('The connection ended before the request was written, so it never ran. The connection belongs to the process this one was forked from.', $this->inAChild(static function () use ($connection): string {
            try {
                $connection->execute('WORK');
                return 'done';
            } catch (ConnectionClosedException $error) {
                $cause = $error;
                while ($cause->getPrevious() !== null) {
                    $cause = $cause->getPrevious();
                }
                return $error->getMessage() . ' ' . $cause->getMessage();
            }
        }));
        $connection->execute('WORK');
        $connection->close();
        self::assertSame(0, $this->open());
    }

    /**
     * What a forked child tells. It ends by becoming another program, since PHP's own end of a process ends the TLS session of
     * every stream it has, which are its parent's.
     *
     * @param \Closure(): string $does
     */
    private function inAChild(\Closure $does): string
    {
        $pair = stream_socket_pair(\STREAM_PF_UNIX, \STREAM_SOCK_STREAM, 0);
        self::assertIsArray($pair);
        [$ours, $its] = $pair;
        $child = pcntl_fork();
        if ($child === 0) {
            pcntl_alarm(20);
            try {
                $told = $does();
            } catch (\Throwable $error) {
                $told = $error::class . ': ' . $error->getMessage();
            }
            fwrite($its, $told);
            pcntl_exec(\PHP_BINARY, ['-n', '-r', '']);
            exit(1);
        }
        fclose($its);
        $told = (string) stream_get_contents($ours);
        pcntl_waitpid($child, $status);
        fclose($ours);
        return $told;
    }

    /** The URL of a server, which tells of a group or is one alone. */
    private function url(bool $tls, bool $group): string
    {
        $server = $group ? ['tells' => ['epoch' => 7, 'flags' => ['writes', 'reads', 'staleReads']]] : [];
        if ($tls) {
            $server['tls'] = ['local_cert' => Certificates::get()->server, 'local_pk' => Certificates::get()->serverKey];
        }
        $servers = json_encode(['a' => (object) $server], \JSON_THROW_ON_ERROR);
        $process = proc_open([\PHP_BINARY, \dirname(__DIR__) . '/Support/group-server.php', $servers], [['pipe', 'r'], ['pipe', 'w'], \STDERR], $pipes);
        self::assertIsResource($process);
        $this->server = [$process, $pipes];
        /** @var array{a: int} $ports */
        $ports = json_decode((string) fgets($pipes[1]), true, 4, \JSON_THROW_ON_ERROR);
        return ($tls ? 'tcps' : 'tcp') . '://app:secret@127.0.0.1:' . $ports['a'] . '/shop';
    }

    private static function options(bool $tls): ConnectionOptions
    {
        return new ConnectionOptions(tls: $tls ? new TlsOptions(caFile: Certificates::get()->authority) : null, serverMemory: false);
    }

    /** How many connections the server has open, once it had the time to read that some ended. */
    private function open(): int
    {
        self::assertNotNull($this->server);
        usleep(50_000);
        fwrite($this->server[1][0], "\n");
        return (int) fgets($this->server[1][1]);
    }
}
