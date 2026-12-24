<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\Connection;
use Mnemic\ErrorClass;
use Mnemic\Exception\BatchException;
use Mnemic\Exception\ConnectionException;
use Mnemic\Exception\MnemicException;
use Mnemic\Exception\TransactionOutcomeUnknownException;
use Mnemic\PoolOptions;
use Mnemic\Protocol\RequestOptions;
use Mnemic\RetryPolicy;
use Mnemic\SessionState;
use Mnemic\Telemetry\ErrorType;
use Mnemic\Tests\Support\EngineTestCase;
use Mnemic\Transaction;
use Mnemic\TransactionOptions;
use Mnemic\Uuid;
use PHPUnit\Framework\Attributes\DataProvider;

/**
 * A commit whose outcome the client cannot know: which transaction each statement names, and which failures say that
 * nobody can tell whether it committed.
 */
final class UnknownOutcomeTest extends EngineTestCase
{
    /** The transaction every BEGIN of the engine returns. */
    private const string BEGUN = '11111111-1111-1111-1111-111111111111';
    /** The transaction the engine leaves in doubt. */
    private const string DOUBTED = '22222222-2222-2222-2222-222222222222';

    public function testEveryRequestAsksAndAStatementSentOnItsOwnNamesATransaction(): void
    {
        $connection = $this->reporting();
        $own = Uuid::parse('0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13');
        $connection->execute('INSERT 1');
        $connection->execute('INSERT 2', options: new RequestOptions(includeTotalCount: true));
        $connection->execute('INSERT 3', options: new RequestOptions(transactionId: $own));
        $connection->runTransaction(static fn(Transaction $transaction): object => $transaction->execute('INSERT 4'));
        $connection->batch(['INSERT 5']);
        foreach ([SessionState::JOINED_TRANSACTION, SessionState::MIGRATION, SessionState::SETTINGS] as $state) {
            $this->engine->extraState = $state;
            $connection->execute('INSERT 6');
            $connection->execute('INSERT 7');
            $this->engine->extraState = 0;
            $connection->execute('INSERT 8');
        }
        self::assertSame(
            [0x18, 0x19, 0x18, ...array_fill(0, 6, 0x08), 0x18, 0x08, 0x08, 0x18, 0x08, 0x08, 0x18, 0x18, 0x18],
            array_column($this->engine->named, 0),
        );
        self::assertSame($own->bytes, $this->engine->named[2][1]);
        $names = array_filter(array_column($this->engine->named, 1), static fn(?string $name): bool => $name !== null);
        self::assertCount(8, $names);
        self::assertCount(8, array_unique($names));
        $connection->close();
    }

    public function testAStatementBehindAnUnansweredRequestNamesNoTransaction(): void
    {
        $connection = $this->reporting();
        $first = $connection->link()->execute('INSERT 1', [], null, true);
        $second = $connection->link()->execute('INSERT 2', [], null, true);
        $connection->link()->await(static fn(): bool => $first->isSettled() && $second->isSettled());
        self::assertSame([0x18, 0x08], array_column($this->engine->named, 0));
        $connection->close();
    }

    public function testNothingIsAskedAndTheConnectionsFailureReportedUnlessTheApplicationAsks(): void
    {
        $failure = self::failure(fn(): object => $this->connect()->execute('DROP'));
        self::assertInstanceOf(ConnectionException::class, $failure);
        self::assertSame([[0, null]], $this->engine->named);
    }

    /**
     * @return array<string, array{\Closure(Connection): mixed}>
     */
    public static function unanswered(): array
    {
        return [
            'execute' => [static fn(Connection $connection): object => $connection->execute('DROP')],
            'query' => [static fn(Connection $connection): object => $connection->query('DROP')],
            'rows execute collects' => [static fn(Connection $connection): object => $connection->execute('HALF')],
            // A cancellation says that nothing took effect, which nobody knows of a statement never answered.
            'a cancelled statement' => [static fn(Connection $connection): object => $connection->execute('DEAF', timeout: 0.05)],
        ];
    }

    /**
     * @param \Closure(Connection): mixed $send
     */
    #[DataProvider('unanswered')]
    public function testAStatementWrittenAndNeverAnsweredIsOfUnknownOutcome(\Closure $send): void
    {
        $connection = $this->reporting(cancelGrace: 0.05);
        $unknown = self::unknown(self::failure(static fn(): mixed => $send($connection)), ErrorClass::Cancellation, 'COMMIT_OUTCOME_UNKNOWN');
        self::assertSame($this->engine->named[0][1], $unknown->transactionId->bytes);
        self::assertInstanceOf(ConnectionException::class, $unknown->getPrevious());
        // Telemetry names the connection's failure, since the server answered nothing.
        self::assertContains(ErrorType::of($unknown), [['ConnectionFailed', null], ['Timeout', null]]);
    }

    /**
     * @return array<string, array{\Closure(Connection): mixed}>
     */
    public static function known(): array
    {
        return [
            'the end a plugin asked for' => [static fn(Connection $connection): object => $connection->execute('END')],
            'the end of the session' => [static fn(Connection $connection): object => $connection->execute('TERMINATE')],
            'rows already on their way' => [static fn(Connection $connection): array => iterator_to_array($connection->query('HALF'), false)],
            'an error that left nothing in doubt' => [static fn(Connection $connection): object => $connection->execute('FAIL')],
        ];
    }

    /**
     * @param \Closure(Connection): mixed $send
     */
    #[DataProvider('known')]
    public function testAFailureThatSaysWhatHappenedIsNoUnknownOutcome(\Closure $send): void
    {
        $connection = $this->reporting();
        self::assertNotInstanceOf(TransactionOutcomeUnknownException::class, self::failure(static fn(): mixed => $send($connection)));
    }

    public function testAnErrorTheServerMarkedNamesTheTransactionItLeftInDoubt(): void
    {
        $connection = $this->connect();
        $options = new RequestOptions(reportCommitOutcome: true);
        $unknown = self::unknown(self::failure(static fn(): object => $connection->execute('DOUBT', options: $options)), ErrorClass::Transient, 'WAL_FLUSH_FAILED');
        self::assertSame(self::DOUBTED, $unknown->transactionId->toString());
        self::assertNull($unknown->getPrevious());
        self::assertSame('Transient/WAL_FLUSH_FAILED', ErrorType::of($unknown)[0]);

        // A cancelled statement whose answer says so is of unknown outcome, never cancelled.
        $this->engine->stops = 'COMMIT_OUTCOME_UNKNOWN';
        $unknown = self::unknown(self::failure(static fn(): object => $connection->execute('HANG', options: $options, timeout: 0.05)), ErrorClass::Cancellation, 'COMMIT_OUTCOME_UNKNOWN');
        self::assertSame(self::DOUBTED, $unknown->transactionId->toString());
        $connection->close();
    }

    /**
     * @return array<string, array{\Closure(Connection): mixed}>
     */
    public static function commits(): array
    {
        return [
            'a transaction function' => [static fn(Connection $connection): object => $connection->runTransaction(static fn(Transaction $transaction): object => $transaction->execute('INSERT'))],
            'a transaction' => [static function (Connection $connection): object {
                $transaction = $connection->begin();
                $transaction->execute('INSERT');
                return $transaction->commit();
            }],
            'a batch' => [static fn(Connection $connection): array => $connection->batch(['INSERT'])],
        ];
    }

    /**
     * @param \Closure(Connection): mixed $send
     */
    #[DataProvider('commits')]
    public function testACommitAnsweredSoIsOfUnknownOutcomeAlwaysAndOneNeverAnsweredWhenAsked(\Closure $send): void
    {
        foreach ([[false, true], [true, true], [true, false], [false, false]] as [$asked, $answered]) {
            $this->engine->reset();
            $this->engine->doubts = $answered ? 1 : 0;
            $this->engine->commitDrops = $answered ? 0 : 1;
            $connection = $this->connect($this->options(reportUnknownCommitOutcomes: $asked));
            $failure = self::failure(static fn(): mixed => $send($connection));
            if ($asked || $answered) {
                $unknown = self::unknown($failure, ErrorClass::Cancellation, 'COMMIT_OUTCOME_UNKNOWN');
                self::assertSame(self::BEGUN, $unknown->transactionId->toString());
                self::assertSame($answered, $unknown->getPrevious() === null);
            } else {
                $lost = $failure instanceof BatchException ? $failure->getPrevious() : $failure;
                self::assertInstanceOf(ConnectionException::class, $lost);
            }
            self::assertCount(1, array_keys($this->engine->commands(), 'COMMIT', true));
            $connection->close();
        }
    }

    public function testABeginNeverAnsweredRunsItsTransactionAgainOnANewConnection(): void
    {
        $this->engine->dropsBegin = true;
        $pool = $this->pool(new PoolOptions($this->options(reportUnknownCommitOutcomes: true)));
        $pool->runTransaction(static fn(Transaction $transaction): object => $transaction->execute('INSERT'), new TransactionOptions(retry: new RetryPolicy(initialDelay: 0.001)));
        self::assertSame(['BEGIN', 'BEGIN', 'INSERT', 'COMMIT'], $this->engine->commands());
        $pool->close();
    }

    private function reporting(float $cancelGrace = 1.0): Connection
    {
        return $this->connect($this->options(cancelGrace: $cancelGrace, reportUnknownCommitOutcomes: true));
    }

    /**
     * @param \Closure(): mixed $send
     */
    private static function failure(\Closure $send): MnemicException
    {
        try {
            $send();
        } catch (MnemicException $error) {
            return $error;
        }
        self::fail('The statement succeeded.');
    }

    /** Require a failure to be the unknown outcome of a commit, and never one to retry. */
    private static function unknown(MnemicException $failure, ErrorClass $class, string $code): TransactionOutcomeUnknownException
    {
        self::assertInstanceOf(TransactionOutcomeUnknownException::class, $failure);
        self::assertSame([$class, $code], [$failure->errorClass, $failure->errorCode]);
        self::assertFalse($failure->isRetryable());
        return $failure;
    }
}
