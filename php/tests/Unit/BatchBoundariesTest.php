<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\CancelHandle;
use Mnemic\Connection;
use Mnemic\Exception\BatchException;
use Mnemic\Exception\CancelledException;
use Mnemic\Exception\ConnectionException;
use Mnemic\Exception\ConnectionLostException;
use Mnemic\Exception\MnemicException;
use Mnemic\Exception\RequestTimeoutException;
use Mnemic\Exception\ServerException;
use Mnemic\Exception\TransactionOutcomeUnknownException;
use Mnemic\RetryPolicy;
use Mnemic\Tests\Support\EngineTestCase;
use Mnemic\TransactionOptions;
use PHPUnit\Framework\Attributes\DataProvider;

/**
 * Batches whose statements end the batch's transaction or begin another: what is written before which answer, and what the
 * application is told once a statement of the batch saved something.
 */
final class BatchBoundariesTest extends EngineTestCase
{
    /**
     * @return iterable<string, array{list<string>, list<string>}>
     */
    public static function pieces(): iterable
    {
        yield 'no such statement: one piece' => [
            ['INSERT 1', 'INSERT 2', 'FROM a'],
            ['BEGIN 1', 'INSERT 3', 'INSERT 3', 'FROM 3', 'COMMIT 1'],
        ];
        yield 'each by itself, and one piece between them' => [
            ['INSERT 1', 'INSERT 2', '/*all*/ commit', 'BEGIN TRANSACTION', 'INSERT 3', 'INSERT 4'],
            ['BEGIN 1', 'INSERT 2', 'INSERT 2', 'COMMIT 1', 'BEGIN 1', 'INSERT 2', 'INSERT 2', 'COMMIT 1'],
        ];
        yield 'nothing left to commit behind its COMMIT' => [['INSERT 1', 'COMMIT'], ['BEGIN 1', 'INSERT 1', 'COMMIT 1']];
        yield 'nothing left to commit behind its ROLLBACK' => [['INSERT 1', 'ROLLBACK'], ['BEGIN 1', 'INSERT 1', 'ROLLBACK 1']];
        yield 'one by one outside a transaction' => [
            ['INSERT 1', 'COMMIT', 'INSERT 2', 'INSERT 3', 'INSERT 4'],
            ['BEGIN 1', 'INSERT 1', 'COMMIT 1', 'INSERT 1', 'INSERT 1', 'INSERT 1'],
        ];
        yield 'one by one in a migration it commits' => [
            ['COMMIT', 'BEGIN MIGRATION 0', 'CREATE a', 'CREATE b', 'COMMIT MIGRATION'],
            ['BEGIN 1', 'COMMIT 1', 'BEGIN 1', 'CREATE 1', 'CREATE 1', 'COMMIT 1'],
        ];
        yield 'one by one in a migration it aborts' => [
            ['COMMIT', 'BEGIN MIGRATION 0', 'CREATE a', 'CREATE b', 'ABORT MIGRATION'],
            ['BEGIN 1', 'COMMIT 1', 'BEGIN 1', 'CREATE 1', 'CREATE 1', 'ABORT 1'],
        ];
        yield 'one by one in a transaction it joined' => [
            ['ROLLBACK', 'JOIN TRANSACTION', 'INSERT 1', 'INSERT 2'],
            ['BEGIN 1', 'ROLLBACK 1', 'JOIN 1', 'INSERT 1', 'INSERT 1', 'COMMIT 1'],
        ];
    }

    /**
     * Each command stands with the number of requests that were unanswered as the engine ran it.
     *
     * @param list<string> $batch
     * @param list<string> $ran
     */
    #[DataProvider('pieces')]
    public function testOnlyWhatWorksInsideATransactionIsWrittenBeforeTheAnswersInFrontOfIt(array $batch, array $ran): void
    {
        $connection = $this->connect();
        $seen = [];
        $this->engine->onStatement = static function (string $command) use (&$seen, $connection): void {
            $seen[] = $command . ' ' . $connection->link()->core->pendingRequests();
        };
        self::assertCount(\count($batch), $connection->batch($batch));
        self::assertSame($ran, $seen);
        $connection->close();
    }

    /**
     * @return iterable<string, array{list<string>, int, list<string>}>
     */
    public static function failures(): iterable
    {
        yield 'its COMMIT' => [['INSERT', 'FAIL', 'COMMIT'], 1, ['BEGIN', 'INSERT', 'FAIL', 'ROLLBACK']];
        yield 'its COMMIT and another transaction' => [['INSERT', 'FAIL', 'COMMIT', 'BEGIN TRANSACTION', 'INSERT'], 1, ['BEGIN', 'INSERT', 'FAIL', 'ROLLBACK']];
        yield 'its ROLLBACK and another transaction' => [['FAIL', 'ROLLBACK', 'BEGIN TRANSACTION', 'INSERT', 'COMMIT'], 0, ['BEGIN', 'FAIL', 'ROLLBACK']];
        yield 'a statement that commits by itself' => [['INSERT', 'COMMIT', 'FAIL', 'INSERT'], 2, ['BEGIN', 'INSERT', 'COMMIT', 'FAIL']];
        yield 'a ROLLBACK in the second transaction' => [['COMMIT', 'BEGIN TRANSACTION', 'FAIL', 'ROLLBACK', 'INSERT'], 2, ['BEGIN', 'COMMIT', 'BEGIN', 'FAIL', 'ROLLBACK']];
    }

    /**
     * A failed read leaves a transaction to commit, so nothing that ends one may stand behind it unanswered.
     *
     * @param list<string> $batch
     * @param list<string> $ran
     */
    #[DataProvider('failures')]
    public function testNothingRunsBehindAStatementThatFails(array $batch, int $index, array $ran): void
    {
        $connection = $this->connect();
        $stopped = self::stopped(static fn(): array => $connection->batch($batch), $index);
        self::assertInstanceOf(ServerException::class, $stopped->getPrevious());
        self::assertSame($ran, $this->engine->commands());
        self::assertTrue($connection->sessionState()->isEmpty());
        $connection->close();
    }

    /**
     * @return iterable<string, array{list<string>, string, class-string<\Throwable>}>
     */
    public static function stops(): iterable
    {
        $behindIts = ['its COMMIT' => ['INSERT', 'COMMIT'], 'a statement that commits by itself' => ['ROLLBACK', 'INSERT'], 'another transaction' => ['INSERT', 'COMMIT', 'BEGIN TRANSACTION', 'INSERT']];
        foreach ($behindIts as $behind => $batch) {
            yield 'a handle behind ' . $behind => [[...$batch, 'HANG'], 'handle', CancelledException::class];
            yield 'a timeout behind ' . $behind => [[...$batch, 'HANG', 'INSERT'], 'timeout', RequestTimeoutException::class];
            yield 'the end behind ' . $behind => [[...$batch, 'DROP'], 'end', ConnectionLostException::class];
            yield 'an error behind ' . $behind => [[...$batch, 'FAIL'], 'error', ServerException::class];
        }
    }

    /**
     * Once a COMMIT of the list, or a statement outside a transaction, saved something, a batch that stops says how far it
     * came, whatever stopped it.
     *
     * @param list<string> $batch
     * @param class-string<\Throwable> $kind
     */
    #[DataProvider('stops')]
    public function testABatchThatStopsOnceItSavedSomethingSaysHowFarItCame(array $batch, string $by, string $kind): void
    {
        $connection = $this->connect();
        $index = \count($batch) - ($by === 'timeout' ? 2 : 1);
        $stopped = self::stopped(fn(): array => $connection->batch($batch, timeout: $by === 'timeout' ? 0.2 : null, cancel: $this->cancelledAt($by === 'handle' ? 'HANG' : null)), $index);
        self::assertInstanceOf($kind, $stopped->getPrevious());
        $connection->close();
    }

    /** Without such a success a cancelled batch is the cancellation, since nothing took effect. */
    public function testABatchCancelledBeforeItSavedAnythingIsTheCancellation(): void
    {
        foreach ([['INSERT', 'HANG', 'COMMIT'], ['INSERT', 'ROLLBACK', 'HANG'], ['ROLLBACK', 'BEGIN TRANSACTION', 'INSERT', 'HANG', 'COMMIT']] as $batch) {
            $this->engine->reset();
            $connection = $this->connect();
            self::assertInstanceOf(CancelledException::class, self::failure(fn(): array => $connection->batch($batch, cancel: $this->cancelledAt('HANG'))));
            self::assertNotContains('COMMIT', $this->engine->commands());
            self::assertTrue($connection->sessionState()->isEmpty());
            $connection->close();
        }
    }

    /** What is behind a COMMIT of the list that succeeds though it was cancelled is never written. */
    public function testACommitOfTheListThatSucceedsThoughItWasCancelledCounts(): void
    {
        foreach ([['BEGIN TRANSACTION', 'INSERT'], ['INSERT', 'INSERT']] as $behind) {
            $this->engine->reset();
            $connection = $this->connect();
            $stopped = self::stopped(fn(): array => $connection->batch(['INSERT', 'COMMIT', ...$behind], cancel: $this->cancelledAt('COMMIT')), 2);
            self::assertInstanceOf(CancelledException::class, $stopped->getPrevious());
            self::assertSame(['BEGIN', 'INSERT', 'COMMIT'], $this->engine->commands());
            $connection->close();
        }
    }

    /** A cancellation that comes once nothing is left to do changes nothing, as under the client's own COMMIT. */
    public function testABatchWhoseListEndedItIsDoneThoughItIsCancelledThen(): void
    {
        $connection = $this->connect();
        self::assertCount(2, $connection->batch(['INSERT', 'COMMIT'], cancel: $this->cancelledAt('COMMIT')));
        $connection->close();
    }

    /** The last COMMIT is refused, or never written for a cancellation, behind one of the list that saved something. */
    public function testALastCommitThatFailsBehindOneOfTheListSaysHowFarTheBatchCame(): void
    {
        $batch = ['INSERT', 'COMMIT', 'BEGIN TRANSACTION', 'NOTE'];
        $connection = $this->connect();
        [$this->engine->commitsBefore, $this->engine->conflicts] = [1, 1];
        self::assertInstanceOf(ServerException::class, self::stopped(static fn(): array => $connection->batch($batch), 4)->getPrevious());
        $stopped = self::stopped(fn(): array => $connection->batch($batch, cancel: $this->cancelledAt('NOTE')), 4);
        self::assertInstanceOf(CancelledException::class, $stopped->getPrevious());
        self::assertTrue($connection->sessionState()->isEmpty());
        $connection->close();
    }

    /**
     * @return iterable<string, array{list<string>, int, bool}>
     */
    public static function conflicts(): iterable
    {
        yield 'behind its COMMIT' => [['INSERT', 'COMMIT', 'CONFLICT'], 1, false];
        yield 'at its last COMMIT' => [['INSERT', 'COMMIT', 'BEGIN TRANSACTION', 'INSERT'], 1, false];
        yield 'with nothing saved' => [['INSERT', 'CONFLICT'], 0, true];
        yield 'with nothing saved behind its ROLLBACK' => [['INSERT', 'ROLLBACK', 'BEGIN TRANSACTION', 'CONFLICT'], 0, true];
    }

    /**
     * Work that ran a batch on another connection runs again for its conflict only when the batch saved nothing.
     *
     * @param list<string> $batch
     */
    #[DataProvider('conflicts')]
    public function testATransactionFunctionNeverRepeatsABatchThatSavedSomething(array $batch, int $before, bool $again): void
    {
        $connection = $this->connect();
        $other = $this->connect();
        [$this->engine->commitsBefore, $this->engine->conflicts] = [$before, 1];
        $runs = 0;
        $function = static function () use (&$runs, $other, $batch): array {
            $runs++;
            return $other->batch($batch);
        };
        $run = static fn(): array => $connection->runTransaction($function, new TransactionOptions(retry: new RetryPolicy(initialDelay: 0.001)));
        if ($again) {
            self::assertCount(\count($batch), $run());
        } else {
            self::assertInstanceOf(BatchException::class, self::failure($run));
        }
        self::assertSame($again ? 2 : 1, $runs);
        $connection->close();
        $other->close();
    }

    /** A lease given back while its batch runs ends the batch, whose next statement is never sent. */
    public function testALeaseGivenBackEndsItsBatchWhichKeepsItsAnswers(): void
    {
        $pool = $this->pool();
        $lease = $pool->acquire();
        $given = false;
        $this->engine->onStatement = static function (string $command) use (&$given): void {
            $given = $given || $command === 'COMMIT';
        };
        $this->waiter->onWait = static function () use (&$given, $lease): void {
            if ($given) {
                $lease->release();
            }
        };
        $stopped = self::failure(static fn(): array => $lease->batch(['INSERT', 'COMMIT', 'INSERT', 'INSERT']));
        self::assertInstanceOf(BatchException::class, $stopped);
        self::assertGreaterThanOrEqual(1, \count($stopped->outcomes));
        self::assertLessThanOrEqual(1, \count(array_keys(array_slice($this->engine->commands(), 3), 'INSERT', true)));
        $pool->close();
    }

    /** A migration the list began holds the session as a transaction does, so a batch that stops in it aborts it. */
    public function testABatchStoppedInAMigrationRollsItBack(): void
    {
        $connection = $this->connect();
        $cancel = new CancelHandle();
        $begins = 0;
        $this->engine->onStatement = static function (string $command) use (&$begins, $cancel): void {
            if ($command === 'BEGIN' && ++$begins === 2) {
                $cancel->cancel();
            }
        };
        self::stopped(static fn(): array => $connection->batch(['COMMIT', 'BEGIN MIGRATION 0', 'CREATE a'], cancel: $cancel), 2);
        self::assertSame(['BEGIN', 'COMMIT', 'BEGIN', 'ROLLBACK'], $this->engine->commands());
        self::assertTrue($connection->sessionState()->isEmpty());
        $connection->close();
    }

    /**
     * The statements of a transaction begun by hand may end it and begin another. A COMMIT in doubt is named by the one it was
     * sent into, and by none when the session holds none.
     */
    public function testATransactionBegunByHandNamesTheOneItsCommitWasSentInto(): void
    {
        foreach ([true, false] as $another) {
            $this->engine->reset();
            [$this->engine->commitsBefore, $this->engine->commitDrops] = [1, 1];
            $connection = $this->connect($this->options(reportUnknownCommitOutcomes: true));
            $transaction = $connection->begin();
            $transaction->execute('INSERT 1');
            $transaction->execute('COMMIT');
            if ($another) {
                $transaction->execute('BEGIN TRANSACTION');
                $transaction->execute('INSERT 2');
            }
            $failure = self::failure(static fn(): object => $transaction->commit());
            if ($another) {
                self::assertInstanceOf(TransactionOutcomeUnknownException::class, $failure);
                self::assertSame('12121212-1212-1212-1212-121212121212', $failure->transactionId->toString());
            } else {
                self::assertInstanceOf(ConnectionException::class, $failure);
            }
            $connection->close();
        }
    }

    /** A handle that is cancelled once the engine runs this command, which it then answers all the same unless it hangs. */
    private function cancelledAt(?string $command): CancelHandle
    {
        $cancel = new CancelHandle();
        $this->engine->onStatement = static function (string $ran) use ($command, $cancel): void {
            if ($ran === $command) {
                $cancel->cancel();
            }
        };
        return $cancel;
    }

    /**
     * The error of a batch that stopped at `$index`, with every answer before it.
     *
     * @param \Closure(): mixed $batch
     */
    private static function stopped(\Closure $batch, int $index): BatchException
    {
        $failure = self::failure($batch);
        self::assertInstanceOf(BatchException::class, $failure, $failure::class . ': ' . $failure->getMessage());
        self::assertSame($index, $failure->index);
        self::assertCount($index, $failure->outcomes);
        return $failure;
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
        self::fail('The batch succeeded.');
    }
}
