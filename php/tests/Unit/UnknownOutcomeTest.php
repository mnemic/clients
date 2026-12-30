<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\CancelHandle;
use Mnemic\Connection;
use Mnemic\ErrorClass;
use Mnemic\Exception\BatchException;
use Mnemic\Exception\CancelledException;
use Mnemic\Exception\ConnectionException;
use Mnemic\Exception\ConnectionLostException;
use Mnemic\Exception\MnemicException;
use Mnemic\Exception\ServerException;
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
    /** The transaction the first BEGIN of a connection returns. */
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
            'rows read one by one' => [static fn(Connection $connection): array => iterator_to_array($connection->query('HALF'), false)],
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

    /**
     * @return iterable<string, array{list<string>, int, string}>
     */
    public static function lastCommits(): iterable
    {
        yield 'its own transaction' => [['INSERT'], 0, self::BEGUN];
        yield 'one begun behind a COMMIT' => [['INSERT', 'COMMIT', 'BEGIN TRANSACTION', 'INSERT'], 1, '12121212-1212-1212-1212-121212121212'];
        yield 'one begun behind a ROLLBACK' => [['INSERT', 'ROLLBACK', 'BEGIN TRANSACTION', 'FROM Orders'], 0, '12121212-1212-1212-1212-121212121212'];
        yield 'a third' => [['COMMIT', 'BEGIN TRANSACTION', 'COMMIT', 'BEGIN TRANSACTION'], 2, '13131313-1313-1313-1313-131313131313'];
    }

    /**
     * The one the batch began, unless statements of the batch ended that and began another.
     *
     * @param list<string> $batch
     */
    #[DataProvider('lastCommits')]
    public function testTheLastCommitOfABatchInDoubtNamesTheTransactionItWasSentInto(array $batch, int $before, string $transaction): void
    {
        foreach ([[1, 0], [0, 1]] as [$doubts, $drops]) {
            $this->engine->reset();
            [$this->engine->doubts, $this->engine->commitDrops, $this->engine->commitsBefore] = [$doubts, $drops, $before];
            $connection = $this->reporting();
            $unknown = self::unknown(self::failure(static fn(): array => $connection->batch($batch)), ErrorClass::Cancellation, 'COMMIT_OUTCOME_UNKNOWN');
            self::assertSame($transaction, $unknown->transactionId->toString());
            self::assertCount(\count($batch) + 2, $this->engine->commands());
            $connection->close();
        }
    }

    /**
     * @return iterable<string, array{list<string>}>
     */
    public static function nothingOpen(): iterable
    {
        yield 'behind its COMMIT' => [['INSERT', 'COMMIT']];
        yield 'behind a statement that committed alone' => [['INSERT', 'COMMIT', 'INSERT']];
        yield 'behind a ROLLBACK of the second' => [['COMMIT', 'BEGIN TRANSACTION', 'ROLLBACK']];
        yield 'in a transaction the session joined' => [['COMMIT', 'JOIN TRANSACTION']];
    }

    /**
     * Not the transaction a statement of the batch ended before, whose end was answered: its fate is not what is unknown.
     *
     * @param list<string> $batch
     */
    #[DataProvider('nothingOpen')]
    public function testTheLastCommitOfABatchSentIntoNoTransactionNamesNone(array $batch): void
    {
        [$this->engine->commitDrops, $this->engine->commitsBefore] = [1, 1];
        $connection = $this->reporting();
        self::doubtful(self::failure(static fn(): array => $connection->batch($batch)), ConnectionException::class);
        self::assertCount(\count($batch) + 2, $this->engine->commands());
        $connection->close();
    }

    public function testTheLastCommitOfABatchSentIntoNoTransactionAndAnsweredInDoubtIsNoErrorOfTheBatch(): void
    {
        [$this->engine->doubts, $this->engine->commitsBefore] = [1, 1];
        $connection = $this->reporting();
        $failure = self::failure(static fn(): array => $connection->batch(['INSERT', 'COMMIT']));
        self::assertInstanceOf(ServerException::class, $failure);
        self::assertNotInstanceOf(TransactionOutcomeUnknownException::class, $failure);
        self::assertSame('COMMIT_OUTCOME_UNKNOWN', $failure->errorCode);
        $connection->close();
    }

    /**
     * @return iterable<string, array{list<string>, int, class-string<MnemicException>}>
     */
    public static function commitsAmongTheStatements(): iterable
    {
        yield 'the COMMIT' => [['INSERT', 'COMMIT', 'BEGIN TRANSACTION', 'INSERT'], 0, ConnectionException::class];
        yield 'the second COMMIT' => [['INSERT', 'COMMIT', 'BEGIN TRANSACTION', 'commit'], 1, ConnectionException::class];
        yield 'a statement in front of it' => [['INSERT', 'DROP', 'COMMIT', 'BEGIN TRANSACTION'], 0, ConnectionException::class];
        yield 'a statement in front of it, past the timeout' => [['INSERT', 'DEAF', 'COMMIT', 'BEGIN TRANSACTION'], 0, ConnectionException::class];
    }

    /**
     * The server would say that the first transaction committed, and nobody that what stands behind it did not. A `COMMIT`
     * is in doubt too when the connection ended before the answer of a statement in front of it.
     *
     * @param list<string> $batch
     * @param class-string<MnemicException> $kind
     */
    #[DataProvider('commitsAmongTheStatements')]
    public function testACommitAmongTheStatementsOfABatchInDoubtNamesNoTransaction(array $batch, int $before, string $kind): void
    {
        foreach ([true, false] as $asked) {
            $this->engine->reset();
            [$this->engine->commitDrops, $this->engine->commitsBefore] = [1, $before];
            $connection = $this->connect($this->options(cancelGrace: 0.1, reportUnknownCommitOutcomes: $asked));
            $timeout = \in_array('DEAF', $batch, true) ? 0.1 : null;
            self::doubtful(self::failure(static fn(): array => $connection->batch($batch, timeout: $timeout)), $kind);
            $connection->close();
        }
    }

    /**
     * @return iterable<string, array{list<string>, string, bool}>
     */
    public static function stoppedCommits(): iterable
    {
        foreach (['timeout' => false, 'handle' => true] as $means => $handle) {
            yield 'its last COMMIT, by the ' . $means => [['INSERT'], 'COMMIT', $handle];
            yield 'a COMMIT of its own, by the ' . $means => [['INSERT', 'COMMIT', 'BEGIN TRANSACTION', 'INSERT'], 'COMMIT', $handle];
            yield 'a COMMIT behind a query, by the ' . $means => [['INSERT', 'PREFIX', 'COMMIT', 'BEGIN TRANSACTION'], 'PREFIX', $handle];
        }
    }

    /**
     * A cancellation would say that nothing took effect, and nobody knows that. A query whose rows end early for the
     * cancel aborts nothing, so the `COMMIT` behind it may have run too.
     *
     * @param list<string> $batch
     */
    #[DataProvider('stoppedCommits')]
    public function testABatchStoppedWhileACommitOfItIsUnansweredIsNeverACancellation(array $batch, string $at, bool $handle): void
    {
        foreach ([true, false] as $asked) {
            $failure = $this->stopped($batch, $at, $handle, $asked);
            if ($asked && $batch === ['INSERT']) {
                $unknown = self::unknown($failure, ErrorClass::Cancellation, 'COMMIT_OUTCOME_UNKNOWN');
                self::assertSame(self::BEGUN, $unknown->transactionId->toString());
            } else {
                self::doubtful($failure, ConnectionLostException::class);
            }
        }
    }

    /**
     * The cancellation the server answered aborted the transaction, so the `COMMIT` behind it saved nothing, answered or not.
     */
    public function testABatchStoppedAtAStatementInFrontOfACommitIsTheCancellation(): void
    {
        foreach ([true, false] as $handle) {
            $failure = $this->stopped(['INSERT', 'HANG', 'COMMIT', 'BEGIN TRANSACTION'], 'HANG', $handle, false);
            self::assertInstanceOf(CancelledException::class, $failure);
            self::assertSame('CANCELLED', $failure->server?->errorCode);
        }
    }

    /**
     * The failure of a batch on a connection whose `COMMIT`s get no answer, which its caller stops by a handle once the
     * engine runs the statement `$at`, or by a timeout.
     *
     * @param list<string> $batch
     */
    private function stopped(array $batch, string $at, bool $handle, bool $asked): MnemicException
    {
        $this->engine->reset();
        $this->engine->deafCommits = true;
        $cancel = new CancelHandle();
        $this->engine->onStatement = static function (string $command) use ($at, $handle, $cancel): void {
            if ($handle && $command === $at) {
                $cancel->cancel();
            }
        };
        $connection = $this->connect($this->options(cancelGrace: 0.1, reportUnknownCommitOutcomes: $asked));
        $failure = self::failure(static fn(): array => $connection->batch($batch, timeout: $handle ? null : 0.3, cancel: $cancel));
        $connection->close();
        return $failure;
    }

    /**
     * @return iterable<string, array{list<string>, int, class-string<\Throwable>}>
     */
    public static function stopsWithoutDoubt(): iterable
    {
        yield 'the COMMIT was answered and the BEGIN was not' => [['INSERT', 'COMMIT', 'DROP', 'BEGIN TRANSACTION'], 2, ConnectionException::class];
        yield 'the BEGIN was answered too' => [['INSERT', 'COMMIT', 'BEGIN TRANSACTION', 'DROP', 'INSERT'], 3, ConnectionException::class];
        yield 'the session was terminated' => [['INSERT', 'TERMINATE', 'COMMIT', 'BEGIN TRANSACTION'], 1, ServerException::class];
        yield 'an error was answered' => [['FAIL', 'COMMIT', 'BEGIN TRANSACTION'], 0, ServerException::class];
        yield 'the COMMIT was not written' => [['DROP', ...array_fill(0, 2000, 'INSERT'), 'COMMIT'], 0, ConnectionException::class];
    }

    /**
     * @param list<string> $batch
     * @param class-string<\Throwable> $kind
     */
    #[DataProvider('stopsWithoutDoubt')]
    public function testABatchThatStopsWithNoCommitInDoubtFailsAtItsStatement(array $batch, int $index, string $kind): void
    {
        $connection = $this->reporting();
        $failure = self::failure(static fn(): array => $connection->batch($batch));
        self::assertInstanceOf(BatchException::class, $failure);
        self::assertSame($index, $failure->index);
        self::assertInstanceOf($kind, $failure->getPrevious());
        self::assertNotInstanceOf(TransactionOutcomeUnknownException::class, $failure->getPrevious());
        $connection->close();
    }

    public function testACommitAmongTheStatementsOfABatchAnsweredInDoubtIsTheBatchsError(): void
    {
        $this->engine->doubts = 1;
        $connection = $this->reporting();
        $failure = self::failure(static fn(): array => $connection->batch(['INSERT', 'COMMIT', 'BEGIN TRANSACTION', 'INSERT']));
        self::assertInstanceOf(BatchException::class, $failure);
        self::assertSame(1, $failure->index);
        self::assertInstanceOf(ServerException::class, $failure->getPrevious());
        self::assertSame('COMMIT_OUTCOME_UNKNOWN', $failure->getPrevious()->errorCode);
        $connection->close();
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

    /**
     * Require a failure to be the connection's, saying that the batch may have committed, and to name no transaction.
     *
     * @param class-string<MnemicException> $kind
     */
    private static function doubtful(MnemicException $failure, string $kind): void
    {
        self::assertInstanceOf($kind, $failure);
        self::assertStringContainsString('outcome of the commit is unknown', $failure->getMessage());
        self::assertStringContainsString('may apply it twice', $failure->getMessage());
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
