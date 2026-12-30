<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\ConnectionOptions;
use Mnemic\ErrorClass;
use Mnemic\Exception\BatchException;
use Mnemic\Exception\ConnectionLostException;
use Mnemic\Exception\NoServerException;
use Mnemic\Exception\ServerException;
use Mnemic\Internal\Failures;
use Mnemic\Internal\Group\SentAgain;
use Mnemic\Outcome;
use Mnemic\Pool;
use Mnemic\PoolOptions;
use Mnemic\RetryPolicy;
use Mnemic\SessionState;
use Mnemic\Statement;
use Mnemic\Tests\Support\Harness;
use Mnemic\Tests\Support\PlaysServers;
use Mnemic\Tests\Support\RecordingTelemetry;
use Mnemic\Tests\Support\ScriptedGroup;
use Mnemic\Transaction;
use Mnemic\TransactionOptions;
use Mnemic\Transport\Waiter;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;

/** How often, and for how long, a pool sends work again while the servers change, and what it fails with in the end. */
final class ServerGroupAttemptsTest extends TestCase
{
    use PlaysServers;

    private const string BUSY = 'Transient/BUSY, nothing in doubt';
    private const string CONFLICT = 'Conflict/WRITE_CONFLICT, in the transaction';

    /** The error after which the session still holds the transaction, so that the client sends a `ROLLBACK`. */
    private static function busyInItsTransaction(): string
    {
        return Harness::error(0, 'BUSY', ErrorClass::Transient, SessionState::TRANSACTION, outcome: "\x00");
    }

    #[DataProvider('waiters')]
    public function testAStatementIsSentAgainUntilTheTimeForAChangeIsOverAndFailsWithWhatFailedLast(bool $loop): void
    {
        self::play(['a' => ['tells' => self::WRITES, 'answers' => ['WORK' => [self::BUSY]]]], $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            $telemetry = new RecordingTelemetry();
            $pool = new Pool(self::url($group, 'a'), new PoolOptions(new ConnectionOptions(heartbeatInterval: 0.0, waiter: $waiter, telemetry: $telemetry, selectTimeout: 0.3), timers: ScriptedGroup::timers()));
            $began = $waiter->now();
            $error = self::failure(static fn() => $pool->execute('WORK'));
            self::assertInstanceOf(ServerException::class, $error);
            self::assertSame('BUSY', $error->errorCode);
            self::assertGreaterThan(0.29, $waiter->now() - $began);
            $sent = \count($group->servers['a']->received);
            self::assertGreaterThan(1, $sent);
            // The last failure is told with the attempt it ended, and not once more for the call.
            self::assertSame(array_fill(0, $sent, 'Transient/BUSY'), array_column($telemetry->ended, 1));
            $pool->close();
        });
    }

    #[DataProvider('waiters')]
    public function testTheLastFailureIsTheCauseWhenNoServerTakesWritesUntilTheTimeIsOver(bool $loop): void
    {
        self::play(['a' => ['tells' => self::WRITES, 'answers' => ['WORK' => [self::BUSY]]]], $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            $group->changeAfter(50, ['a' => self::NOBODY]);
            $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter, selectTimeout: 0.4));
            $error = self::failure(static fn() => $pool->execute('WORK'));
            self::assertInstanceOf(NoServerException::class, $error);
            self::assertSame('NO_WRITABLE_SERVER', $error->errorCode);
            self::assertSame('BUSY', Failures::server($error)?->errorCode);
            self::assertStringNotContainsStringIgnoringCase('nothing was sent', $error->getMessage());
            $pool->close();
        });
    }

    #[DataProvider('waiters')]
    public function testAStatementGoesToTheServerThatTakesOverAtOnceHoweverLongThePauseForTheOtherOne(bool $loop): void
    {
        $servers = ['a' => ['tells' => self::WRITES, 'answers' => ['WORK' => [self::BUSY]]], 'b' => ['tells' => self::READS]];
        self::play($servers, $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            $pool = new Pool(self::url($group, 'a', 'b'), self::poolOptions($waiter, selectTimeout: 10.0, timers: ScriptedGroup::timers(pauseFirstMs: 600_000, pauseMostMs: 600_000)));
            self::assertCount(1, $pool->query('ROWS')->toList());
            $began = $waiter->now();
            $group->changeAfter(100, ['a' => ['epoch' => 8, 'writable' => 'b'] + self::READS, 'b' => ['epoch' => 8] + self::WRITES]);
            $pool->execute('WORK');
            self::assertLessThan(5.0, $waiter->now() - $began);
            self::assertSame(['WORK'], array_values(array_filter($group->servers['a']->received, static fn(string $word): bool => $word === 'WORK')));
            self::assertSame(['WORK'], $group->servers['b']->received);
            $pool->close();
        });
    }

    #[DataProvider('waiters')]
    public function testABatchRunsAgainAfterALostRollbackAndNotAfterOneAnsweredWithAnError(bool $loop): void
    {
        foreach ([['(close)', 2], ['User/INVALID_STATEMENT, nothing in doubt', 1]] as [$rollback, $begun]) {
            $answers = ['INSERT' => [[self::busyInItsTransaction()], ['done']], 'ROLLBACK' => [$rollback]];
            self::play(['a' => ['tells' => self::WRITES, 'answers' => $answers]], $loop, static function (ScriptedGroup $group, Waiter $waiter) use ($begun): void {
                $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter));
                try {
                    self::assertCount(1, $pool->batch(['INSERT 1']));
                    self::assertSame(2, $begun, 'It ran again though its session may hold the transaction.');
                } catch (BatchException $error) {
                    self::assertSame(1, $begun, $error->getMessage());
                    self::assertSame('BUSY', Failures::server($error)?->errorCode);
                }
                self::assertCount($begun, array_filter($group->servers['a']->received, static fn(string $word): bool => $word === 'BEGIN'));
                self::assertSame(0, $pool->stats()->leased);
                $pool->close();
            });
        }
    }

    /** The server would say `committed` of the only transaction the batch had, which is not the whole batch. */
    #[DataProvider('waiters')]
    public function testABatchThatCommittedItselfNamesNoTransactionWhenACommitOfItIsInDoubt(bool $loop): void
    {
        foreach ([[[['(close)']], ['BEGIN', 'INSERT', 'COMMIT']], [[['done, no transaction'], ['(close)']], ['BEGIN', 'INSERT', 'COMMIT', 'JOIN', 'COMMIT']]] as [$commits, $sent]) {
            self::play(['a' => ['tells' => self::WRITES, 'answers' => ['COMMIT' => $commits, 'JOIN' => [Harness::mqlOk(0, SessionState::JOINED_TRANSACTION)]]], 'b' => ['tells' => self::READS]], $loop, static function (ScriptedGroup $group, Waiter $waiter) use ($sent): void {
                $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter));
                $error = self::failure(static fn() => $pool->batch(['INSERT 1', 'COMMIT', 'JOIN TRANSACTION']));
                self::assertInstanceOf(ConnectionLostException::class, $error);
                self::assertStringContainsString('may apply it twice', $error->getMessage());
                self::assertSame($sent, array_values(array_intersect($group->servers['a']->received, ['BEGIN', 'INSERT', 'COMMIT', 'JOIN', 'ROLLBACK'])));
                self::assertNotContains('BEGIN', $group->servers['b']->received);
                $pool->close();
            });
        }
    }

    /** The statement that failed first decides, whatever became of those behind it. */
    #[DataProvider('waiters')]
    public function testABatchIsSentAgainOrNotByTheStatementThatFailedFirst(bool $loop): void
    {
        $own = 'User/INVALID_STATEMENT, nothing in doubt';
        $passes = 'Transient/BUSY, nothing in doubt';
        foreach ([[$passes, 'done', 2], [$passes, $own, 2], [$own, $passes, 1]] as [$insert, $delete, $begun]) {
            $answers = ['INSERT' => [[$insert], ['done']], 'DELETE' => [[$delete], ['done']]];
            self::play(['a' => ['tells' => self::WRITES, 'answers' => $answers]], $loop, static function (ScriptedGroup $group, Waiter $waiter) use ($begun): void {
                $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter));
                $error = self::failureOrNull(static fn() => $pool->batch(['INSERT 1', 'DELETE 2']));
                self::assertCount($begun, array_keys($group->servers['a']->received, 'BEGIN', true));
                self::assertSame($begun === 2 ? null : [0, 'INVALID_STATEMENT'], $error instanceof BatchException ? [$error->index, Failures::server($error)?->errorCode] : $error);
                $pool->close();
            });
        }
    }

    /** The server refuses the first statement and ends the session while the client still queues the others. */
    #[DataProvider('waiters')]
    public function testABatchWhoseSessionEndsAsItIsQueuedFailsByTheStatementThatWasRefused(bool $loop): void
    {
        $answers = ['INSERT' => [['User/INVALID_STATEMENT, nothing in doubt', '(close)'], ['done']], 'DELETE' => ['done']];
        self::play(['a' => ['tells' => self::WRITES, 'answers' => $answers]], $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter));
            // The server gets on with its work as this parameter is written.
            $slow = new class ($group) extends \DateTimeImmutable {
                public function __construct(private readonly ScriptedGroup $group)
                {
                    parent::__construct('2026-12-29T00:00:00Z');
                }

                public function format(string $format): string
                {
                    $this->group->tick();
                    return parent::format($format);
                }
            };
            $error = self::failure(static fn() => $pool->batch(['INSERT 1', Statement::of('DELETE @at', ['at' => $slow]), 'DELETE 3', 'DELETE 4']));
            self::assertInstanceOf(BatchException::class, $error);
            self::assertSame([0, 'INVALID_STATEMENT'], [$error->index, Failures::server($error)?->errorCode], (string) $error->getPrevious()?->getMessage());
            self::assertCount(1, array_keys($group->servers['a']->received, 'BEGIN', true));
            $pool->close();
        });
    }

    public function testABatchMaySaveSomethingByItselfUnlessEachOfItsStatementsIsOneTheEndOfASessionTakesBack(): void
    {
        $takenBack = ['FROM [T]', 'with [x]', 'Insert 1', 'UPDATE', 'REPLACE', 'DELETE', 'SEAL', 'UNSEAL', "/* a /* b */ */ -- c\n INSERT"];
        self::assertFalse(SentAgain::maySave($takenBack));
        foreach (['COMMIT', 'ROLLBACK', 'GRANT', 'CREATE INDEX', 'INSERTED', 'INSERT1', 'POLISH [T]', "-- INSERT\n commit;", '', "\u{a0}INSERT"] as $other) {
            self::assertTrue(SentAgain::maySave([...$takenBack, $other]), $other);
            self::assertTrue(SentAgain::maySave([$other, ...$takenBack]), $other);
        }
    }

    #[DataProvider('waiters')]
    public function testABatchIsNeverSentAgainToAServerOfNoGroup(bool $loop): void
    {
        self::play(['a' => ['answers' => ['INSERT' => [['(close)'], ['done']]]]], $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter));
            self::assertInstanceOf(BatchException::class, self::failure(static fn() => $pool->batch(['INSERT 1', 'INSERT 2'])));
            self::assertSame(['BEGIN', 'INSERT'], $group->servers['a']->received);
            $pool->close();
        });
    }

    #[DataProvider('waiters')]
    public function testAFunctionRunsAgainForAsLongAsItsServerChangesHoweverFewConflictsItsOptionsAllow(bool $loop): void
    {
        $busy = [self::busyInItsTransaction()];
        $answers = ['WORK' => [$busy, $busy, $busy, [self::CONFLICT], $busy, $busy, $busy, $busy, ['done'], $busy]];
        self::play(['a' => ['tells' => self::WRITES, 'answers' => $answers]], $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter, selectTimeout: 5.0));
            $run = static fn(int $most): Outcome => $pool->runTransaction(
                static fn(Transaction $transaction): Outcome => $transaction->execute('WORK'),
                new TransactionOptions(retry: new RetryPolicy($most, 0.0, 0.0)),
            );
            $runs = static fn(): int => \count(array_filter($group->servers['a']->received, static fn(string $word): bool => $word === 'WORK'));
            $run(2);
            self::assertSame(9, $runs());
            // With one attempt a function that ran never runs again, whatever ended it.
            self::assertSame('BUSY', Failures::server(self::failure(static fn() => $run(1)))?->errorCode);
            self::assertSame(10, $runs());
            $pool->close();
        });
    }

    #[DataProvider('waiters')]
    public function testAFunctionGoesToTheServerThatTookOverDuringThePauseAfterAConflict(bool $loop): void
    {
        $servers = ['a' => ['tells' => self::WRITES, 'answers' => ['WORK' => [self::CONFLICT]]], 'b' => ['tells' => self::READS]];
        self::play($servers, $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            $pool = new Pool(self::url($group, 'a', 'b'), self::poolOptions($waiter, selectTimeout: 5.0));
            $changed = false;
            $pool->runTransaction(static function (Transaction $transaction) use ($group, &$changed): void {
                if (!$changed) {
                    $changed = true;
                    $group->changeAfter(20, ['a' => ['epoch' => 8, 'writable' => 'b'] + self::READS, 'b' => ['epoch' => 8] + self::WRITES]);
                }
                $transaction->execute('WORK');
            }, new TransactionOptions(retry: new RetryPolicy(30, 0.1, 0.1)));
            self::assertSame(['BEGIN', 'WORK', 'COMMIT'], $group->servers['b']->received);
            self::assertSame(0, $pool->stats()->leased);
            $pool->close();
        });
    }
}
