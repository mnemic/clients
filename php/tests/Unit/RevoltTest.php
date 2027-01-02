<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\CancelHandle;
use Mnemic\Connection;
use Mnemic\ConnectionOptions;
use Mnemic\Exception\BatchException;
use Mnemic\Exception\CancelledException;
use Mnemic\Exception\ConnectionLostException;
use Mnemic\Exception\InvalidOperationException;
use Mnemic\Exception\MnemicException;
use Mnemic\Exception\PoolExhaustedException;
use Mnemic\Exception\RequestTimeoutException;
use Mnemic\Lease;
use Mnemic\Pool;
use Mnemic\PoolOptions;
use Mnemic\Protocol\ChangeNotification;
use Mnemic\Protocol\Row;
use Mnemic\RetryPolicy;
use Mnemic\StatementAnswer;
use Mnemic\Tests\Support\Engine;
use Mnemic\Tests\Support\EngineWaiter;
use Mnemic\Tests\Support\Harness;
use Mnemic\Transaction;
use Mnemic\TransactionOptions;
use Mnemic\Transport\RevoltWaiter;
use PHPUnit\Framework\Attributes\TestWith;
use PHPUnit\Framework\TestCase;
use Revolt\EventLoop;

/**
 * The client on the Revolt event loop, as AMPHP and ReactPHP run it: a call suspends its fiber while it waits, so
 * fibers run side by side on several connections and on one, an acquire waits for a lease another fiber gives back,
 * a handle another fiber cancels reaches a statement, a fiber that waits with the reads paused wakes for a request
 * another sends and for room another makes, and the heartbeat's timer pings an idle connection. Rows left early or
 * dropped hand the rest of their answer to the loop, reading nothing in the generator's cleanup or the destructor. What
 * a destructor waits for, where PHP 8.3 lets no fiber switch, it waits for blocking, through the waiter's blocking
 * fallback, here one that runs the engine: a transaction dropped open, a lease dropped with session state, a
 * subscription's loop left early, an acquire and a pool's close, also while another fiber runs the connection.
 */
final class RevoltTest extends TestCase
{
    private static ?Engine $shared = null;
    private Engine $engine;
    private RevoltWaiter $waiter;

    protected function setUp(): void
    {
        self::$shared ??= new Engine();
        $this->engine = self::$shared;
        $this->engine->reset();
        $this->engine->attachToLoop();
        // Where PHP lets no fiber switch, the waiter blocks, through a waiter that runs the engine meanwhile.
        $this->waiter = new RevoltWaiter(new EngineWaiter($this->engine));
    }

    protected function tearDown(): void
    {
        $this->engine->reset();
    }

    private function options(float $heartbeatInterval = 0.0): ConnectionOptions
    {
        return new ConnectionOptions(heartbeatInterval: $heartbeatInterval, cancelGrace: 1.0, waiter: $this->waiter);
    }

    /** A handler that uses the connection that calls it would wait for frames nobody reads until it returns. */
    public function testAHandlerOfStatementAnswersThatUsesItsConnectionIsRefused(): void
    {
        $refused = [];
        /** @var ?Connection $connection */
        $connection = null;
        $handler = static function (StatementAnswer $answer) use (&$refused, &$connection): void {
            if ($answer->mql !== 'INSERT A') {
                return;
            }
            try {
                $connection?->execute('INSERT B');
            } catch (InvalidOperationException $error) {
                $refused[] = $error->getMessage();
            }
        };
        $options = new ConnectionOptions(heartbeatInterval: 0.0, cancelGrace: 1.0, waiter: $this->waiter, onStatementAnswered: $handler);
        self::concurrently(function () use ($options, &$connection): void {
            $connection = Connection::connect($this->engine->url(), $options);
            $connection->execute('INSERT A');
            $connection->execute('INSERT C');
            $connection->close();
        });
        self::assertCount(1, $refused);
        self::assertStringContainsString('handler of statement answers', $refused[0]);
        self::assertSame(['INSERT A', 'INSERT C'], $this->engine->texts);
    }

    /**
     * Run tasks as fibers of the loop until every one ended; their results, or the first failure.
     *
     * @param \Closure(): mixed ...$tasks
     *
     * @return array<array-key, mixed>
     */
    private static function concurrently(\Closure ...$tasks): array
    {
        $results = [];
        $failures = [];
        foreach ($tasks as $index => $task) {
            EventLoop::queue(static function () use ($index, $task, &$results, &$failures): void {
                try {
                    $results[$index] = $task();
                } catch (\Throwable $error) {
                    $failures[$index] = $error;
                }
            });
        }
        EventLoop::run();
        foreach ($failures as $failure) {
            throw $failure;
        }
        ksort($results);
        return $results;
    }

    /** Run a task inside a destructor, where PHP 8.3 lets no fiber switch. */
    private static function inDestructor(\Closure $task): void
    {
        $object = new class ($task) {
            public function __construct(private readonly \Closure $task) {}

            public function __destruct()
            {
                ($this->task)();
            }
        };
        unset($object);
    }

    private static function sleep(float $seconds): void
    {
        $suspension = EventLoop::getSuspension();
        EventLoop::delay($seconds, static fn() => $suspension->resume());
        $suspension->suspend();
    }

    /**
     * A COMMIT the server refuses ended its transaction, as one that succeeded did, so what the session holds by the last
     * answer is what another fiber began behind it, which no clean-up rolls back.
     */
    #[TestWith(['a transaction'])]
    #[TestWith(['a transaction function'])]
    #[TestWith(['a batch'])]
    #[TestWith(['a batch that commits itself'])]
    public function testWhatFailsBehindItsCommitLeavesTheTransactionAnotherFiberBegan(string $what): void
    {
        $this->engine->commitsWait = 1;
        $this->engine->conflicts = $what === 'a batch that commits itself' ? 0 : 1;
        $connection = Connection::connect($this->engine->url(), $this->options());
        $connection->execute('OK');
        $other = null;
        $this->engine->onStatement = static function (string $ran) use ($connection, &$other): void {
            if ($ran === 'COMMIT' && $other === null) {
                EventLoop::queue(static function () use ($connection, &$other): void {
                    $other = $connection->begin();
                });
            }
        };
        $failures = self::concurrently(static function () use ($connection, $what): ?\Throwable {
            try {
                match ($what) {
                    'a transaction' => $connection->begin()->commit(),
                    'a transaction function' => $connection->runTransaction(static fn(): int => 1, new TransactionOptions(retry: new RetryPolicy(maxAttempts: 1))),
                    'a batch' => $connection->batch(['INSERT A']),
                    default => $connection->batch(['INSERT A', 'COMMIT', 'FAIL']),
                };
                return null;
            } catch (\Throwable $failure) {
                return $failure;
            }
        });
        self::assertInstanceOf(MnemicException::class, $failures[0]);
        $this->engine->onStatement = null;
        self::assertInstanceOf(Transaction::class, $other);
        self::assertNotContains('ROLLBACK', $this->engine->texts);
        self::assertTrue($connection->sessionState()->holdsTransaction());
        $other->execute('INSERT B');
        $other->commit();
        $connection->close();
    }

    /**
     * Run a batch behind whose first COMMIT another fiber begins, the two answers coming in one read; that fiber's
     * transaction, and what the batch threw.
     *
     * @param list<string> $batch
     *
     * @return array{Transaction, ?BatchException}
     */
    private function batchWithAnotherBehindItsCommit(Connection $connection, array $batch, bool $cancelled = false): array
    {
        $this->engine->commitsWait = 1;
        $other = null;
        $handle = new CancelHandle();
        $begins = 0;
        $this->engine->onStatement = static function (string $ran) use ($connection, $cancelled, $handle, &$begins, &$other): void {
            if ($ran === 'COMMIT' && $other === null) {
                EventLoop::queue(static function () use ($connection, &$other): void {
                    $other = $connection->begin();
                });
            } elseif ($ran === 'BEGIN' && ++$begins === 3 && $cancelled) {
                $handle->cancel();
            }
        };
        $stopped = null;
        self::concurrently(static function () use ($connection, $batch, $handle, &$stopped): void {
            try {
                self::assertCount(\count($batch), $connection->batch($batch, cancel: $handle));
            } catch (BatchException $failure) {
                $stopped = $failure;
            }
        });
        $this->engine->onStatement = null;
        self::assertInstanceOf(Transaction::class, $other);
        self::assertNotContains('ROLLBACK', $this->engine->texts);
        self::assertCount(1, array_keys($this->engine->texts, 'COMMIT', true));
        self::assertTrue($connection->sessionState()->holdsTransaction());
        return [$other, $stopped];
    }

    /**
     * A list that ended its transaction itself is done with its last statement, also when that ran in a transaction another
     * fiber began behind the COMMIT: the state in its answer speaks of the other's, which no COMMIT of the batch may end.
     *
     * @param list<string> $batch
     */
    #[TestWith([['INSERT A', 'INSERT B', 'COMMIT']])]
    #[TestWith([['INSERT A', 'COMMIT', 'INSERT B']])]
    #[TestWith([['INSERT A', 'COMMIT', 'OK', 'INSERT B']])]
    public function testABatchThatEndedItselfNeverCommitsWhatAnotherFiberBeganBehindIt(array $batch): void
    {
        $connection = Connection::connect($this->engine->url(), $this->options());
        [$other, $failure] = $this->batchWithAnotherBehindItsCommit($connection, $batch);
        self::assertNull($failure);
        $other->execute('INSERT C');
        $other->commit();
        $connection->close();
    }

    /** The list's own BEGIN is refused while another fiber's transaction is open, so nothing is ended for it. */
    #[TestWith([false])]
    #[TestWith([true])]
    public function testABatchWhoseBeginIsRefusedLeavesTheTransactionInItsWay(bool $cancelled): void
    {
        $connection = Connection::connect($this->engine->url(), $this->options());
        [$other, $failure] = $this->batchWithAnotherBehindItsCommit($connection, ['INSERT A', 'COMMIT', 'BEGIN TRANSACTION', 'INSERT B'], $cancelled);
        self::assertSame(2, $failure?->index);
        self::assertNotContains('INSERT B', $this->engine->texts);
        $other->execute('INSERT C');
        $other->commit();
        $connection->close();
    }

    /** In a transaction another fiber began, which may end it at any time, the batch's statements go one by one. */
    public function testInTheTransactionOfAnotherFiberNothingRunsBehindAStatementThatFails(): void
    {
        $connection = Connection::connect($this->engine->url(), $this->options());
        [$other, $failure] = $this->batchWithAnotherBehindItsCommit($connection, ['INSERT A', 'COMMIT', 'INSERT B', 'FAIL', 'INSERT C']);
        self::assertSame(3, $failure?->index);
        self::assertNotContains('INSERT C', $this->engine->texts);
        $other->rollback();
        $connection->close();
    }

    public function testTwoFibersRunSideBySideOnTwoConnectionsOfOneLoop(): void
    {
        $order = [];
        $started = hrtime(true);
        self::concurrently(
            function () use (&$order): void {
                $connection = Connection::connect($this->engine->url(), $this->options());
                try {
                    $connection->execute('HANG', timeout: 0.3);
                } catch (RequestTimeoutException) {
                    $order[] = 'hang';
                }
                $connection->close();
            },
            function () use (&$order): void {
                $connection = Connection::connect($this->engine->url(), $this->options());
                for ($index = 0; $index < 5; $index++) {
                    $connection->execute('INSERT');
                }
                $order[] = 'inserts';
                $connection->close();
            },
        );
        self::assertSame(['inserts', 'hang'], $order);
        self::assertLessThan(1.5, (hrtime(true) - $started) / 1e9);
        self::assertSame(2, $this->engine->connects);
    }

    public function testFibersShareOneConnectionAStatementRunningWhileAnotherWaitsForANotification(): void
    {
        $order = [];
        $connection = null;
        self::concurrently(function () use (&$order, &$connection): void {
            $connection = Connection::connect($this->engine->url(), $this->options());
            $subscription = $connection->subscribe('SUBSCRIBE TO [Shop].[Orders]');
            $shared = $connection;
            EventLoop::queue(function () use ($shared, &$order): void {
                for ($index = 0; $index < 3; $index++) {
                    $shared->execute('INSERT');
                }
                $order[] = 'statements';
                $this->engine->push(Harness::changeNotification('sub_1', 4));
            });
            $notification = $subscription->next(2.0);
            self::assertInstanceOf(ChangeNotification::class, $notification);
            $order[] = 'notification ' . (\is_int($notification->key) ? $notification->key : -1);
        });
        self::assertSame(['statements', 'notification 4'], $order);
        $connection?->close();
    }

    public function testAnAcquireWaitsForTheLeaseAnotherFiberGivesBack(): void
    {
        $pool = new Pool($this->engine->url(), new PoolOptions($this->options(), maxConnections: 1));
        $order = [];
        self::concurrently(
            static function () use ($pool, &$order): void {
                $lease = $pool->acquire();
                $order[] = 'first leased';
                self::sleep(0.1);
                $order[] = 'first released';
                $lease->release();
            },
            static function () use ($pool, &$order): void {
                self::sleep(0.02);
                $lease = $pool->acquire(2.0);
                $order[] = 'second leased';
                $lease->execute('INSERT');
                $lease->release();
            },
        );
        self::assertSame(['first leased', 'first released', 'second leased'], $order);
        self::assertSame(1, $this->engine->connects);
        $pool->close();
    }

    /** Its last `COMMIT`, which the client sends, or one among its statements: nobody knows what either did. */
    public function testABatchWhoseConnectionAnotherFiberClosesUnderACommitMayHaveCommitted(): void
    {
        foreach ([['INSERT'], ['INSERT', 'COMMIT', 'BEGIN TRANSACTION', 'INSERT']] as $batch) {
            $this->engine->texts = [];
            $this->engine->deafCommits = true;
            /** @var ?Connection $connection */
            $connection = null;
            [$error] = self::concurrently(
                function () use ($batch, &$connection): ?\Throwable {
                    $connection = Connection::connect($this->engine->url(), $this->options());
                    try {
                        $connection->batch($batch);
                    } catch (MnemicException $error) {
                        return $error;
                    }
                    return null;
                },
                function () use (&$connection): void {
                    while (!\in_array('COMMIT', $this->engine->commands(), true)) {
                        self::sleep(0.01);
                    }
                    $connection?->close();
                },
            );
            self::assertInstanceOf(ConnectionLostException::class, $error);
            self::assertStringContainsString('may apply it twice', $error->getMessage());
        }
    }

    /** Its statements go one by one behind its own `COMMIT`, so none is written behind the one another fiber stopped. */
    public function testABatchAnotherFiberStopsBehindItsOwnCommitSaysHowFarItCame(): void
    {
        foreach (['cancelled' => CancelledException::class, 'given back' => null] as $stop => $kind) {
            $this->engine->texts = [];
            $pool = new Pool($this->engine->url(), new PoolOptions($this->options()));
            $cancel = new CancelHandle();
            /** @var ?Lease $lease */
            $lease = null;
            [$error] = self::concurrently(
                static function () use ($pool, $cancel, &$lease): ?\Throwable {
                    $lease = $pool->acquire();
                    try {
                        $lease->batch(['INSERT', 'COMMIT', 'HANG', 'INSERT'], cancel: $cancel);
                    } catch (MnemicException $error) {
                        return $error;
                    } finally {
                        $lease->release();
                    }
                    return null;
                },
                function () use ($stop, $cancel, &$lease): void {
                    while (!\in_array('HANG', $this->engine->commands(), true)) {
                        self::sleep(0.01);
                    }
                    $stop === 'cancelled' ? $cancel->cancel() : $lease?->release();
                },
            );
            self::assertInstanceOf(BatchException::class, $error, $stop);
            self::assertSame(2, $error->index);
            self::assertCount(2, $error->outcomes);
            if ($kind !== null) {
                self::assertInstanceOf($kind, $error->getPrevious());
            }
            self::assertSame(['BEGIN', 'INSERT', 'COMMIT', 'HANG'], $this->engine->commands());
            $pool->close();
        }
    }

    public function testAHandleAnotherFiberCancelsReachesTheStatement(): void
    {
        $cancel = new CancelHandle();
        [$error] = self::concurrently(
            function () use ($cancel): ?\Throwable {
                $connection = Connection::connect($this->engine->url(), $this->options());
                try {
                    $connection->execute('HANG', cancel: $cancel);
                } catch (CancelledException $error) {
                    return $error;
                } finally {
                    $connection->close();
                }
                return null;
            },
            static function () use ($cancel): void {
                self::sleep(0.05);
                $cancel->cancel();
            },
        );
        self::assertInstanceOf(CancelledException::class, $error);
        self::assertSame('CANCELLED', $error->server?->errorCode);
    }

    public function testTheHeartbeatsTimerPingsAConnectionNothingWaitsOn(): void
    {
        self::concurrently(function (): void {
            $connection = Connection::connect($this->engine->url(), $this->options(heartbeatInterval: 0.05));
            self::sleep(0.4);
            $connection->close();
        });
        self::assertGreaterThanOrEqual(3, $this->engine->pings);
    }

    public function testARowLoopLeftEarlyOrRowsDroppedInAFiberCancelOrReadTheRestAndKeepTheConnection(): void
    {
        $outcomes = [];
        self::concurrently(function () use (&$outcomes): void {
            $connection = Connection::connect($this->engine->url(), $this->options());
            $rows = $connection->query('PREFIX');
            foreach ($rows as $first) {
                $outcomes[] = $first['Id'];
                break;
            }
            try {
                $rows->outcome();
            } catch (CancelledException $error) {
                $outcomes[] = $error->written ? 'cancelled' : 'withdrawn';
            }
            try {
                foreach ($connection->query('PREFIX') as $row) {
                    self::assertSame(1, $row['Id']);
                    throw new \RuntimeException('The application\'s own failure.');
                }
            } catch (\RuntimeException) {
                $outcomes[] = 'thrown';
            }
            $dropped = $connection->query('MANY 20');
            unset($dropped);
            $outcomes[] = $connection->isClosed() ? 'closed' : 'open';
            $outcomes[] = $connection->execute('INSERT')->affectedCount;
            $connection->close();
        });
        self::assertSame([1, 'cancelled', 'thrown', 'open', 1], $outcomes);
        self::assertSame(2, $this->engine->cancels);
    }

    /**
     * Neither the generator's cleanup of a loop left early nor the destructor of rows dropped reads the rest of the
     * answer: the code after them runs at once and the loop reads it, here until the grace closes a connection whose
     * answer never ends, since PHP 8.3 corrupts what it decodes in a generator's cleanup that a destructor runs.
     */
    public function testARowLoopLeftEarlyOrRowsDroppedInAFiberLeaveTheRestOfTheAnswerToTheLoop(): void
    {
        $results = [];
        self::concurrently(function () use (&$results): void {
            $connection = Connection::connect($this->engine->url(), $this->options());
            $rows = $connection->query('FLOOD');
            $start = hrtime(true);
            foreach ($rows as $row) {
                $results['first'] = $row['Id'];
                break;
            }
            $results['left at once'] = (hrtime(true) - $start) / 1e9 < 0.5;
            try {
                $rows->outcome();
                $results['outcome'] = 'reported';
            } catch (ConnectionLostException) {
                $results['outcome'] = 'lost';
            }
            $results['left closed'] = $connection->isClosed();
            $other = Connection::connect($this->engine->url(), $this->options());
            $dropped = $other->query('FLOOD');
            $start = hrtime(true);
            unset($dropped);
            $results['dropped at once'] = (hrtime(true) - $start) / 1e9 < 0.5;
            self::sleep(1.5);
            $results['dropped closed'] = $other->isClosed();
        });
        self::assertSame(['first' => 1, 'left at once' => true, 'outcome' => 'lost', 'left closed' => true, 'dropped at once' => true, 'dropped closed' => true], $results);
    }

    public function testATransactionAndALeaseDroppedInAFiberAreRolledBackAndResetOnTheirConnections(): void
    {
        $states = [];
        self::concurrently(function () use (&$states): void {
            $connection = Connection::connect($this->engine->url(), $this->options());
            $transaction = $connection->begin();
            $transaction->execute('INSERT');
            unset($transaction);
            $states[] = $connection->isClosed() ? 'closed' : 'open';
            $states[] = $connection->execute('INSERT')->affectedCount;
            $connection->close();
            $pool = new Pool($this->engine->url(), new PoolOptions($this->options()));
            $lease = $pool->acquire();
            $lease->execute("SET STATEMENT TIMEOUT '5s'");
            unset($lease);
            $states[] = [$pool->stats()->idle, $pool->stats()->returning];
            // The loop reads the reset written as the lease was given back, and the connection is leasable again.
            self::sleep(0.05);
            $states[] = [$pool->stats()->idle, $pool->stats()->returning, $pool->stats()->leased];
            $pool->close();
        });
        self::assertSame(['open', 1, [0, 1], [1, 0, 0]], $states);
        self::assertSame(['BEGIN', 'INSERT', 'ROLLBACK', 'INSERT', 'SET'], $this->engine->commands());
        self::assertSame(1, $this->engine->resets);
    }

    public function testASubscriptionsLoopLeftEarlyInAFiberGivesItsLeaseBackWhoseResetEndsIt(): void
    {
        $states = [];
        self::concurrently(function () use (&$states): void {
            $pool = new Pool($this->engine->url(), new PoolOptions($this->options()));
            $subscription = $pool->subscribe('SUBSCRIBE TO [Shop].[Orders]');
            $this->engine->push(Harness::changeNotification('sub_1', 4));
            foreach ($subscription as $notification) {
                $states[] = $notification instanceof ChangeNotification ? $notification->key : null;
                break;
            }
            $states[] = $subscription->isEnded();
            self::sleep(0.05);
            $states[] = [$pool->stats()->idle, $pool->stats()->leased];
            $pool->close();
        });
        self::assertSame([4, true, [1, 0]], $states);
        self::assertSame(['SUBSCRIBE'], $this->engine->commands());
        self::assertSame(1, $this->engine->resets);
    }

    public function testAnAcquireAndAPoolsCloseInADestructorOfAFiberWaitForNoOtherFiber(): void
    {
        $outcomes = [];
        self::concurrently(function () use (&$outcomes): void {
            $pool = new Pool($this->engine->url(), new PoolOptions($this->options(), maxConnections: 1, closeTimeout: 0.2));
            $held = $pool->acquire();
            self::inDestructor(static function () use ($pool, &$outcomes): void {
                try {
                    $pool->acquire(0.2);
                    $outcomes[] = 'leased';
                } catch (PoolExhaustedException) {
                    $outcomes[] = 'exhausted';
                }
            });
            self::inDestructor(static function () use ($pool): void {
                $pool->close();
            });
            $outcomes[] = $held->isClosed() ? 'closed' : 'open';
        });
        self::assertSame(['exhausted', 'closed'], $outcomes);
    }

    public function testARowLoopLeftEarlyWhileAnotherFiberRunsTheConnectionReadsItsAnswer(): void
    {
        $results = [];
        self::concurrently(function () use (&$results): void {
            $connection = Connection::connect($this->engine->url(), $this->options());
            $rows = $connection->query('PREFIX');
            $iterator = $rows->getIterator();
            $first = $iterator->current();
            $results['first'] = $first instanceof Row ? $first['Id'] : null;
            EventLoop::queue(static function () use ($connection, &$results): void {
                $results['insert'] = $connection->execute('INSERT')->affectedCount;
            });
            // The other fiber now runs the connection, waiting for its answer behind the query's.
            self::sleep(0.05);
            unset($iterator, $rows);
            $results['open'] = !$connection->isClosed();
            // A busy machine may take longer than a moment; an answer nobody reads takes for ever.
            for ($until = hrtime(true) + 10_000_000_000; !\array_key_exists('insert', $results) && hrtime(true) < $until;) {
                self::sleep(0.01);
            }
            $connection->close();
        });
        ksort($results);
        self::assertSame(['first' => 1, 'insert' => 1, 'open' => true], $results);
    }

    public function testAFiberWaitingWithTheReadsPausedWakesForARequestAndForRoomAnotherFiberMakes(): void
    {
        $results = [];
        self::concurrently(function () use (&$results): void {
            $connection = Connection::connect($this->engine->url(), new ConnectionOptions(heartbeatInterval: 0.0, cancelGrace: 1.0, subscriptionBuffer: 1, waiter: $this->waiter));
            $full = $connection->subscribe('SUBSCRIBE TO [Shop].[Orders]');
            $other = $connection->subscribe('SUBSCRIBE TO [Shop].[Products]');
            $this->engine->push(Harness::changeNotification('sub_1', 1));
            EventLoop::queue(function () use ($connection, $full, &$results): void {
                // The first fiber now waits for sub_2, the reads paused by the notification sub_1 holds unread.
                self::sleep(0.1);
                $started = hrtime(true);
                $results['insert'] = $connection->execute('INSERT', timeout: 1.0)->affectedCount;
                $results['prompt'] = (hrtime(true) - $started) / 1e9 < 0.5;
                $drained = $full->next(0.0);
                $results['full'] = $drained instanceof ChangeNotification ? $drained->key : null;
                $this->engine->push(Harness::changeNotification('sub_2', 2));
            });
            $notification = $other->next(2.0);
            $results['other'] = $notification instanceof ChangeNotification ? $notification->key : null;
            $connection->close();
        });
        self::assertSame(['insert' => 1, 'prompt' => true, 'full' => 1, 'other' => 2], $results);
    }
}
