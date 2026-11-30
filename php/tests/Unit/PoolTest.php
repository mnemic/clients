<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\Exception\CancelledException;
use Mnemic\Exception\InvalidOperationException;
use Mnemic\Exception\PoolExhaustedException;
use Mnemic\PoolOptions;
use Mnemic\Tests\Support\EngineTestCase;

/**
 * The pool's lease guarantees: a session that holds state is reset on its return and one whose reset fails closed, a
 * connection given back with a request awaiting its answer closed, a reused one probed unless its server spoke
 * recently, an ended one never leased again; a lease that gives out no handle to its connection and, once given back,
 * refuses what it reports as it refuses its statements; idle eviction, exhaustion and closing.
 */
final class PoolTest extends EngineTestCase
{
    private function poolOptions(int $maxConnections = 4, float $healthCheckBypass = 0.5, float $idleTimeout = 300.0, float $evictionInterval = 60.0, float $healthCheckTimeout = 0.2): PoolOptions
    {
        return new PoolOptions(
            $this->options(),
            maxConnections: $maxConnections,
            idleTimeout: $idleTimeout,
            healthCheckBypass: $healthCheckBypass,
            healthCheckTimeout: $healthCheckTimeout,
            evictionInterval: $evictionInterval,
        );
    }

    public function testASessionThatHoldsStateIsResetOnItsReturnAndOneThatHoldsNoneIsNot(): void
    {
        $pool = $this->pool($this->poolOptions());
        $lease = $pool->acquire();
        $lease->execute('INSERT');
        $lease->release();
        self::assertSame(0, $this->engine->resets);
        $lease = $pool->acquire();
        $lease->execute('SET STATEMENT TIMEOUT 5');
        $lease->release();
        // Giving back reads nothing: the reset is written, and the connection comes back once the pool read its answer.
        self::assertSame([0, 1], [$pool->stats()->idle, $pool->stats()->returning]);
        $lease = $pool->acquire();
        self::assertSame(1, $this->engine->resets);
        self::assertTrue($lease->sessionState()->isEmpty());
        $lease->release();
        self::assertSame(1, $this->engine->connects);
        $pool->close();
    }

    public function testAConnectionWhoseResetFailsIsClosed(): void
    {
        $pool = $this->pool($this->poolOptions());
        $lease = $pool->acquire();
        $lease->execute('SET STATEMENT TIMEOUT 5');
        $this->engine->failReset = true;
        $lease->release();
        self::assertSame(0, $pool->stats()->idle);
        $pool->acquire()->release();
        self::assertSame(2, $this->engine->connects);
        $pool->close();
    }

    public function testAConnectionGivenBackWithARequestAwaitingItsAnswerIsClosed(): void
    {
        $pool = $this->pool($this->poolOptions());
        $lease = $pool->acquire();
        $rows = $lease->query('STREAM');
        $lease->release();
        self::assertSame(0, $pool->stats()->idle);
        unset($rows);
        $pool->acquire()->release();
        self::assertSame(2, $this->engine->connects);
        $pool->close();
    }

    public function testAReusedConnectionIsProbedUnlessItsServerSpokeRecentlyAndReplacedWhenTheProbeFails(): void
    {
        $pool = $this->pool($this->poolOptions(healthCheckBypass: 0.0));
        $pool->acquire()->release();
        $pool->acquire()->release();
        self::assertSame(1, $this->engine->pings);
        $this->engine->mutePings = true;
        $pool->acquire()->release();
        self::assertSame(2, $this->engine->connects);
        $pool->close();

        $this->engine->reset();
        $quiet = $this->pool($this->poolOptions(healthCheckBypass: 10.0));
        $quiet->acquire()->release();
        $quiet->acquire()->release();
        self::assertSame(0, $this->engine->pings);
        $quiet->close();
    }

    public function testAConnectionWhoseSessionEndedIsNeverLeasedAgain(): void
    {
        $pool = $this->pool($this->poolOptions());
        $lease = $pool->acquire();
        try {
            $lease->execute('TERMINATE');
        } catch (\Mnemic\Exception\SessionTerminatedException) {
            $lease->release();
        }
        self::assertSame(0, $pool->stats()->idle);
        self::assertSame(1, $pool->execute('INSERT')->affectedCount);
        self::assertSame(2, $this->engine->connects);
        $pool->close();
    }

    public function testAnAcquireThatNoOtherFiberCouldEndFailsAtOnceWhenEveryConnectionIsLeased(): void
    {
        $pool = $this->pool($this->poolOptions(maxConnections: 1));
        $lease = $pool->acquire();
        try {
            $pool->acquire(5.0);
            self::fail('A second acquire of a pool of one was leased.');
        } catch (PoolExhaustedException $error) {
            self::assertSame(1, $error->maxConnections);
            self::assertLessThan(1.0, $error->waited);
        }
        $lease->release();
        $pool->acquire()->release();
        $pool->close();
    }

    public function testIdleConnectionsCloseOnceTheirIdleTimeoutPassed(): void
    {
        $pool = $this->pool($this->poolOptions(idleTimeout: 0.05, evictionInterval: 0.05));
        $pool->acquire()->release();
        usleep(120_000);
        $pool->acquire()->release();
        self::assertSame(2, $this->engine->connects);
        $pool->close();
    }

    public function testAReleasedLeaseRefusesStatementsAndAClosedPoolAcquires(): void
    {
        $pool = $this->pool($this->poolOptions());
        $lease = $pool->acquire();
        $lease->release();
        $lease->release();
        try {
            $lease->execute('INSERT');
            self::fail('A released lease ran a statement.');
        } catch (InvalidOperationException) {
            $pool->close();
        }
        $this->expectException(InvalidOperationException::class);
        $pool->acquire();
    }

    /**
     * A lease gives out no handle to its connection: it reports the session's state, whether the session holds state
     * the pool resets, the database, the schema level and the server's release itself, and once given back refuses each
     * report as it refuses every statement, a ping and a reset, answering only whether it can still run anything, which
     * it then cannot, as it cannot once its connection ended while it was held.
     */
    public function testALeaseReportsItsSessionAndOnceGivenBackRefusesEveryReportButWhetherItCanRun(): void
    {
        $pool = $this->pool($this->poolOptions());
        $lease = $pool->acquire();
        $handles = [];
        foreach ((new \ReflectionClass($lease))->getMethods(\ReflectionMethod::IS_PUBLIC) as $method) {
            if ($method->getReturnType() instanceof \ReflectionNamedType && $method->getReturnType()->getName() === \Mnemic\Connection::class) {
                $handles[] = $method->getName();
            }
        }
        self::assertSame([], $handles, 'a lease gives out no handle to its connection');
        self::assertSame(['shop', '0.0.0-engine', 0, true, false, false], [
            $lease->database(),
            $lease->serverVersion(),
            $lease->schemaLevel(),
            $lease->sessionState()->isEmpty(),
            $lease->holdsSessionState(),
            $lease->isClosed(),
        ]);
        $lease->execute('SET STATEMENT TIMEOUT 5');
        self::assertSame([false, true], [$lease->sessionState()->isEmpty(), $lease->holdsSessionState()]);
        $lease->release();
        self::assertTrue($lease->isClosed());
        $refused = [];
        foreach ([
            'sessionState' => static fn(): mixed => $lease->sessionState(),
            'holdsSessionState' => static fn(): mixed => $lease->holdsSessionState(),
            'database' => static fn(): mixed => $lease->database(),
            'schemaLevel' => static fn(): mixed => $lease->schemaLevel(),
            'serverVersion' => static fn(): mixed => $lease->serverVersion(),
            'ping' => static fn(): mixed => $lease->ping(1.0),
            'reset' => static function () use ($lease): void {
                $lease->reset(1.0);
            },
        ] as $name => $call) {
            try {
                $call();
            } catch (InvalidOperationException) {
                $refused[] = $name;
            }
        }
        self::assertSame(['sessionState', 'holdsSessionState', 'database', 'schemaLevel', 'serverVersion', 'ping', 'reset'], $refused);

        $held = $pool->acquire();
        try {
            $held->execute('TERMINATE');
        } catch (\Mnemic\Exception\SessionTerminatedException) {
        }
        self::assertSame([false, true], [$held->isReleased(), $held->isClosed()], 'a lease whose connection ended can run nothing');
        $held->release();
        $pool->close();
    }

    /**
     * A transaction begun on a lease ends with it: the pool's reset rolls it back, and once given back its statements
     * and its `COMMIT` are refused, and its `rollback`, and its destructor, send nothing, so the next holder's session
     * on the same connection sees none of it.
     */
    public function testATransactionBegunOnALeaseSendsNothingOnceTheLeaseWasGivenBack(): void
    {
        $pool = $this->pool($this->poolOptions(maxConnections: 1));
        $lease = $pool->acquire();
        $transaction = $lease->begin();
        $transaction->execute('INSERT 1');
        $lease->release();
        $next = $pool->acquire();
        $next->execute('BEGIN TRANSACTION');
        $sent = \count($this->engine->texts);
        foreach ([
            'a statement' => static fn() => $transaction->execute('INSERT 2'),
            'a query' => static fn() => $transaction->query('FROM [A].[B]'),
            'its COMMIT' => static fn() => $transaction->commit(),
        ] as $what => $call) {
            try {
                $call();
                self::fail("The transaction of a lease given back ran {$what}.");
            } catch (InvalidOperationException $refused) {
                self::assertStringContainsString('lease was released', $refused->getMessage(), $what);
            }
        }
        self::assertFalse($transaction->isActive());
        $transaction->rollback();
        unset($transaction);
        self::assertCount($sent, $this->engine->texts, "the next holder's session saw none of it");
        self::assertTrue($next->sessionState()->holdsTransaction(), "the next holder's transaction runs on");
        self::assertSame(1, $this->engine->connects);
        self::assertSame(1, $this->engine->resets);
        $next->execute('ROLLBACK');
        $next->release();
        $pool->close();
    }

    /**
     * A transaction keeps the lease it was begun on, so a lease nothing else holds is given back only with the
     * transaction: its statements run on the lease's session, never on a connection already back in the pool.
     */
    public function testATransactionKeepsTheLeaseItWasBegunOn(): void
    {
        $pool = $this->pool($this->poolOptions(maxConnections: 1));
        $transaction = $pool->acquire()->begin();
        self::assertSame(1, $pool->stats()->leased);
        $transaction->execute('INSERT 1');
        $transaction->commit();
        self::assertSame(['BEGIN TRANSACTION', 'INSERT 1', 'COMMIT'], $this->engine->texts);
        unset($transaction);
        self::assertSame(0, $pool->stats()->leased);
        $pool->close();
    }

    /**
     * A transaction function on a lease given back while its work runs sends nothing more and runs no further
     * attempt: its statements and its `COMMIT` are refused, no `ROLLBACK` is sent, and it throws the failure that
     * decided the attempt, the `COMMIT`'s refusal when no statement failed.
     */
    public function testATransactionFunctionOnALeaseEndsWithTheLease(): void
    {
        foreach ([false, true] as $conflict) {
            $this->engine->reset();
            $this->engine->conflicts = $conflict ? 5 : 0;
            $pool = $this->pool($this->poolOptions(maxConnections: 1));
            $lease = $pool->acquire();
            $attempts = 0;
            try {
                $lease->runTransaction(static function (\Mnemic\Transaction $transaction) use ($lease, &$attempts): int {
                    $attempts++;
                    try {
                        $transaction->execute('CONFLICT');
                    } catch (\Mnemic\Exception\ServerException) {
                        // The work goes on; the statement's failure still decides the attempt.
                    }
                    $lease->release();
                    try {
                        $transaction->execute('INSERT 1');
                        self::fail('A statement of the work ran after its lease was given back.');
                    } catch (InvalidOperationException) {
                    }
                    return 0;
                });
                self::fail('The transaction function of a lease given back committed.');
            } catch (\Mnemic\Exception\ServerException $failure) {
                self::assertTrue($conflict, 'only the caught Conflict decides: ' . $failure->getMessage());
                self::assertSame('TX_CONFLICT_FWW', $failure->errorCode);
            } catch (InvalidOperationException $refused) {
                self::assertFalse($conflict, "the COMMIT's refusal decides only when no statement failed");
            }
            self::assertSame(1, $attempts);
            $pool->execute('INSERT 3');
            self::assertSame(['BEGIN TRANSACTION', 'CONFLICT', 'INSERT 3'], $this->engine->texts);
            self::assertSame(1, $this->engine->connects);
            $pool->close();
        }
    }

    public function testThePoolsOwnCallsLeaseForTheirLife(): void
    {
        $pool = $this->pool($this->poolOptions());
        self::assertSame(1, $pool->execute('INSERT')->affectedCount);
        $rows = $pool->query('FROM [a].[b]');
        self::assertSame(1, $pool->stats()->leased);
        self::assertCount(3, $rows->toList());
        self::assertSame(0, $pool->stats()->leased);
        self::assertCount(2, $pool->batch(['INSERT', 'INSERT']));
        self::assertSame([], $pool->batch([]));
        self::assertSame(7, $pool->runTransaction(static fn(\Mnemic\Transaction $transaction): int => ($transaction->execute('INSERT')->affectedCount ?? 0) + 6));
        self::assertSame(0, $pool->stats()->leased);
        self::assertSame(1, $this->engine->connects);
        $pool->close();
    }

    /**
     * Rows stopped early give their lease back once their answer was read, by `outcome`; rows also dropped give it
     * back at once, their answer pending, which closes the connection, since their destructor reads nothing.
     */
    public function testRowsStoppedEarlyGiveTheirLeaseBack(): void
    {
        $pool = $this->pool($this->poolOptions());
        $rows = $pool->query('PREFIX');
        foreach ($rows as $row) {
            self::assertSame(1, $row['Id']);
            break;
        }
        self::assertSame(1, $pool->stats()->leased);
        try {
            $rows->outcome();
            self::fail('A query stopped early reported an outcome.');
        } catch (CancelledException) {
            // A query's rows stopped early are its cancellation.
        }
        self::assertSame([0, 1], [$pool->stats()->leased, $pool->stats()->idle]);
        foreach ($pool->query('PREFIX') as $row) {
            self::assertSame(1, $row['Id']);
            break;
        }
        self::assertSame([0, 0], [$pool->stats()->leased, $pool->stats()->idle]);
        self::assertSame(1, $pool->execute('INSERT')->affectedCount);
        self::assertSame(2, $this->engine->connects);
        $pool->close();
    }
}
