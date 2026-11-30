<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\ErrorClass;
use Mnemic\Exception\ConflictException;
use Mnemic\Exception\ConnectionClosedException;
use Mnemic\Exception\ConnectionLostException;
use Mnemic\Exception\InvalidOperationException;
use Mnemic\Exception\RollbackFailedException;
use Mnemic\Exception\ServerException;
use Mnemic\Exception\SessionTerminatedException;
use Mnemic\Exception\TransientException;
use Mnemic\Exception\UserException;
use Mnemic\Exception\ValueException;
use Mnemic\Isolation;
use Mnemic\PoolOptions;
use Mnemic\RetryPolicy;
use Mnemic\Tests\Support\EngineTestCase;
use Mnemic\Transaction;
use Mnemic\TransactionOptions;
use PHPUnit\Framework\Attributes\DataProvider;

/**
 * Transactions and the transaction function by the conventions' retrying transactions: the failure that decides an
 * attempt, a caught statement's included, what runs again and where, the ROLLBACK sent only while the session holds
 * the transaction, and what stops the retries.
 */
final class TransactionTest extends EngineTestCase
{
    private static function quick(int $attempts = 5): TransactionOptions
    {
        return new TransactionOptions(null, new RetryPolicy($attempts, 0.001, 0.002));
    }

    public function testAConflictAtCommitRunsTheWorkAgainUntilItCommits(): void
    {
        $connection = $this->connect();
        $this->engine->conflicts = 2;
        $runs = 0;
        $value = $connection->runTransaction(static function (Transaction $transaction) use (&$runs): string {
            $runs++;
            $transaction->execute('INSERT');
            return 'done';
        }, self::quick());
        self::assertSame('done', $value);
        self::assertSame(3, $runs);
        self::assertSame(['BEGIN', 'INSERT', 'COMMIT', 'BEGIN', 'INSERT', 'COMMIT', 'BEGIN', 'INSERT', 'COMMIT'], $this->engine->commands());
    }

    public function testAStatementFailureTheWorkCaughtStillDecidesTheAttempt(): void
    {
        $connection = $this->connect();
        $this->engine->conflicts = 1;
        $runs = 0;
        $connection->runTransaction(static function (Transaction $transaction) use (&$runs): void {
            $runs++;
            try {
                $transaction->execute('CONFLICT');
            } catch (ConflictException) {
                // Caught, and still the transaction's failure.
            }
        }, self::quick());
        self::assertSame(2, $runs);
        self::assertSame(['BEGIN', 'CONFLICT', 'ROLLBACK', 'BEGIN', 'CONFLICT', 'COMMIT'], $this->engine->commands());
    }

    public function testAFailureOfAnotherClassRollsBackAndRunsNothingAgain(): void
    {
        $connection = $this->connect();
        $runs = 0;
        try {
            $connection->runTransaction(static function (Transaction $transaction) use (&$runs): void {
                $runs++;
                $transaction->execute('FAIL');
            }, self::quick());
            self::fail('A User error committed.');
        } catch (UserException) {
            self::assertSame(1, $runs);
        }
        self::assertSame(['BEGIN', 'FAIL', 'ROLLBACK'], $this->engine->commands());
    }

    public function testARetryableErrorTheWorkThrowsOfItsOwnRunsItAgain(): void
    {
        $connection = $this->connect();
        $runs = 0;
        $connection->runTransaction(static function () use (&$runs): void {
            $runs++;
            if ($runs === 1) {
                throw new TransientException('Busy.', \Mnemic\ErrorClass::Transient, 'BUSY');
            }
        }, self::quick());
        self::assertSame(2, $runs);
    }

    /**
     * The attempts whose `ROLLBACK` fails after them: a statement's error of a retryable class, one of another class,
     * and the work's own failure, which holds no server error.
     *
     * @return iterable<string, array{string, ?ErrorClass, ?string, bool}>
     */
    public static function attemptsWhoseRollbackFails(): iterable
    {
        yield 'a statement\'s error of a retryable class' => ['CONFLICT', ErrorClass::Conflict, 'TX_CONFLICT_FWW', true];
        yield 'a statement\'s error of another class' => ['FAIL', ErrorClass::User, 'COLLECTION_NOT_FOUND', false];
        yield 'the work\'s own failure' => ['THROW', null, null, false];
    }

    #[DataProvider('attemptsWhoseRollbackFails')]
    public function testAWrittenRollbackThatFailsStopsTheRetriesAndAnswersWithTheAttemptsClassAndCode(string $statement, ?ErrorClass $class, ?string $code, bool $retryable): void
    {
        $connection = $this->connect();
        $this->engine->conflicts = 1;
        $this->engine->rollbackFailures = 1;
        $own = new \DomainException('Business rule.');
        $runs = 0;
        try {
            $connection->runTransaction(static function (Transaction $transaction) use ($statement, $own, &$runs): void {
                $runs++;
                $transaction->execute('INSERT');
                if ($statement === 'THROW') {
                    throw $own;
                }
                $transaction->execute($statement);
            }, self::quick());
            self::fail('A failed ROLLBACK was retried past.');
        } catch (RollbackFailedException $error) {
            self::assertSame(1, $runs);
            self::assertSame($class, $error->errorClass);
            self::assertSame($code, $error->errorCode);
            self::assertSame($retryable, $error->errorClass?->isRetryable() ?? false);
            if ($statement === 'THROW') {
                self::assertSame($own, $error->failure);
            } else {
                self::assertInstanceOf(ServerException::class, $error->failure);
                self::assertSame($code, $error->failure->errorCode);
            }
            self::assertSame($error->failure, $error->getPrevious());
            self::assertInstanceOf(ServerException::class, $error->rollback);
            self::assertSame('INTERNAL_ERROR', $error->rollback->errorCode);
        }
        self::assertTrue($connection->isClosed());
    }

    public function testCommitAfterAFailedStatementWhoseRollbackFailsThrowsAnErrorThatAnswersWithTheStatementsClassAndCode(): void
    {
        $connection = $this->connect();
        $this->engine->rollbackFailures = 1;
        $transaction = $connection->begin();
        try {
            $transaction->execute('FAIL');
        } catch (UserException) {
            // Caught, and still the transaction's failure.
        }
        try {
            $transaction->commit();
            self::fail('A transaction whose statement failed committed.');
        } catch (RollbackFailedException $error) {
            self::assertInstanceOf(UserException::class, $error->failure);
            self::assertSame(ErrorClass::User, $error->errorClass);
            self::assertSame('COLLECTION_NOT_FOUND', $error->errorCode);
            self::assertInstanceOf(ServerException::class, $error->rollback);
            self::assertSame('INTERNAL_ERROR', $error->rollback->errorCode);
        }
        self::assertSame(['BEGIN', 'FAIL', 'ROLLBACK'], $this->engine->commands());
        self::assertTrue($connection->isClosed());
    }

    public function testARollbackCleanupFailureStopsTheRetriesThoughItsClassIsRetryable(): void
    {
        $connection = $this->connect();
        $runs = 0;
        try {
            $connection->runTransaction(static function (Transaction $transaction) use (&$runs): void {
                $runs++;
                $transaction->execute('CLEANUP');
            }, self::quick());
            self::fail('A ROLLBACK_CLEANUP_FAILED was retried.');
        } catch (TransientException $error) {
            self::assertSame('ROLLBACK_CLEANUP_FAILED', $error->errorCode);
        }
        self::assertSame(1, $runs);
    }

    public function testACommitWrittenAndNotAnsweredIsNeverRunAgain(): void
    {
        $pool = $this->pool(new PoolOptions($this->options()));
        $this->engine->commitDrops = 1;
        $runs = 0;
        try {
            $pool->runTransaction(static function (Transaction $transaction) use (&$runs): void {
                $runs++;
                $transaction->execute('INSERT');
            }, self::quick());
            self::fail('A COMMIT of unknown outcome was retried or reported committed.');
        } catch (ConnectionLostException) {
            self::assertSame(1, $runs);
        }
        $pool->close();
    }

    public function testASessionThatEndedBeforeCommitRunsAgainOnAFreshLeaseOfAPool(): void
    {
        $pool = $this->pool(new PoolOptions($this->options()));
        $this->engine->terminations = 1;
        $runs = 0;
        $pool->runTransaction(static function (Transaction $transaction) use (&$runs): void {
            $runs++;
            $transaction->execute('INSERT');
        }, self::quick());
        self::assertSame(2, $runs);
        self::assertSame(2, $this->engine->connects);
        $pool->close();
    }

    public function testAConnectionsTransactionFunctionHasNoOtherConnectionToRunAgainOn(): void
    {
        $connection = $this->connect();
        $this->engine->terminations = 1;
        $runs = 0;
        try {
            $connection->runTransaction(static function (Transaction $transaction) use (&$runs): void {
                $runs++;
                $transaction->execute('INSERT');
            }, self::quick());
            self::fail('A connection whose session ended ran the work again.');
        } catch (SessionTerminatedException) {
            self::assertSame(1, $runs);
        }
    }

    public function testTheAttemptsAreBoundedByThePolicy(): void
    {
        $connection = $this->connect();
        $this->engine->conflicts = 10;
        $runs = 0;
        try {
            $connection->runTransaction(static function (Transaction $transaction) use (&$runs): void {
                $runs++;
                $transaction->execute('INSERT');
            }, self::quick(3));
            self::fail('The conflicts outlasted the attempts and it committed.');
        } catch (ConflictException) {
            self::assertSame(3, $runs);
        }
    }

    public function testAStatementRefusedForWhatItHoldsAbortsNothingWhenTheWorkCatchesIt(): void
    {
        $connection = $this->connect();
        $connection->runTransaction(static function (Transaction $transaction): void {
            try {
                $transaction->execute('INSERT @bad', ['bad' => []]);
            } catch (ValueException) {
                $transaction->execute('INSERT');
            }
        }, self::quick());
        self::assertSame(['BEGIN', 'INSERT', 'COMMIT'], $this->engine->commands());
    }

    public function testCommitAfterAFailedStatementRollsBackAndThrowsThatFailure(): void
    {
        $connection = $this->connect();
        $transaction = $connection->begin(Isolation::Serializable);
        self::assertNotNull($transaction->id());
        try {
            $transaction->execute('FAIL');
        } catch (UserException) {
            // Caught, and still the transaction's failure.
        }
        try {
            $transaction->commit();
            self::fail('A transaction whose statement failed committed.');
        } catch (UserException) {
            self::assertFalse($transaction->isActive());
        }
        self::assertSame(['BEGIN', 'FAIL', 'ROLLBACK'], $this->engine->commands());
        self::assertSame('BEGIN TRANSACTION ISOLATION SERIALIZABLE', $this->engine->texts[0]);
    }

    public function testATransactionThatEndedRefusesStatementsAndARollbackAfterItDoesNothing(): void
    {
        $connection = $this->connect();
        $transaction = $connection->begin();
        $transaction->execute('INSERT');
        $transaction->commit();
        $transaction->rollback();
        self::assertSame(['BEGIN', 'INSERT', 'COMMIT'], $this->engine->commands());
        $this->expectException(InvalidOperationException::class);
        $transaction->execute('INSERT');
    }

    public function testRowsOfAQueryUnreadAtCommitStayReadable(): void
    {
        $connection = $this->connect();
        $transaction = $connection->begin();
        $rows = $transaction->query('MANY 5');
        $transaction->commit();
        self::assertCount(5, $rows->toList());
    }

    /**
     * A transaction dropped open writes its ROLLBACK, whose answer the next statement reads before its own; one that
     * fails closes the connection, whose end rolls the session back.
     */
    public function testATransactionDroppedOpenIsRolledBack(): void
    {
        $connection = $this->connect();
        $transaction = $connection->begin();
        unset($transaction);
        self::assertSame(1, $connection->execute('INSERT')->affectedCount);
        self::assertSame(['BEGIN', 'ROLLBACK', 'INSERT'], $this->engine->commands());
        self::assertTrue($connection->sessionState()->isEmpty());
        // A statement behind a ROLLBACK that failed never reports success, since the connection's end rolls it back.
        $this->engine->rollbackFailures = 1;
        $failing = $this->connect();
        $transaction = $failing->begin();
        unset($transaction);
        try {
            $failing->execute('INSERT');
            self::fail('A statement behind a failed ROLLBACK reported its outcome.');
        } catch (ConnectionClosedException) {
            // Its outcome is unknown: the session's end rolled back whatever it did.
        }
        self::assertTrue($failing->isClosed());
    }
}
