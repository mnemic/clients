<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\Connection;
use Mnemic\ConnectionOptions;
use Mnemic\Exception\CancelledException;
use Mnemic\Internal\Socket;
use Mnemic\Pool;
use Mnemic\PoolOptions;
use Mnemic\Protocol\ChangeNotification;
use Mnemic\Tests\Support\Engine;
use Mnemic\Tests\Support\EngineWaiter;
use Mnemic\Tests\Support\Harness;
use Mnemic\Transport\RevoltWaiter;
use Mnemic\Transport\Waiter;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;
use Revolt\EventLoop;

/**
 * The client reads nothing in a destructor or a generator's cleanup, under the blocking waiter and the Revolt waiter
 * alike, since PHP 8.3 corrupts what it decodes in a generator's cleanup that a destructor runs: a row loop left early,
 * rows dropped unread, a transaction dropped open, on a connection and on a lease, a lease dropped with session state,
 * a subscription's loop left early, on a connection and on a pool, and a pool's rows left early each write what they
 * must, and what answers it is read by what runs the connection next, the pool before it leases the connection again.
 * The socket's read observer counts the reads made while each of them runs.
 */
final class CleanupReadsTest extends TestCase
{
    private static ?Engine $shared = null;
    private Engine $engine;
    private Waiter $waiter;
    private bool $cleaning = false;
    private int $reads = 0;

    protected function setUp(): void
    {
        self::$shared ??= new Engine();
        $this->engine = self::$shared;
        $this->engine->reset();
        $this->waiter = new EngineWaiter($this->engine);
        $this->cleaning = false;
        $this->reads = 0;
        Socket::$readObserver = function (): void {
            if ($this->cleaning) {
                $this->reads++;
            }
        };
    }

    protected function tearDown(): void
    {
        Socket::$readObserver = null;
        $this->engine->reset();
    }

    /** @return iterable<string, array{string}> */
    public static function waiters(): iterable
    {
        yield 'select' => ['select'];
        yield 'revolt' => ['revolt'];
    }

    #[DataProvider('waiters')]
    public function testARowLoopLeftEarlyReadsNothingInTheGeneratorsCleanup(string $waiter): void
    {
        $results = $this->runOn($waiter, function (): array {
            $connection = $this->connect();
            $rows = $connection->query('PREFIX');
            foreach ($rows as $row) {
                self::assertSame(1, $row['Id']);
                $this->cleaning = true;
                break;
            }
            $this->cleaning = false;
            try {
                $rows->outcome();
                $outcome = 'reported';
            } catch (CancelledException) {
                $outcome = 'cancelled';
            }
            $affected = $connection->execute('INSERT')->affectedCount;
            $connection->close();
            return [$outcome, $affected];
        });
        self::assertSame(['cancelled', 1], $results);
        self::assertSame(0, $this->reads);
        self::assertSame(1, $this->engine->cancels);
    }

    #[DataProvider('waiters')]
    public function testRowsDroppedUnreadReadNothingInTheirDestructor(string $waiter): void
    {
        $affected = $this->runOn($waiter, function (): ?int {
            $connection = $this->connect();
            $dropped = $connection->query('MANY 200000');
            $this->cleaning = true;
            unset($dropped);
            $this->cleaning = false;
            $affected = $connection->execute('INSERT')->affectedCount;
            $connection->close();
            return $affected;
        });
        self::assertSame(1, $affected);
        self::assertSame(0, $this->reads);
        self::assertSame(0, $this->engine->cancels);
    }

    #[DataProvider('waiters')]
    public function testATransactionDroppedOpenReadsNothingInItsDestructor(string $waiter): void
    {
        $results = $this->runOn($waiter, function (): array {
            $connection = $this->connect();
            $transaction = $connection->begin();
            $transaction->execute('INSERT');
            $this->cleaning = true;
            unset($transaction);
            $this->cleaning = false;
            $affected = $connection->execute('INSERT')->affectedCount;
            $state = $connection->sessionState()->bits;
            $connection->close();
            return [$affected, $state];
        });
        self::assertSame([1, 0], $results);
        self::assertSame(0, $this->reads);
        self::assertSame(['BEGIN', 'INSERT', 'ROLLBACK', 'INSERT'], $this->engine->commands());
    }

    #[DataProvider('waiters')]
    public function testALeaseDroppedWithSessionStateOrAnOpenTransactionReadsNothingInItsDestructor(string $waiter): void
    {
        $results = $this->runOn($waiter, function (): array {
            $pool = $this->pool();
            $lease = $pool->acquire();
            $lease->execute("SET STATEMENT TIMEOUT '5s'");
            $this->cleaning = true;
            unset($lease);
            $this->cleaning = false;
            $lease = $pool->acquire();
            $results = [$lease->holdsSessionState(), $lease->execute('INSERT')->affectedCount];
            $transaction = $lease->begin();
            $transaction->execute('INSERT');
            $this->cleaning = true;
            unset($transaction, $lease);
            $this->cleaning = false;
            $lease = $pool->acquire();
            $results[] = $lease->sessionState()->bits;
            $results[] = $lease->execute('INSERT')->affectedCount;
            unset($lease);
            $results[] = $pool->stats()->idle + $pool->stats()->returning;
            $pool->close();
            return $results;
        });
        self::assertSame([false, 1, 0, 1, 1], $results);
        self::assertSame(0, $this->reads);
        self::assertSame(['SET', 'INSERT', 'BEGIN', 'INSERT', 'ROLLBACK', 'INSERT'], $this->engine->commands());
        // The first lease came back through its reset; the second, given back with its ROLLBACK unanswered, was
        // closed, as the conventions close a connection given back with a request awaiting its answer.
        self::assertSame(1, $this->engine->resets);
        self::assertSame(2, $this->engine->connects);
    }

    #[DataProvider('waiters')]
    public function testASubscriptionsLoopLeftEarlyReadsNothingInTheGeneratorsCleanup(string $waiter): void
    {
        $results = $this->runOn($waiter, function (): array {
            $connection = $this->connect();
            $subscription = $connection->subscribe('SUBSCRIBE TO [Shop].[Orders]');
            $this->engine->push(Harness::changeNotification('sub_1', 4));
            $results = [];
            foreach ($subscription as $notification) {
                $results[] = $notification instanceof ChangeNotification ? $notification->key : null;
                $this->cleaning = true;
                break;
            }
            $this->cleaning = false;
            $results[] = $subscription->isEnded();
            $results[] = $connection->execute('INSERT')->affectedCount;
            $connection->close();
            $pool = $this->pool();
            $pooled = $pool->subscribe('SUBSCRIBE TO [Shop].[Orders]');
            $this->engine->push(Harness::changeNotification('sub_1', 5));
            foreach ($pooled as $notification) {
                $results[] = $notification instanceof ChangeNotification ? $notification->key : null;
                $this->cleaning = true;
                break;
            }
            $this->cleaning = false;
            $results[] = $pool->execute('INSERT')->affectedCount;
            $results[] = $pool->stats()->idle;
            $pool->close();
            return $results;
        });
        self::assertSame([4, true, 1, 5, 1, 1], $results);
        self::assertSame(0, $this->reads);
        self::assertSame(['SUBSCRIBE', 'UNSUBSCRIBE', 'INSERT', 'SUBSCRIBE', 'INSERT'], $this->engine->commands());
    }

    #[DataProvider('waiters')]
    public function testAPoolsRowsLeftEarlyReadNothingInTheGeneratorsCleanup(string $waiter): void
    {
        $results = $this->runOn($waiter, function (): array {
            $pool = $this->pool();
            $rows = $pool->query('PREFIX');
            foreach ($rows as $row) {
                self::assertSame(1, $row['Id']);
                $this->cleaning = true;
                break;
            }
            $this->cleaning = false;
            try {
                $rows->outcome();
                $outcome = 'reported';
            } catch (CancelledException) {
                $outcome = 'cancelled';
            }
            $results = [$outcome, $pool->execute('INSERT')->affectedCount, $pool->stats()->idle];
            $pool->close();
            return $results;
        });
        self::assertSame(['cancelled', 1, 1], $results);
        self::assertSame(0, $this->reads);
    }

    /**
     * Run a scenario under the waiter named: the engine's blocking waiter, or the Revolt waiter on the loop, whose
     * blocking fallback runs the engine.
     *
     * @template T
     *
     * @param \Closure(): T $scenario
     *
     * @return T
     */
    private function runOn(string $waiter, \Closure $scenario): mixed
    {
        if ($waiter === 'select') {
            $this->waiter = new EngineWaiter($this->engine);
            return $scenario();
        }
        $this->engine->attachToLoop();
        $this->waiter = new RevoltWaiter(new EngineWaiter($this->engine));
        $results = [];
        $failure = null;
        EventLoop::queue(static function () use ($scenario, &$results, &$failure): void {
            try {
                $results[] = $scenario();
            } catch (\Throwable $error) {
                $failure = $error;
            }
        });
        EventLoop::run();
        if ($failure !== null) {
            throw $failure;
        }
        if ($results === []) {
            throw new \LogicException('The scenario did not run to its end on the loop.');
        }
        return $results[0];
    }

    private function options(): ConnectionOptions
    {
        return new ConnectionOptions(heartbeatInterval: 0.0, cancelGrace: 1.0, waiter: $this->waiter);
    }

    private function connect(): Connection
    {
        return Connection::connect($this->engine->url(), $this->options());
    }

    private function pool(): Pool
    {
        return new Pool($this->engine->url(), new PoolOptions($this->options(), maxConnections: 1));
    }
}
