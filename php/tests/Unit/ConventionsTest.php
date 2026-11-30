<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\CancelHandle;
use Mnemic\Connection;
use Mnemic\ConnectionOptions;
use Mnemic\ErrorClass;
use Mnemic\Exception\CancelledException;
use Mnemic\Exception\ConflictException;
use Mnemic\Exception\ConnectionLostException;
use Mnemic\Exception\RollbackFailedException;
use Mnemic\Exception\ServerException;
use Mnemic\Exception\UserException;
use Mnemic\Exception\ValueException;
use Mnemic\Pool;
use Mnemic\PoolOptions;
use Mnemic\RetryPolicy;
use Mnemic\Telemetry\ErrorType;
use Mnemic\Tests\Support\EngineTestCase;
use Mnemic\Tests\Support\Harness;
use Mnemic\Tests\Support\RecordingTelemetry;
use Mnemic\Transaction;
use Mnemic\TransactionOptions;

/**
 * The rules every client follows, as `conventions.md` states them and the other clients' convention tests hold them:
 * the defaults; the failure that decides a transaction's attempt, what runs again and where, the `ROLLBACK` sent only
 * while the session holds the transaction and what stops the retries; an empty batch; and the `error.type` of each
 * failure the server did not answer, from the paths that produce it.
 */
final class ConventionsTest extends EngineTestCase
{
    private static function quick(): TransactionOptions
    {
        return new TransactionOptions(null, new RetryPolicy(5, 0.001, 0.002));
    }

    /** The engine's connection the client opened last. */
    private function lastEngineConnection(): \Mnemic\Tests\Support\EngineConnection
    {
        $connections = $this->engine->connections;
        self::assertNotSame([], $connections);
        return $connections[\count($connections) - 1];
    }

    /** End the session the engine serves last, by closing its connection, after a SessionTerminated notice if asked. */
    private function endSession(bool $notice): void
    {
        $connection = $this->lastEngineConnection();
        if ($notice) {
            $connection->send(Harness::sessionTerminated());
        }
        $connection->close();
    }

    /**
     * Run `$work` as a transaction function on a pool of one connection, counting its runs.
     *
     * @param \Closure(Transaction, int): mixed $work the transaction and the run's number
     *
     * @return array{int, ?\Throwable} the runs, and the failure the function threw
     */
    private function runPooled(\Closure $work, ?Pool $pool = null): array
    {
        $pool ??= $this->pool(new PoolOptions($this->options(), maxConnections: 1));
        $runs = 0;
        $failure = null;
        try {
            $pool->runTransaction(static function (Transaction $transaction) use ($work, &$runs): mixed {
                $runs++;
                return $work($transaction, $runs);
            }, self::quick());
        } catch (\Throwable $error) {
            $failure = $error;
        }
        $pool->close();
        return [$runs, $failure];
    }

    public function testTheDefaultsAreTheConventions(): void
    {
        $connection = new ConnectionOptions();
        $pool = new PoolOptions();
        $retry = new RetryPolicy();
        $defaults = [
            'opening a TCP connection' => [$connection->connectTimeout, 5.0],
            'the TLS handshake' => [$connection->tlsHandshakeTimeout, 10.0],
            'the Connect answer' => [$connection->connectAnswerTimeout, 30.0],
            'heartbeat' => [$connection->heartbeatInterval, 20.0],
            'cancellation grace' => [$connection->cancelGrace, 5.0],
            'rows held after a cancel' => [$connection->cancelledRowBytes, 1_048_576],
            'unread notifications' => [$connection->subscriptionBuffer, 1024],
            'pool size' => [$pool->maxConnections, 16],
            'pool idle time' => [$pool->idleTimeout, 300.0],
            'pool idle check' => [$pool->evictionInterval, 60.0],
            'pool wait' => [$pool->acquireTimeout, 10.0],
            'pool probe bypass' => [$pool->healthCheckBypass, 0.5],
            'pool probe timeout' => [$pool->healthCheckTimeout, 2.0],
            'pool reset' => [$pool->resetTimeout, 5.0],
            'transaction attempts' => [$retry->maxAttempts, 5],
            'first retry ceiling' => [$retry->initialDelay, 0.02],
            'largest retry ceiling' => [$retry->maxDelay, 1.0],
        ];
        foreach ($defaults as $setting => [$value, $convention]) {
            self::assertSame($convention, $value, $setting);
        }
        self::assertTrue($pool->healthCheck);
    }

    public function testTheFirstStatementFailureDecidesWhetherTheFunctionCaughtItOrNot(): void
    {
        // A conflict the function caught and wrapped in a failure of its own runs again.
        $connection = $this->connect();
        $this->engine->conflicts = 1;
        $runs = 0;
        $connection->runTransaction(static function (Transaction $transaction) use (&$runs): void {
            $runs++;
            try {
                $transaction->execute('CONFLICT');
            } catch (ConflictException) {
                throw new \RuntimeException('The application\'s own failure.');
            }
        }, self::quick());
        self::assertSame(2, $runs);
        // Without a failed statement the function's own failure decides by what it is: a conflict runs it again on the
        // same connection, and any other failure of its own nothing.
        $runs = 0;
        $connection->runTransaction(static function () use (&$runs): void {
            $runs++;
            if ($runs === 1) {
                throw ServerException::of('Conflict.', ErrorClass::Conflict, 'TX_CONFLICT_FWW');
            }
        }, self::quick());
        self::assertSame([2, 1], [$runs, $this->engine->connects]);
        $runs = 0;
        $failure = null;
        try {
            $connection->runTransaction(static function (Transaction $transaction) use (&$runs): void {
                $runs++;
                if ($transaction->isActive()) {
                    throw ServerException::of('Missing.', ErrorClass::User, 'COLLECTION_NOT_FOUND');
                }
            }, self::quick());
        } catch (UserException $error) {
            $failure = $error;
        }
        self::assertNotNull($failure);
        self::assertSame(1, $runs);
    }

    public function testAQuerysConflictDecidesOverALaterFailureWhetherItsRowsWereReadOrNot(): void
    {
        foreach (['rows read, a later failure caught' => [true, false], 'rows unread, a later failure returned' => [false, true]] as $case => [$read, $returned]) {
            $this->engine->reset();
            $connection = $this->connect();
            $this->engine->conflicts = 1;
            $runs = 0;
            $connection->runTransaction(static function (Transaction $transaction) use (&$runs, $read, $returned): void {
                $runs++;
                $rows = $transaction->query('ROWSCONFLICT');
                if ($read) {
                    try {
                        self::assertCount(1, $rows->toList());
                    } catch (ConflictException) {
                        // The rows ended in the conflict, which stays the transaction's failure.
                    }
                }
                if ($runs > 1) {
                    return;
                }
                try {
                    $transaction->execute('FAIL');
                } catch (UserException $error) {
                    if ($returned) {
                        throw $error;
                    }
                }
            }, self::quick());
            self::assertSame(2, $runs, $case);
            $connection->close();
        }
    }

    public function testOnAPoolTheFirstStatementFailureDecidesWhereTheFunctionRunsAgain(): void
    {
        $cases = [
            'a caught User error, then the end of the session' => [0, static function (Transaction $transaction): void {
                try {
                    $transaction->execute('FAIL');
                } catch (UserException) {
                }
                $transaction->execute('DROP');
            }, 1],
            'a caught conflict, then the end of the session' => [1, static function (Transaction $transaction): void {
                try {
                    $transaction->execute('CONFLICT');
                } catch (ConflictException) {
                }
                $transaction->execute('DROP');
            }, 2],
            'the end of the session, caught, then the function\'s own failure' => [0, static function (Transaction $transaction): void {
                try {
                    $transaction->execute('DROP');
                } catch (ConnectionLostException) {
                }
                throw new \RuntimeException('The application\'s own failure.');
            }, 2],
            'a statement a SessionTerminated notice failed, caught, then the function\'s own failure' => [0, static function (Transaction $transaction): void {
                try {
                    $transaction->execute('TERMINATE');
                } catch (\Mnemic\Exception\SessionTerminatedException) {
                }
                throw new \RuntimeException('The application\'s own failure.');
            }, 2],
            'a connection\'s failure no statement of the transaction had' => [0, static function (): void {
                throw new ConnectionLostException('Another connection ended.');
            }, 1],
        ];
        foreach ($cases as $case => [$conflicts, $work, $expected]) {
            $this->engine->reset();
            $this->engine->conflicts = $conflicts;
            [$runs, $failure] = $this->runPooled(static function (Transaction $transaction, int $run) use ($work): void {
                if ($run === 1) {
                    $work($transaction);
                }
            });
            self::assertSame($expected, $runs, $case);
            self::assertSame($expected === 1, $failure !== null, $case . ': ' . ($failure?->getMessage() ?? 'no failure'));
        }
    }

    public function testAStatementRefusedBecauseTheConnectionEndedReportsThatEnd(): void
    {
        $own = new \RuntimeException('The application\'s own failure.');
        foreach ([false, true] as $notice) {
            $cases = [
                'returned' => [static function (Transaction $transaction): void {
                    $transaction->execute('INSERT 2');
                }, 2, null],
                'caught, then a failure of the function\'s own' => [static function (Transaction $transaction) use ($own): void {
                    try {
                        $transaction->execute('INSERT 2');
                    } catch (\Throwable) {
                    }
                    throw $own;
                }, 1, $own],
                'caught, then the COMMIT' => [static function (Transaction $transaction): void {
                    try {
                        $transaction->execute('INSERT 2');
                    } catch (\Throwable) {
                    }
                }, 2, null],
            ];
            foreach ($cases as $case => [$work, $expected, $thrown]) {
                $this->engine->reset();
                [$runs, $failure] = $this->runPooled(function (Transaction $transaction, int $run) use ($work, $notice): void {
                    $transaction->execute('INSERT 1');
                    if ($run > 1) {
                        return;
                    }
                    $this->endSession($notice);
                    $work($transaction);
                });
                $label = ($notice ? 'a notice, ' : 'a close, ') . $case;
                self::assertSame($expected, $runs, $label);
                self::assertSame($thrown, $failure, $label);
            }
        }
    }

    public function testAStatementRefusedForWhatItHoldsIsTheFunctionsOwnFailureAlsoOnceTheConnectionEnded(): void
    {
        $cases = [
            'a value no parameter carries' => ['bad' => new \stdClass()],
            'text that is not strict UTF-8' => ['bad' => "\xFF"],
            'a statement too long for one frame' => ['bad' => str_repeat('x', 17 << 20)],
        ];
        foreach ($cases as $case => $parameters) {
            $this->engine->reset();
            [$runs, $failure] = $this->runPooled(function (Transaction $transaction, int $run) use ($parameters): void {
                if ($run === 1) {
                    $this->endSession(false);
                }
                $transaction->execute('INSERT @bad', $parameters);
            });
            self::assertInstanceOf(ValueException::class, $failure, $case);
            self::assertSame(['Refused', null], ErrorType::of($failure), $case);
            self::assertSame([1, 1], [$runs, $this->engine->connects], $case);
        }
    }

    public function testAConflictWhoseConnectionThenEndedIsReportedByAConnectionWithoutABeginOnTheEndedOne(): void
    {
        $connection = $this->connect();
        $this->engine->conflicts = 1;
        $runs = 0;
        try {
            $connection->runTransaction(static function (Transaction $transaction) use (&$runs): void {
                $runs++;
                try {
                    $transaction->execute('CONFLICT');
                } catch (ConflictException) {
                }
                try {
                    $transaction->execute('DROP');
                } catch (ConnectionLostException) {
                }
            }, self::quick());
            self::fail('A conflict whose connection ended ran again on it or committed.');
        } catch (ConflictException $error) {
            self::assertSame('TX_CONFLICT_FWW', $error->errorCode);
        }
        self::assertSame(1, $runs);
        self::assertSame(['BEGIN', 'CONFLICT', 'DROP'], $this->engine->commands());
    }

    public function testAQueryCancelledToAPrefixFailedNothingSoAFunctionThatCatchesItCommits(): void
    {
        $connection = $this->connect();
        $runs = 0;
        $connection->runTransaction(static function (Transaction $transaction) use (&$runs): void {
            $runs++;
            $cancel = new CancelHandle();
            $rows = $transaction->query('PREFIX', cancel: $cancel);
            $cancel->cancel();
            try {
                self::assertSame([], $rows->toList());
            } catch (CancelledException) {
                // The rows the server ended as a prefix of the cancelled query.
            }
        }, self::quick());
        self::assertSame(1, $runs);
        self::assertContains('COMMIT', $this->engine->commands());
    }

    public function testAWrittenRollbackTheEndOfTheSessionFailedStopsAPoolToo(): void
    {
        $this->engine->conflicts = 5;
        $this->engine->rollbackDrops = 1;
        [$runs, $failure] = $this->runPooled(static function (Transaction $transaction): void {
            $transaction->execute('CONFLICT');
        }, $this->pool());
        self::assertInstanceOf(RollbackFailedException::class, $failure);
        self::assertInstanceOf(ConflictException::class, $failure->failure);
        self::assertSame([ErrorClass::Conflict, 'TX_CONFLICT_FWW'], [$failure->errorClass, $failure->errorCode]);
        self::assertInstanceOf(ConnectionLostException::class, $failure->rollback);
        self::assertSame([1, 1], [$runs, $this->engine->connects]);
    }

    public function testNoRollbackIsSentOnceTheSessionHoldsNoTransaction(): void
    {
        // A COMMIT refused with a conflict ended the transaction.
        $connection = $this->connect();
        $this->engine->conflicts = 1;
        $connection->runTransaction(static fn(Transaction $transaction) => $transaction->execute('INSERT'), self::quick());
        self::assertSame(['BEGIN', 'INSERT', 'COMMIT', 'BEGIN', 'INSERT', 'COMMIT'], $this->engine->commands());
        // A session that ended, by the connection's end or a SessionTerminated notice, rolled it back.
        foreach (['DROP', 'TERMINATE'] as $end) {
            $this->engine->reset();
            [$runs, $failure] = $this->runPooled(static function (Transaction $transaction, int $run) use ($end): void {
                $transaction->execute($run === 1 ? $end : 'INSERT');
            }, $this->pool());
            self::assertNull($failure, $end);
            self::assertSame(2, $runs, $end);
            self::assertSame(['BEGIN', $end, 'BEGIN', 'INSERT', 'COMMIT'], $this->engine->commands(), $end);
        }
    }

    public function testARefusalTheFunctionCatchesAbortsNothingAndOneItReturnsIsRefused(): void
    {
        $connection = $this->connect();
        $runs = 0;
        try {
            $connection->runTransaction(static function (Transaction $transaction) use (&$runs): void {
                $runs++;
                $transaction->execute('INSERT @bad', ['bad' => []]);
            }, self::quick());
            self::fail('A statement the client cannot send was sent.');
        } catch (ValueException $error) {
            self::assertSame(['Refused', null], ErrorType::of($error));
            self::assertSame(1, $runs);
        }
        $long = str_repeat('x', 17 << 20);
        foreach ([false, true] as $caught) {
            $this->engine->reset();
            [$runs, $failure] = $this->runPooled(static function (Transaction $transaction) use ($long, $caught): void {
                try {
                    $transaction->execute('INSERT @s', ['s' => $long]);
                } catch (ValueException $error) {
                    if (!$caught) {
                        throw $error;
                    }
                    $transaction->execute('INSERT');
                }
            }, $this->pool());
            self::assertSame([1, 1], [$runs, $this->engine->connects]);
            self::assertSame($caught ? ['BEGIN', 'INSERT', 'COMMIT'] : ['BEGIN', 'ROLLBACK'], $this->engine->commands());
            self::assertSame($caught ? null : ['Refused', null], $failure === null ? null : ErrorType::of($failure));
        }
    }

    public function testARollbackCleanupFailureFromAnyStatementStopsTheRetries(): void
    {
        $connection = $this->connect();
        $this->engine->conflicts = 1;
        $runs = 0;
        try {
            $connection->runTransaction(static function (Transaction $transaction) use (&$runs): void {
                $runs++;
                try {
                    $transaction->execute('CONFLICT');
                } catch (ConflictException) {
                }
                try {
                    $transaction->execute('CLEANUP');
                } catch (ServerException) {
                }
            }, self::quick());
            self::fail('A ROLLBACK_CLEANUP_FAILED after a conflict was retried past.');
        } catch (ConflictException) {
            self::assertSame(1, $runs);
        }
    }

    /**
     * A statement on a connection that already ended reports how it ended: the notice's error after a SessionTerminated
     * notice, whatever came after it; `ProtocolFault` after a fault; `Timeout` after the client closed it for a bound;
     * and `ConnectionFailed` after any other end.
     */
    public function testAStatementOnAConnectionThatEndedReportsHowItEnded(): void
    {
        $cases = [
            'a fault' => [function (Connection $connection): void {
                $this->engine->push(Harness::pong('x'));
                try {
                    $connection->execute('INSERT');
                } catch (\Throwable) {
                }
            }, ['ProtocolFault', null]],
            'a cancellation grace that passed' => [static function (Connection $connection): void {
                try {
                    $connection->execute('DEAF', timeout: 0.05);
                } catch (ConnectionLostException) {
                }
            }, ['Timeout', null]],
            'a reset not answered in time' => [static function (Connection $connection): void {
                $rows = $connection->query('STREAM');
                try {
                    $connection->reset(0.05);
                } catch (\Mnemic\Exception\ConnectionClosedException) {
                }
                unset($rows);
            }, ['Timeout', null]],
            'a reset the server refused' => [function (Connection $connection): void {
                $this->engine->failReset = true;
                try {
                    $connection->reset();
                } catch (ServerException) {
                }
            }, ['ConnectionFailed', null]],
            'a written ROLLBACK the server answered with an error' => [function (Connection $connection): void {
                $this->engine->rollbackFailures = 1;
                $transaction = $connection->begin();
                try {
                    $transaction->rollback();
                } catch (ServerException) {
                }
            }, ['ConnectionFailed', null]],
            "the stream's end" => [static function (Connection $connection): void {
                try {
                    $connection->execute('DROP');
                } catch (ConnectionLostException) {
                }
            }, ['ConnectionFailed', null]],
            "the application's close" => [static function (Connection $connection): void {
                $connection->close();
            }, ['ConnectionFailed', null]],
            'a SessionTerminated notice' => [static function (Connection $connection): void {
                try {
                    $connection->execute('TERMINATE');
                } catch (\Mnemic\Exception\SessionTerminatedException) {
                }
            }, ['Cancellation/SESSION_TERMINATED', 'SESSION_TERMINATED']],
            "a SessionTerminated notice, then the application's close" => [static function (Connection $connection): void {
                try {
                    $connection->execute('TERMINATE');
                } catch (\Mnemic\Exception\SessionTerminatedException) {
                }
                $connection->close();
            }, ['Cancellation/SESSION_TERMINATED', 'SESSION_TERMINATED']],
        ];
        foreach ($cases as $case => [$end, $expected]) {
            $this->engine->reset();
            $telemetry = new RecordingTelemetry();
            $connection = $this->connect($this->options(cancelGrace: 0.1, telemetry: $telemetry));
            $end($connection);
            self::assertTrue($connection->isClosed(), $case);
            $failure = null;
            try {
                $connection->execute('INSERT');
            } catch (\Throwable $error) {
                $failure = $error;
            }
            self::assertNotNull($failure, $case);
            self::assertSame($expected, ErrorType::of($failure), $case);
            $last = $telemetry->ended[\count($telemetry->ended) - 1];
            self::assertSame(['INSERT', $expected[0], $expected[1]], [$last[0]->name, $last[1], $last[2]], $case);
        }
    }

    public function testAnEmptyBatchSendsNothingAndIsReportedAsABatchOfSizeZero(): void
    {
        $telemetry = new RecordingTelemetry();
        $connection = $this->connect($this->options(telemetry: $telemetry));
        self::assertSame([], $connection->batch([]));
        self::assertSame([], $this->engine->texts);
        self::assertCount(1, $telemetry->ended);
        [$operation, $type] = $telemetry->ended[0];
        self::assertSame(['BATCH', 0, null, null], [$operation->name, $operation->batchSize, $operation->text, $type]);
    }

    /**
     * A pool leases no connection for an empty batch, so it returns the empty list also when every connection is
     * leased or the pool is closed, while a lease given back refuses one; a statement, a batch or a transaction function
     * the pool leases no connection for is an operation all the same, the function's its unsent `BEGIN TRANSACTION`,
     * `PoolExhausted` for a pool that leased none and `Refused` for one the application closed.
     */
    public function testAPoolsOperationWithoutAConnectionIsOneAndAnEmptyBatchLeasesNone(): void
    {
        $telemetry = new RecordingTelemetry();
        $pool = $this->pool(new PoolOptions($this->options(telemetry: $telemetry), maxConnections: 1));
        $held = $pool->acquire();
        $runs = 0;
        $work = static function () use (&$runs): int {
            return ++$runs;
        };
        $attempts = [
            static fn(): mixed => $pool->execute('INSERT'),
            static fn(): mixed => $pool->batch(['INSERT 1', 'INSERT 2']),
            static fn(): mixed => $pool->runTransaction($work),
        ];
        self::assertSame([], $pool->batch([]));
        foreach ($attempts as $attempt) {
            try {
                $attempt();
                self::fail('A pool without a connection ran a statement.');
            } catch (\Mnemic\Exception\PoolExhaustedException) {
                // Every connection is leased.
            }
        }
        $held->release();
        try {
            $held->batch([]);
            self::fail('A lease given back ran an empty batch.');
        } catch (\Mnemic\Exception\InvalidOperationException) {
            // The lease belongs to the pool again.
        }
        $pool->close();
        self::assertSame([], $pool->batch([]));
        foreach ($attempts as $attempt) {
            try {
                $attempt();
                self::fail('A closed pool ran a statement.');
            } catch (\Mnemic\Exception\InvalidOperationException) {
                // The pool is closed.
            }
        }
        self::assertSame(0, $runs);
        self::assertSame([], $this->engine->texts);
        self::assertSame([
            'BATCH ok',
            'INSERT PoolExhausted',
            'BATCH INSERT PoolExhausted',
            'BEGIN PoolExhausted',
            'BATCH Refused',
            'BATCH ok',
            'INSERT Refused',
            'BATCH INSERT Refused',
            'BEGIN Refused',
        ], $telemetry->summary());
    }

    /**
     * A connection that used every request identifier has not ended but takes no further request: a statement on it
     * is refused, `Refused`, and a transaction function whose statement it refused runs nothing again, also on a pool.
     */
    public function testUsedUpRequestIdentifiersAreRefusedAndRunNoTransactionAgain(): void
    {
        $next = new \ReflectionProperty(\Mnemic\Protocol\ClientProtocol::class, 'nextId');
        $connection = $this->connect();
        $next->setValue($connection->link()->core, \Mnemic\Protocol\ClientProtocol::MAX_REQUEST_ID + 1);
        try {
            $connection->execute('INSERT');
            self::fail('A connection without request identifiers sent a statement.');
        } catch (\Mnemic\Exception\InvalidOperationException $error) {
            self::assertSame(['Refused', null], ErrorType::of($error));
        }
        $this->engine->reset();
        $pool = $this->pool();
        $lease = $pool->acquire();
        // The BEGIN takes the last identifier, so the statement after it finds none.
        $leased = (new \ReflectionProperty(\Mnemic\Lease::class, 'connection'))->getValue($lease);
        self::assertInstanceOf(\Mnemic\Connection::class, $leased);
        $next->setValue($leased->link()->core, \Mnemic\Protocol\ClientProtocol::MAX_REQUEST_ID);
        $lease->release();
        [$runs, $failure] = $this->runPooled(static function (Transaction $transaction): void {
            $transaction->execute('INSERT');
        }, $pool);
        self::assertInstanceOf(\Mnemic\Exception\InvalidOperationException::class, $failure);
        self::assertSame(['Refused', null], ErrorType::of($failure));
        self::assertSame([1, 1, ['BEGIN']], [$runs, $this->engine->connects, $this->engine->commands()]);
    }

    public function testEachFailureTheServerDidNotAnswerHasTheVocabularysErrorType(): void
    {
        $telemetry = new RecordingTelemetry();
        $connection = $this->connect($this->options(cancelGrace: 0.1, telemetry: $telemetry));
        $failures = [];
        $attempts = [
            'Refused' => static fn() => $connection->execute('FROM [A].[B] WHERE [Id] = @id', ['id' => []]),
            'Refused, text' => static fn() => $connection->execute("FROM [A].[B] WHERE [Name] = '\xFF'"),
            'Refused, size' => static fn() => $connection->execute('INSERT INTO [A].[B] ([S]: @s)', ['s' => str_repeat('x', 17 << 20)]),
        ];
        foreach ($attempts as $case => $attempt) {
            try {
                $attempt();
                self::fail($case . ' was sent.');
            } catch (\Throwable $error) {
                $failures[$case] = ErrorType::of($error)[0];
            }
        }
        // A statement too long for one frame is refused before it is sent, and the connection runs the next one.
        self::assertSame(1, $connection->execute('INSERT')->affectedCount);
        try {
            $connection->execute('DEAF', timeout: 0.05);
            self::fail('A statement whose cancelled answer never came returned.');
        } catch (\Throwable $error) {
            $failures['Timeout'] = ErrorType::of($error)[0];
        }
        self::assertSame(['Refused' => 'Refused', 'Refused, text' => 'Refused', 'Refused, size' => 'Refused', 'Timeout' => 'Timeout'], $failures);
        self::assertSame(['FROM Refused', 'FROM Refused', 'INSERT Refused', 'INSERT ok', 'DEAF Timeout'], $telemetry->summary());

        // Rows held after a cancel past their bound end the connection with an unknown outcome, never a timeout.
        $this->engine->reset();
        $connection = $this->connect($this->options(cancelledRowBytes: 100, cancelGrace: 60.0));
        $cancel = new CancelHandle();
        $rows = $connection->query('FLOOD', cancel: $cancel);
        try {
            foreach ($rows as $row) {
                self::assertSame(1, $row['Id']);
                $cancel->cancel();
            }
            self::fail('Rows past the cancelled-row bound were held.');
        } catch (ConnectionLostException $error) {
            self::assertSame(['ConnectionFailed', null], ErrorType::of($error));
        }
        self::assertTrue($connection->isClosed());

        // A Connect the server never answers is a client bound.
        $this->engine->reset();
        $this->engine->muteConnect = true;
        try {
            Connection::connect($this->engine->url(), $this->options(connectAnswerTimeout: 0.1));
            self::fail('A Connect without an answer connected.');
        } catch (\Throwable $error) {
            self::assertSame(['Timeout', null], ErrorType::of($error));
        }
    }
}
