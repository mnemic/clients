<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\CancelHandle;
use Mnemic\ConnectionOptions;
use Mnemic\Exception\NoServerException;
use Mnemic\Pool;
use Mnemic\PoolOptions;
use Mnemic\ServerMemory;
use Mnemic\Tests\Support\ArrayMemory;
use Mnemic\Tests\Support\Certificates;
use Mnemic\TlsOptions;
use Mnemic\Transport\SelectWaiter;
use Mnemic\Transport\Waiter;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\Attributes\RequiresPhpExtension;
use PHPUnit\Framework\TestCase;

/**
 * A server whose process is stopped by a signal: the kernel still accepts connections for it, and nobody ever answers. The
 * servers are processes of their own (tests/Support/group-server.php), the client is one without an event loop, and its
 * times are the ones it always has.
 */
#[RequiresPhpExtension('pcntl')]
final class FrozenServerTest extends TestCase
{
    private const array WRITES = ['epoch' => 7, 'flags' => ['writes', 'reads', 'staleReads'], 'servers' => ['b', 'c']];
    private const array READS = ['epoch' => 7, 'flags' => ['reads', 'staleReads'], 'writable' => 'c', 'servers' => ['b', 'c']];
    /** More than the second a silent server may take, for a busy machine, and far less than the 15 s for choosing. */
    private const float ABOUT_A_SECOND = 2.5;

    /** @var list<array{resource, array<int, resource>}> each process, and its pipes */
    private array $processes = [];

    protected function tearDown(): void
    {
        foreach ($this->processes as [$process, $pipes]) {
            proc_terminate($process, \SIGCONT);
            array_map(fclose(...), $pipes);
            proc_terminate($process, \SIGKILL);
            proc_close($process);
        }
        $this->processes = [];
    }

    /** @return iterable<string, array{bool}> */
    public static function transports(): iterable
    {
        yield 'without TLS' => [false];
        yield 'with TLS' => [true];
    }

    #[DataProvider('transports')]
    public function testARequestThatStartsWithNothingWaitsASecondForAFrozenServer(bool $tls): void
    {
        [$given, $frozen, $well] = $this->servers($tls);
        $first = self::request($given, $tls, false);
        self::assertGreaterThan(0.9, $first);
        self::assertLessThan(self::ABOUT_A_SECOND, $first);
        // Without a memory the next one knows no more than the first.
        self::assertGreaterThan(0.9, self::request($given, $tls, false));

        $memory = new ArrayMemory();
        self::assertGreaterThan(0.9, self::request($given, $tls, $memory));
        self::assertLessThan(0.9, self::request($given, $tls, $memory), 'one request pays the second, and not each');

        proc_terminate($this->processes[$frozen][0], \SIGCONT);
        self::assertSame([0, 0], [$this->open($frozen), $this->open($well)], 'no connection is left open');
    }

    #[DataProvider('transports')]
    public function testAWaiterOfTheApplicationsOwnWaitsForSeveralServersToo(bool $tls): void
    {
        [$given, $frozen, $well] = $this->servers($tls);
        $waiter = new class (new SelectWaiter()) implements Waiter {
            public function __construct(private readonly SelectWaiter $waiter) {}

            public function now(): float
            {
                return $this->waiter->now();
            }

            public function wait(mixed $stream, int $events, ?float $deadline, ?CancelHandle $cancel = null, ?object $key = null): int
            {
                return $this->waiter->wait($stream, $events, $deadline, $cancel, $key);
            }

            public function notify(object $key): void {}

            public function isConcurrent(): bool
            {
                return false;
            }

            public function repeat(float $interval, \Closure $tick): ?string
            {
                return null;
            }

            public function cancelRepeat(string $id): void {}

            public function defer(\Closure $task): bool
            {
                return false;
            }
        };
        $pool = self::pool($given, $tls, false, waiter: $waiter);
        $took = self::time(static fn() => $pool->execute('WORK'));
        self::assertGreaterThan(0.9, $took);
        self::assertLessThan(self::ABOUT_A_SECOND, $took);
        $pool->close();
        proc_terminate($this->processes[$frozen][0], \SIGCONT);
        self::assertSame([0, 0], [$this->open($frozen), $this->open($well)], 'no connection is left open');
    }

    #[DataProvider('transports')]
    public function testAPoolThatLivesOnPaysTheSecondOnce(bool $tls): void
    {
        [$given, $frozen, $well] = $this->servers($tls);
        $pool = self::pool($given, $tls, false);
        $times = [];
        for ($i = 0; $i < 3; $i++) {
            $times[] = self::time(static fn() => $pool->execute('WORK'));
        }
        self::assertGreaterThan(0.9, $times[0]);
        self::assertLessThan(self::ABOUT_A_SECOND, $times[0]);
        self::assertLessThan(0.5, max($times[1], $times[2]));
        $shown = [];
        foreach ($pool->servers() as $server) {
            $shown[$server->address->port] = $server->lastFailure;
        }
        self::assertSame('no answer in time', $shown[(int) substr($given[0], (int) strrpos($given[0], ':') + 1)] ?? null);
        $pool->close();
        proc_terminate($this->processes[$frozen][0], \SIGCONT);
        self::assertSame([0, 0], [$this->open($frozen), $this->open($well)], 'no connection is left open');
    }

    /** @return iterable<string, array{float}> */
    public static function connectionsKept(): iterable
    {
        yield 'whose idle connection is asked' => [300.0];
        yield 'without an idle connection' => [0.05];
    }

    #[DataProvider('connectionsKept')]
    public function testAServerThatFreezesLaterCostsOneReadASecond(float $idleTimeout): void
    {
        [$reader, $its] = $this->start(['b' => ['tells' => ['epoch' => 7, 'flags' => ['reads', 'staleReads']]]]);
        [$writer, $theirs] = $this->start(['a' => ['tells' => ['epoch' => 7, 'flags' => ['writes', 'reads', 'staleReads']]]]);
        $pool = new Pool('tcp://app:secret@127.0.0.1:' . $its['b'] . ',127.0.0.1:' . $theirs['a'] . '/shop', new PoolOptions(
            new ConnectionOptions(reads: 'prefer-read-only', staleness: 5.0, serverMemory: false),
            idleTimeout: $idleTimeout,
            healthCheckBypass: 0.0,
        ));
        $read = static fn(): float => self::time(static fn(): array => $pool->query('ROWS')->toList());
        $pool->execute('WORK');
        $read();
        self::assertSame([1, 1], [$this->opened($writer), $this->opened($reader)], 'the read goes to the other server');
        proc_terminate($this->processes[$reader][0], \SIGSTOP);
        usleep(100_000);
        $pool->evict();
        $first = $read();
        self::assertGreaterThan(0.9, $first);
        self::assertLessThan(self::ABOUT_A_SECOND, $first);
        self::assertLessThan(0.5, max($read(), $read()));
        $pool->close();
        proc_terminate($this->processes[$reader][0], \SIGCONT);
        self::assertSame([0, 0], [$this->open($writer), $this->open($reader)], 'no connection is left open');
    }

    public function testEveryServerFrozenIsSaidAfterTheTimeToChooseAndLeavesNothingOpen(): void
    {
        [$given, $frozen, $well] = $this->servers(false);
        proc_terminate($this->processes[$well][0], \SIGSTOP);
        $pool = self::pool($given, false, false, 3.0);
        $error = null;
        $took = self::time(static function () use ($pool, &$error): void {
            try {
                $pool->execute('WORK');
            } catch (NoServerException $error) {
            }
        });
        self::assertInstanceOf(NoServerException::class, $error);
        self::assertSame(2, substr_count($error->getMessage(), 'no answer in time'), $error->getMessage());
        self::assertGreaterThan(2.9, $took);
        self::assertLessThan(4.0, $took);
        $pool->close();
        foreach ([$frozen, $well] as $place) {
            proc_terminate($this->processes[$place][0], \SIGCONT);
            self::assertSame(0, $this->open($place), 'no connection is left open');
        }
    }

    /**
     * A frozen server, one that only reads and names the one that takes writes, and that one, which is not among those given.
     *
     * @return array{list<string>, int, int} the addresses given, the frozen one first, and the places of the two processes
     */
    private function servers(bool $tls): array
    {
        $certificates = $tls ? Certificates::get() : null;
        $with = $certificates === null ? [] : ['tls' => ['local_cert' => $certificates->server, 'local_pk' => $certificates->serverKey]];
        [$frozen, $its] = $this->start(['a' => ['tells' => self::WRITES] + $with]);
        [$well, $theirs] = $this->start(['b' => ['tells' => self::READS] + $with, 'c' => ['tells' => self::WRITES] + $with]);
        proc_terminate($this->processes[$frozen][0], \SIGSTOP);
        return [['127.0.0.1:' . $its['a'], '127.0.0.1:' . $theirs['b']], $frozen, $well];
    }

    /**
     * @param array<string, array<string, mixed>> $servers
     *
     * @return array{int, array<string, int>} the place of the process, and the ports
     */
    private function start(array $servers): array
    {
        $process = proc_open([\PHP_BINARY, \dirname(__DIR__) . '/Support/group-server.php', json_encode($servers, \JSON_THROW_ON_ERROR)], [['pipe', 'r'], ['pipe', 'w'], \STDERR], $pipes);
        self::assertIsResource($process);
        $this->processes[] = [$process, $pipes];
        /** @var array<string, int> $ports */
        $ports = json_decode((string) fgets($pipes[1]), true, 4, \JSON_THROW_ON_ERROR);
        return [\count($this->processes) - 1, $ports];
    }

    /** How many connections a process has open, once it read that the client closed them. */
    private function open(int $place): int
    {
        for ($i = 0; $i < 100 && ($open = $this->opened($place)) > 0; $i++) {
            usleep(10_000);
        }
        return $open ?? 0;
    }

    /** How many connections a process has open now. */
    private function opened(int $place): int
    {
        $pipes = $this->processes[$place][1];
        fwrite($pipes[0], "\n");
        return (int) fgets($pipes[1]);
    }

    /**
     * How long a request takes that begins with nothing, runs one statement and ends.
     *
     * @param list<string> $given
     */
    private static function request(array $given, bool $tls, ServerMemory|bool $memory): float
    {
        return self::time(static function () use ($given, $tls, $memory): void {
            $pool = self::pool($given, $tls, $memory);
            $pool->execute('WORK');
            $pool->close();
        });
    }

    /** @param list<string> $given */
    private static function pool(array $given, bool $tls, ServerMemory|bool $memory, float $selectTimeout = ConnectionOptions::DEFAULT_SELECT_TIMEOUT, ?Waiter $waiter = null): Pool
    {
        return new Pool(($tls ? 'tcps' : 'tcp') . '://app:secret@' . implode(',', $given) . '/shop', new PoolOptions(new ConnectionOptions(
            tls: $tls ? new TlsOptions(caFile: Certificates::get()->authority) : null,
            selectTimeout: $selectTimeout,
            serverMemory: $memory,
            waiter: $waiter,
        )));
    }

    /** @param \Closure(): mixed $run */
    private static function time(\Closure $run): float
    {
        $began = hrtime(true);
        $run();
        return (hrtime(true) - $began) / 1e9;
    }
}
