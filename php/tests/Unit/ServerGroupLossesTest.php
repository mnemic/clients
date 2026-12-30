<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\CancelHandle;
use Mnemic\ErrorClass;
use Mnemic\Exception\ConnectionLostException;
use Mnemic\Exception\InvalidOperationException;
use Mnemic\Exception\ServerException;
use Mnemic\Exception\TransactionOutcomeUnknownException;
use Mnemic\Pool;
use Mnemic\Protocol\RequestOptions;
use Mnemic\RetryPolicy;
use Mnemic\Rows;
use Mnemic\ServerState;
use Mnemic\SessionState;
use Mnemic\Tests\Support\Harness;
use Mnemic\Tests\Support\Kit;
use Mnemic\Tests\Support\PlaysServers;
use Mnemic\Tests\Support\ScriptedConnection;
use Mnemic\Tests\Support\ScriptedGroup;
use Mnemic\Tests\Support\ScriptedServer;
use Mnemic\Transaction;
use Mnemic\TransactionOptions;
use Mnemic\TransactionOutcome;
use Mnemic\Transport\Waiter;
use Mnemic\Uuid;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;
use Revolt\EventLoop;

/**
 * What the pools of the clients got wrong while every trace and scenario of the kit passed: a loss nobody notes, work that
 * runs again after an error of somebody else, a call that never ends, and one that goes round without a wait.
 */
final class ServerGroupLossesTest extends TestCase
{
    use PlaysServers;

    /** The ways of a write that lose its position without an error. */
    private const array NOT_FAILING = [
        'the pool, answered without a position', 'a lease, a COMMIT without a position', 'a lease, rolled back', 'a function, a write after its own COMMIT',
        'the pool, rows closed early', 'the pool, rows left', 'the pool, rows cancelled',
    ];

    private const string ID = '0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13';

    /** The connection of somebody else ended, or their commit is unknown: that says nothing of this transaction. */
    #[DataProvider('waiters')]
    public function testAFunctionThatFailsByWhatAnotherPoolToldItDoesNotRunAgain(bool $loop): void
    {
        $lost = new ConnectionLostException('The connection of another pool ended.');
        $foreign = [
            $lost,
            TransactionOutcomeUnknownException::unanswered(Uuid::parse(self::ID), $lost),
            ServerException::of('Another session ended.', ErrorClass::Cancellation, 'SESSION_TERMINATED', null, null),
            new \RuntimeException('Wrapped.', 0, $lost),
        ];
        foreach ([['tells' => self::WRITES], []] as $server) {
            self::play(['a' => $server], $loop, static function (ScriptedGroup $group, Waiter $waiter) use ($foreign): void {
                $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter));
                foreach ($foreign as $error) {
                    $group->servers['a']->received = [];
                    self::assertSame($error, self::failure(static fn() => $pool->runTransaction(static function (Transaction $transaction) use ($error): never {
                        $transaction->execute('WORK');
                        throw $error;
                    })));
                    self::assertSame(['BEGIN', 'WORK'], $group->servers['a']->received, $error::class);
                }
                $pool->close();
            });
        }
    }

    /** An error that may pass runs it again, whoever answered with it, since its transaction was rolled back. */
    #[DataProvider('waiters')]
    public function testAFunctionThatThrowsAnErrorThatMayPassRunsAgain(bool $loop): void
    {
        foreach ([['tells' => self::WRITES], []] as $server) {
            self::play(['a' => $server], $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
                $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter));
                foreach ([ErrorClass::Transient, ErrorClass::Conflict, ErrorClass::ResourcePressure] as $class) {
                    $group->servers['a']->received = [];
                    $runs = 0;
                    $pool->runTransaction(static function (Transaction $transaction) use (&$runs, $class): void {
                        $transaction->execute('WORK');
                        if (++$runs === 1) {
                            throw new \RuntimeException('Wrapped.', 0, ServerException::of('Another server is busy.', $class, 'BUSY', null, null));
                        }
                    });
                    self::assertSame(['BEGIN', 'WORK', 'BEGIN', 'WORK', 'COMMIT'], $group->servers['a']->received);
                    self::assertSame(2, $runs);
                }
                $pool->close();
            });
        }
    }

    /** What the function sent as text is a COMMIT too: once it may have taken effect, no failure runs the work again. */
    #[DataProvider('waiters')]
    public function testAFunctionThatSentItsOwnCommitNeverRunsAgain(bool $loop): void
    {
        $commits = ['lost' => ['(close)'], 'in doubt' => ['Transient/BUSY, in doubt'], 'done' => ['done']];
        foreach (['tells', 'tells, direct', 'alone'] as $how) {
            foreach ($commits as $name => $answer) {
                $server = ($how === 'alone' ? [] : ['tells' => self::WRITES]) + ['answers' => ['COMMIT' => $answer]];
                self::play(['a' => $server], $loop, static function (ScriptedGroup $group, Waiter $waiter) use ($how, $name): void {
                    $pool = new Pool(self::url($group, 'a') . ($how === 'tells, direct' ? '?direct=true' : ''), self::poolOptions($waiter));
                    self::failure(static fn() => $pool->runTransaction(static function (Transaction $transaction): never {
                        $transaction->execute('WORK');
                        $transaction->execute('COMMIT');
                        throw ServerException::of('Another server is busy.', ErrorClass::Transient, 'BUSY', null, null);
                    }));
                    self::assertSame(['BEGIN', 'WORK', 'COMMIT'], $group->servers['a']->received, $how . ', ' . $name);
                    $pool->close();
                });
            }
        }
    }

    /** Whoever sent the write, and however its answer was lost: a read right after it waits for nothing older. */
    #[DataProvider('losses')]
    public function testAWriteWhoseAnswerIsLostIsNoOldDataToTheNextRead(bool $loop, bool $direct, string $way): void
    {
        $answers = ['OTHER' => ['position 7, current', 'done'], 'WORK' => match ($way) {
            'a lease, in doubt' => ['Transient/BUSY, in doubt'],
            'a lease, in doubt after its position', 'the pool, in doubt after its position' => ['position 9, current', 'Transient/BUSY, in doubt'],
            'a function, a GRANT lost', 'a function, a GRANT in doubt' => ['done, in the transaction'],
            'a lease, broken off after its position', 'the pool, broken off after its position' => ['position 9, current', '(close)'],
            'a lease, no answer in time', 'the pool, no answer in time' => ['(deaf)', ['waitMs' => 60_000]],
            'the pool, answered without a position' => ['done'],
            'a lease, COMMIT as text', 'a transaction by hand', 'a function that sends its COMMIT', 'a function, never settled', 'a function, cancelled at its COMMIT', 'a batch' => ['done'],
            'the pool, answered as unknown' => [Harness::error(0, 'COMMIT_OUTCOME_UNKNOWN', ErrorClass::Cancellation)],
            'a lease, a COMMIT without a position', 'a lease, rolled back', 'a function, a write after its own COMMIT' => ['done'],
            default => ['(close)'],
        }, 'COMMIT' => match ($way) {
            'a function, cancelled at its COMMIT' => [['waitMs' => 100], '(close)'],
            'a lease, a COMMIT without a position' => ['done'],
            'a lease, a write after its own COMMIT', 'a function, a write after its own COMMIT', 'a batch, a write after its own COMMIT' => ['position 7, current', 'done'],
            default => ['(close)'],
        }, 'ROLLBACK' => ['done, no transaction'], 'INSERT' => ['(close)'], 'GRANT' => str_ends_with($way, 'in doubt') ? ['Transient/BUSY, in doubt'] : ['(close)'], 'LATE' => ['schema', 'row', ['waitMs' => 200], 'end of rows'], 'SHOW' => ['(close)'], 'ROWS' => ['schema', 'row', 'end of rows'], 'GONE' => ['schema', 'row', '(close)']];
        $servers = ['a' => ['tells' => self::WRITES, 'answers' => $answers], 'b' => ['tells' => self::READS]];
        self::play($servers, $loop, static function (ScriptedGroup $group, Waiter $waiter) use ($direct, $way): void {
            $pool = new Pool(self::url($group, 'a') . ($direct ? '?direct=true' : ''), self::poolOptions($waiter, cancelGrace: 0.1));
            $pool->execute('OTHER');
            $read = static fn() => $pool->query('ROWS', options: new RequestOptions(reads: 'read-only', staleness: 5.0))->toList();
            $read();
            self::assertSame(['maxStalenessMs' => 5000, 'minPosition' => 7], self::lastOrder($group)[2]);
            $lease = str_starts_with($way, 'a lease') || $way === 'a transaction by hand' ? $pool->acquire() : null;
            $cancel = new CancelHandle();
            $rows = null;
            $error = self::failureOrNull(static function () use ($way, $lease, $pool, $waiter, $cancel, &$rows): mixed {
                return match ($way) {
                    'a lease', 'a lease, in doubt', 'a lease, in doubt after its position', 'a lease, broken off after its position' => $lease?->execute('WORK'),
                    'a lease, no answer in time' => $lease?->execute('WORK', timeout: 0.05),
                    'a lease, rows' => $lease?->query('GONE')->toList(),
                    'a lease, COMMIT as text' => [$lease?->execute('BEGIN'), $lease?->execute('WORK'), $lease?->execute('COMMIT')],
                    'a transaction by hand' => $lease?->begin()->commit(),
                    'a function that sends its COMMIT' => $pool->runTransaction(static function (Transaction $transaction): void {
                        try {
                            $transaction->execute('WORK');
                            $transaction->execute('COMMIT');
                        } catch (\Throwable) {
                            // It asks nobody what became of it.
                        }
                    }),
                    'a function, never settled' => $pool->runTransaction(static fn(Transaction $transaction) => $transaction->execute('WORK')),
                    'a function, cancelled at its COMMIT' => $pool->runTransaction(static function (Transaction $transaction) use ($waiter, $cancel): void {
                        $transaction->execute('WORK');
                        self::later($waiter, 0.05, $cancel->cancel(...));
                    }, cancel: $cancel),
                    'a batch' => $pool->batch(['WORK']),
                    'a batch, a write after its own COMMIT' => $pool->batch(['COMMIT', 'WORK']),
                    'a batch, a write after its own ROLLBACK' => $pool->batch(['ROLLBACK', 'WORK']),
                    'a lease, a batch with a write after its own ROLLBACK' => $lease?->batch(['ROLLBACK', 'WORK']),
                    'a lease, a COMMIT without a position' => [$lease?->execute('BEGIN'), $lease?->execute('WORK'), $lease?->execute('COMMIT')],
                    'a lease, rolled back' => [$lease?->execute('BEGIN'), $lease?->execute('WORK'), $lease?->execute('ROLLBACK')],
                    'a lease, lost in a transaction' => [$lease?->execute('BEGIN'), $lease?->execute('INSERT')],
                    'a lease, a GRANT lost in a transaction', 'a lease, in a transaction, a GRANT in doubt' => [$lease?->execute('BEGIN'), $lease?->execute('GRANT')],
                    'a function, a GRANT lost', 'a function, a GRANT in doubt' => $pool->runTransaction(static function (Transaction $transaction): void {
                        $transaction->execute('WORK');
                        $transaction->execute('GRANT');
                    }, new TransactionOptions(retry: new RetryPolicy(maxAttempts: 1))),
                    'a lease, a write after its own COMMIT' => [$lease?->execute('BEGIN'), $lease?->execute('COMMIT'), $lease?->execute('WORK')],
                    'a function, a write after its own COMMIT' => $pool->runTransaction(static function (Transaction $transaction): void {
                        $transaction->execute('COMMIT');
                        $transaction->execute('WORK');
                    }),
                    'the pool, rows closed early' => $pool->query('LATE')->close(),
                    'the pool, rows left' => self::leave($pool->query('LATE')),
                    'the pool, rows cancelled' => self::cancelAfterOne($rows = $pool->query('LATE', cancel: $cancel), $cancel, $waiter),
                    'the pool, rows' => $pool->query('GONE')->toList(),
                    'the pool, no answer in time' => $pool->execute('WORK', timeout: 0.05),
                    default => $pool->execute('WORK'),
                };
            });
            self::assertSame(\in_array($way, self::NOT_FAILING, true), $error === null, $way . ': ' . $error?->getMessage());
            $lease?->release();
            $read();
            $kept = \in_array($way, ['a lease, rolled back', 'a lease, lost in a transaction'], true);
            self::assertSame(['ROWS', $kept ? ['maxStalenessMs' => 5000, 'minPosition' => 7] : ['maxStalenessMs' => 0, 'minPosition' => null]], \array_slice(self::lastOrder($group), 1));
            unset($rows);
            $pool->close();
        });
    }

    /**
     * What a batch that failed had saved by itself, and where: the statements, what the server answers to each of them, and the
     * position the next read must have, or null for one that must be current, since nobody told where the write is.
     */
    private const array SAVED_BY_ITSELF = [
        [['INSERT 1', 'COMMIT', 'INSERT 2'], [['done, in the transaction'], ['position 7, current', 'done, no transaction'], ['User/INVALID_STATEMENT, nothing in doubt']], 7],
        [['INSERT 1', 'COMMIT', 'INSERT 2'], [['done, in the transaction'], ['position 7, current', 'done, no transaction'], ['Transient/BUSY, nothing in doubt']], 7],
        [['ROLLBACK', 'INSERT 1', 'INSERT 2'], [['position 7, current', 'done, no transaction'], ['position 9, current', 'done, no transaction'], ['User/INVALID_STATEMENT, nothing in doubt']], 9],
        [['INSERT 1', 'COMMIT', 'INSERT 2'], [['done, in the transaction'], ['done, no transaction'], ['User/INVALID_STATEMENT, nothing in doubt']], null],
        [['ROLLBACK', 'INSERT 1', 'INSERT 2'], [['done, no transaction'], ['done, no transaction'], ['User/INVALID_STATEMENT, nothing in doubt']], null],
        [['INSERT 1', 'COMMIT'], [['done, in the transaction'], ['Transient/BUSY, in doubt']], null],
        [['INSERT 1', 'GRANT'], [['done, in the transaction'], ['Transient/BUSY, in doubt']], null],
        [['INSERT 1', 'COMMIT'], [['done, in the transaction'], ['position 9, current', 'Transient/BUSY, in doubt']], null],
        [['INSERT 1', 'COMMIT'], [['done, in the transaction'], ['position 9, current', '(close)']], null],
        [['INSERT 1', 'COMMIT', 'INSERT 2'], [['done, in the transaction'], ['position 7, current', 'done, no transaction'], ['Transient/BUSY, in doubt']], null],
        [['ROLLBACK', 'INSERT 1', 'INSERT 2'], [['position 7, current', 'done, no transaction'], ['position 9, current', 'done, no transaction'], ['Transient/BUSY, in doubt']], null],
        [['INSERT 1', 'COMMIT'], [['done, in the transaction'], ['(close)']], null],
        [['INSERT 1', 'GRANT'], [['done, in the transaction'], ['(close)']], null],
        [['ROLLBACK', 'INSERT 1', 'INSERT 2'], [['position 7, current', 'done, no transaction'], ['position 9, current', 'done, no transaction'], ['(close)']], null],
    ];

    #[DataProvider('waiters')]
    public function testWhatAFailedBatchSavedByItselfIsNotMissedByTheNextRead(bool $loop): void
    {
        $missed = [];
        $migration = [['COMMIT', 'BEGIN MIGRATION 0', 'COMMIT MIGRATION'], [['position 7, current', 'done, no transaction'], [Harness::mqlOk(0, SessionState::MIGRATION)], ['(close)']], null];
        foreach ([...self::SAVED_BY_ITSELF, $migration] as [$statements, $answers, $position]) {
            foreach (['pool', 'lease'] as $how) {
                $read = self::readAfterBatch($loop, $how, $statements, $answers);
                // A current read has every write, and needs no position.
                if ($read['maxStalenessMs'] !== 0 && ($position === null || $read['minPosition'] < $position)) {
                    $missed[] = $how . ': ' . json_encode([$statements, $answers, $read], \JSON_THROW_ON_ERROR | \JSON_INVALID_UTF8_SUBSTITUTE);
                }
            }
        }
        self::assertSame([], $missed);
    }

    #[DataProvider('waiters')]
    public function testAFailedBatchThatSavedNothingLetsTheNextReadBeAsOldAsItAsks(bool $loop): void
    {
        foreach (['User/INVALID_STATEMENT, nothing in doubt', '(close)'] as $answer) {
            foreach (['pool', 'lease'] as $how) {
                $read = self::readAfterBatch($loop, $how, ['INSERT 1', 'INSERT 2'], [['done, in the transaction'], [$answer]]);
                // The pool sends one whose connection was lost again, which then succeeds.
                self::assertSame(['maxStalenessMs' => 60_000, 'minPosition' => $how === 'pool' && $answer === '(close)' ? 7 : null], $read, $how . ', ' . $answer);
            }
        }
    }

    #[DataProvider('waiters')]
    public function testABatchCancelledAsACommitOfItsOwnWasLostIsNotMissedByTheNextRead(bool $loop): void
    {
        foreach (['pool', 'lease'] as $how) {
            $read = self::readAfterBatch($loop, $how, ['INSERT 1', 'COMMIT'], [['done, in the transaction'], [['waitMs' => 300], '(close)']], 0.05);
            self::assertSame(['maxStalenessMs' => 0, 'minPosition' => null], $read, $how);
        }
    }

    /**
     * What a read that may be a minute old is declared with after a batch, to whose statements the server gave each its answer.
     *
     * @param list<string> $statements
     * @param list<list<mixed>> $answers
     *
     * @return array<string, mixed>
     */
    private static function readAfterBatch(bool $loop, string $how, array $statements, array $answers, ?float $cancelsAfter = null): array
    {
        $bounds = [];
        self::play(['a' => ['tells' => self::WRITES], 'b' => ['tells' => self::READS]], $loop, static function (ScriptedGroup $group, Waiter $waiter) use ($how, $statements, $answers, $cancelsAfter, &$bounds): void {
            $begun = false;
            $group->decides = static function (ScriptedServer $server, ScriptedConnection $connection, string $text) use (&$begun, &$answers): array {
                if ($text === 'ROWS') {
                    return ['schema', 'row', 'end of rows'];
                }
                if (!$begun) {
                    $begun = true;
                    return ['began'];
                }
                return array_shift($answers) ?? match (explode(' ', $text)[0]) {
                    'BEGIN' => ['began'],
                    'INSERT' => ['done, in the transaction'],
                    'COMMIT' => ['position 7, current', 'done, no transaction'],
                    default => ['done, no transaction'],
                };
            };
            $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter));
            $lease = $how === 'lease' ? $pool->acquire() : null;
            $cancel = new CancelHandle();
            if ($cancelsAfter !== null) {
                self::later($waiter, $cancelsAfter, $cancel->cancel(...));
            }
            self::failureOrNull(static fn() => ($lease ?? $pool)->batch($statements, cancel: $cancel));
            $lease?->release();
            self::assertCount(1, $pool->query('ROWS', options: new RequestOptions(reads: 'read-only', staleness: 60.0))->toList());
            $bounds = Kit::object(self::lastOrder($group)[2]);
            $pool->close();
        });
        return $bounds;
    }

    /**
     * What a statement saves does not hang on what else the session still has to answer: it runs once that is done, outside a
     * transaction as far as anyone knows.
     */
    #[DataProvider('statementsBehindOthers')]
    public function testAWriteLostBehindAnotherStatementOfItsSessionIsNotMissedByTheNextRead(bool $loop, string $behind, int $staleness): void
    {
        $read = null;
        self::play(['a' => ['tells' => self::WRITES], 'b' => ['tells' => self::READS]], $loop, static function (ScriptedGroup $group, Waiter $waiter) use ($behind, &$read): void {
            $group->decides = static fn(ScriptedServer $server, ScriptedConnection $connection, string $text): array => match ($text) {
                'ROWS' => ['schema', 'row', 'end of rows'],
                'LATE' => ['schema', 'row', ['waitMs' => 60], 'position 7, current', 'end of rows'],
                'BEGIN' => [['waitMs' => 30], 'began'],
                'COMMIT' => [['waitMs' => 60], 'position 7, current', 'done, no transaction'],
                'INSERT 1' => [['waitMs' => 30], 'position 7, current', 'done, no transaction'],
                'UPDATE 1' => [['waitMs' => 30], 'done, in the transaction'],
                default => ['(close)'],
            };
            $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter));
            $lease = $pool->acquire();
            $rows = $behind === 'rows' ? $lease->query('LATE') : null;
            if ($behind === 'a write in a transaction') {
                $lease->execute('BEGIN');
            }
            $texts = match ($behind) {
                'rows' => [['INSERT 2']],
                'a write' => [['INSERT 1'], ['INSERT 2']],
                'a COMMIT sent before its BEGIN was answered' => [['BEGIN', 'INSERT 2'], ['COMMIT']],
                default => [['UPDATE 1'], ['INSERT 2']],
            };
            $send = static function (string ...$each) use ($lease): void {
                foreach ($each as $mql) {
                    self::failureOrNull(static fn() => $lease->execute($mql));
                }
            };
            if (\count($texts) === 1) {
                $send(...$texts[0]);
            } else {
                $done = 0;
                foreach ($texts as $each) {
                    EventLoop::queue(static function () use ($send, $each, &$done): void {
                        $send(...$each);
                        $done++;
                    });
                }
                self::until($waiter, static function () use (&$done): bool {
                    return $done === 2;
                }, 'both ended');
            }
            unset($rows);
            $lease->release();
            self::assertCount(1, $pool->query('ROWS', options: new RequestOptions(reads: 'read-only', staleness: 60.0))->toList());
            $read = Kit::object(self::lastOrder($group)[2]);
            $pool->close();
        });
        self::assertIsArray($read);
        self::assertSame($staleness, $read['maxStalenessMs']);
    }

    /** @return \Generator<string, array{bool, string, int}> */
    public static function statementsBehindOthers(): \Generator
    {
        yield 'rows, blocking' => [false, 'rows', 0];
        yield 'rows, on an event loop' => [true, 'rows', 0];
        yield 'a write' => [true, 'a write', 0];
        yield 'a COMMIT sent before its BEGIN was answered' => [true, 'a COMMIT sent before its BEGIN was answered', 0];
        yield 'a write in a transaction, which saves nothing' => [true, 'a write in a transaction', 60_000];
    }

    /** A `BEGIN MIGRATION` leaves a doubt of its own, which a current answer ends, so that only the `COMMIT MIGRATION` counts. */
    #[DataProvider('waiters')]
    public function testALostCommitMigrationIsNotMissedByTheNextRead(bool $loop): void
    {
        self::play(['a' => ['tells' => self::WRITES], 'b' => ['tells' => self::READS]], $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            $group->decides = static fn(ScriptedServer $server, ScriptedConnection $connection, string $text): array => match ($text) {
                'ROWS' => ['schema', 'row', 'end of rows'],
                'BEGIN MIGRATION 0' => [Harness::mqlOk(0, SessionState::MIGRATION)],
                'COMMIT MIGRATION' => ['(close)'],
                default => ['position 7, current', 'done, no transaction'],
            };
            $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter));
            $staleness = static function () use ($pool, $group): mixed {
                self::assertCount(1, $pool->query('ROWS', options: new RequestOptions(reads: 'read-only', staleness: 60.0))->toList());
                return Kit::object(self::lastOrder($group)[2])['maxStalenessMs'];
            };
            $lease = $pool->acquire();
            $lease->execute('BEGIN MIGRATION 0');
            $pool->execute('OTHER');
            self::assertSame(60_000, $staleness());
            self::assertInstanceOf(\Throwable::class, self::failureOrNull(static fn() => $lease->execute('COMMIT MIGRATION')));
            $lease->release();
            self::assertSame(0, $staleness());
            $pool->close();
        });
    }

    /** A read whose connection is there already leaves within the same millisecond as the client learned of the loss. */
    #[DataProvider('waiters')]
    public function testACurrentAnswerRightAfterALostWriteEndsTheDoubt(bool $loop): void
    {
        $reader = ['tells' => self::READS, 'answers' => ['ROWS' => ['schema', 'position 9, current', 'end of rows']]];
        self::play(['a' => ['tells' => self::WRITES, 'answers' => ['WORK' => ['(close)']]], 'b' => $reader], $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter));
            $read = static function () use ($pool, $group): mixed {
                self::assertSame([], $pool->query('ROWS', options: new RequestOptions(reads: 'read-only', staleness: 60.0))->toList());
                return self::lastOrder($group)[2];
            };
            $read();
            for ($round = 0; $round < 10; $round++) {
                self::failure(static fn() => $pool->execute('WORK'));
                self::assertSame(['maxStalenessMs' => 0, 'minPosition' => null], $read(), 'round ' . $round);
                self::assertSame(['maxStalenessMs' => 60_000, 'minPosition' => 9], $read(), 'round ' . $round);
            }
            $pool->close();
        });
    }

    /** The caller stopped the batch, whatever comes of its statement then, so only the caller starts it again. */
    #[DataProvider('waiters')]
    public function testABatchItsCallerStoppedIsNotSentAgain(bool $loop): void
    {
        foreach (['(silent)', '(close)', 'Transient/BUSY, nothing in doubt', 'SessionTerminated'] as $end) {
            foreach (['timeout', 'cancel'] as $stop) {
                $first = [['waitMs' => $end === '(silent)' ? 5_000 : 200], $end === '(silent)' ? 'done' : $end];
                self::play(['a' => ['tells' => self::WRITES, 'answers' => ['INSERT' => [$first, ['done']]]]], $loop, static function (ScriptedGroup $group, Waiter $waiter) use ($stop, $end): void {
                    $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter, cancelGrace: 0.5));
                    $cancel = new CancelHandle();
                    if ($stop === 'cancel') {
                        self::later($waiter, 0.1, $cancel->cancel(...));
                    }
                    self::failure(static fn() => $pool->batch(['INSERT'], timeout: $stop === 'timeout' ? 0.1 : null, cancel: $cancel));
                    self::assertSame(['BEGIN', 'INSERT'], $group->servers['a']->received, $stop . ', ' . $end);
                    $pool->close();
                });
            }
        }
    }

    /** The position of its COMMIT was told, so its failure afterwards hides nothing. */
    #[DataProvider('waiters')]
    public function testAFunctionThatFailsAfterItsOwnCommitLosesNoWrite(bool $loop): void
    {
        $answers = ['COMMIT' => ['position 7, current', 'done'], 'ROWS' => ['schema', 'row', 'end of rows']];
        self::play(['a' => ['tells' => self::WRITES, 'answers' => $answers], 'b' => ['tells' => self::READS]], $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter));
            $error = self::failureOrNull(static fn() => $pool->runTransaction(static function (Transaction $transaction): void {
                $transaction->execute('WORK');
                $transaction->execute('COMMIT');
                throw new \DomainException('It has other things to do.');
            }));
            self::assertInstanceOf(\DomainException::class, $error);
            self::assertCount(1, $pool->query('ROWS', options: new RequestOptions(reads: 'read-only', staleness: 5.0))->toList());
            self::assertSame(['maxStalenessMs' => 5000, 'minPosition' => 7], self::lastOrder($group)[2]);
            $pool->close();
        });
    }

    /** @return \Generator<string, array{bool, bool, string}> */
    public static function losses(): \Generator
    {
        $ways = [
            'a lease', 'a lease, in doubt', 'a lease, no answer in time', 'a lease, rows', 'a lease, COMMIT as text', 'a transaction by hand',
            'a function that sends its COMMIT', 'a function, never settled', 'a function, cancelled at its COMMIT', 'a batch', 'the pool', 'the pool, rows', 'the pool, no answer in time',
            'the pool, answered without a position', 'the pool, answered as unknown', 'a lease, a COMMIT without a position', 'a lease, rolled back',
            'a lease, lost in a transaction', 'a lease, a GRANT lost in a transaction', 'a lease, a write after its own COMMIT', 'a function, a write after its own COMMIT',
            'the pool, rows closed early', 'the pool, rows left', 'the pool, rows cancelled', 'a batch, a write after its own COMMIT',
            'a batch, a write after its own ROLLBACK', 'a lease, a batch with a write after its own ROLLBACK',
            'a lease, in doubt after its position', 'the pool, in doubt after its position',
            'a lease, broken off after its position', 'the pool, broken off after its position',
            'a lease, in a transaction, a GRANT in doubt', 'a function, a GRANT lost', 'a function, a GRANT in doubt',
        ];
        foreach ($ways as $way) {
            foreach (['on an event loop' => true, 'blocking' => false] as $name => $loop) {
                yield $way . ', ' . $name => [$loop, false, $way];
                yield $way . ', direct, ' . $name => [$loop, true, $way];
            }
        }
    }

    /** Whether rows were handed out or not, the application is told which transaction it is. */
    #[DataProvider('waiters')]
    public function testRowsOfAWriteThatEndWithTheConnectionNameItsTransaction(bool $loop): void
    {
        self::play(['a' => ['tells' => self::WRITES, 'answers' => ['GONE' => ['schema', 'row', '(close)']]]], $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter));
            $lease = $pool->acquire();
            foreach ([static fn() => $pool->query('GONE')->toList(), static fn() => $lease->query('GONE')->toList()] as $rows) {
                $error = self::failure($rows);
                self::assertInstanceOf(TransactionOutcomeUnknownException::class, $error);
            }
            $lease->release();
            $pool->close();
        });
    }

    /** The question changes nothing, so it is asked again, and nobody has to doubt what the question itself did. */
    #[DataProvider('waiters')]
    public function testAQuestionWhoseAnswerIsLostIsAskedAgainAndNamesTheTransactionItAsksOf(bool $loop): void
    {
        $committed = ['schema of an outcome', 'committed', 'end of rows'];
        $rows = ['schema', 'row', 'end of rows'];
        self::play(['a' => ['tells' => self::WRITES, 'answers' => ['SHOW' => [['(close)'], ['Transient/BUSY, nothing in doubt'], $committed, ['(close)']], 'ROWS' => $rows]]], $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter));
            self::assertSame(TransactionOutcome::COMMITTED, $pool->transactionOutcome(self::ID, 1.0, 1.0)->state);
            $began = $waiter->now();
            $error = self::failure(static fn() => $pool->transactionOutcome(self::ID, 1.0, 1.0));
            self::assertInstanceOf(TransactionOutcomeUnknownException::class, $error);
            self::assertSame(self::ID, $error->transactionId->toString());
            self::assertLessThan(3.0, $waiter->now() - $began);
            self::assertCount(1, $pool->query('ROWS', options: new RequestOptions(reads: 'prefer-read-only', staleness: 5.0))->toList());
            self::assertSame(['maxStalenessMs' => 5000, 'minPosition' => null], self::lastOrder($group)[2]);
            $pool->close();
        });
    }

    /** Calls that wait for a place, for their turn to open a connection and for a server that takes writes. */
    public function testEveryCallThatWaitsEndsWhenThePoolCloses(): void
    {
        foreach (['a place' => self::WRITES, 'a server' => self::NOBODY] as $what => $tells) {
            self::play(['a' => ['tells' => $tells], 'b' => ['tells' => self::READS]], true, static function (ScriptedGroup $group, Waiter $waiter) use ($what): void {
                for ($round = 0; $round < 50; $round++) {
                    $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter, maxConnections: 1 + $round % 2, acquireTimeout: 30.0, selectTimeout: 30.0, closeTimeout: 0.02));
                    $lease = $what === 'a place' ? $pool->acquire() : null;
                    [$ended, $errors] = [0, []];
                    for ($call = 0; $call < 100; $call++) {
                        EventLoop::queue(static function () use ($pool, &$ended, &$errors): void {
                            try {
                                $pool->execute('WORK');
                            } catch (\Throwable $error) {
                                $errors[$error::class] = ($errors[$error::class] ?? 0) + 1;
                            }
                            $ended++;
                        });
                    }
                    if ($round % 5 !== 0) {
                        $waiter->wait(null, 0, $waiter->now() + ($round % 5) / 1000);
                    }
                    EventLoop::queue($pool->close(...));
                    $lease === null ? null : EventLoop::queue($lease->release(...));
                    $until = $waiter->now() + 2.0;
                    while ($ended < 100 && $waiter->now() < $until) {
                        $waiter->wait(null, 0, $waiter->now() + 0.001);
                    }
                    self::assertSame(100, $ended, $what . ', round ' . $round);
                    self::assertSame([], array_diff(array_keys($errors), [InvalidOperationException::class]), $what . ', round ' . $round);
                }
            });
        }
    }

    /** A balancer, or a floating address: the connections it led to once stay those of their server. */
    #[DataProvider('addresses')]
    public function testAnAddressThatLeadsToAnotherServerSendsNoCallRoundInCircles(bool $loop, bool $toldAnswers): void
    {
        $two = static fn(array $tells): array => ['tells' => ['servers' => ['a', 'b']] + $tells];
        self::play(['a' => $two(self::WRITES), 'b' => $two(self::READS), 'x' => []], $loop, static function (ScriptedGroup $group, Waiter $waiter) use ($toldAnswers): void {
            [$a, $b, $x] = [$group->servers['a'], $group->servers['b'], $group->servers['x']];
            $x->leadsTo = $a;
            if (!$toldAnswers) {
                $a->listensNoMore();
                $b->listensNoMore();
            }
            $pool = new Pool(self::url($group, 'x'), self::poolOptions($waiter, selectTimeout: 1.0));
            $leases = [$pool->acquire(), $pool->acquire()];
            $leases[0]->release();
            $x->leadsTo = $b;
            [$connects, $began, $used] = [$a->connects + $b->connects, $waiter->now(), self::processorTime()];
            $results = [];
            for ($call = 0; $call < 6; $call++) {
                $results[] = self::failureOrNull(static fn() => $pool->execute('WORK'))?->getMessage();
                $results[] = self::failureOrNull(static fn() => $pool->query('ROWS', options: new RequestOptions(reads: 'nearest'))->toList())?->getMessage();
                if ($call === 2) {
                    // The connection the first server had goes, too.
                    $leases[1]->release();
                    foreach ($a->connections as $connection) {
                        $connection->close();
                    }
                }
            }
            self::assertSame([null], array_values(array_unique($results)));
            // The call and the watch may both go by the balancer once, and the watch's answer may end the call's opening once.
            self::assertLessThan(7, $a->connects + $b->connects - $connects);
            self::assertLessThan(1.0, $waiter->now() - $began);
            self::assertLessThan(0.5, self::processorTime() - $used);
            $pool->close();
        });
    }

    /** @return array<string, array{bool, bool}> */
    public static function addresses(): array
    {
        return [
            'on an event loop, their own addresses answer' => [true, true],
            'on an event loop, only the balancer answers' => [true, false],
            'blocking, their own addresses answer' => [false, true],
            'blocking, only the balancer answers' => [false, false],
        ];
    }

    /** A Ping waits behind the bytes before it, so a statement that takes long to send is no silence of the server. */
    #[DataProvider('waiters')]
    public function testAStatementThatTakesLongToSendCutsNoConnection(bool $loop): void
    {
        self::play(['a' => ['tells' => self::WRITES]], $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter));
            $pool->execute('WORK');
            $connects = $group->servers['a']->connects;
            $began = $waiter->now();
            // More than the sockets hold is left when it reads the rest at once.
            $group->servers['a']->slowly = 8_000_000;
            $pool->execute('WORK @p', ['p' => str_repeat('x', 15_000_000)]);
            self::assertGreaterThan(1.0, $waiter->now() - $began, 'longer than the wait for a Pong');
            self::assertSame($connects, $group->servers['a']->connects);
            $pool->close();
        });
    }

    /** Two calls wait for connections a server signs nobody in to; the third takes the one that comes back. */
    public function testAConnectionGivenBackEndsTheWaitForATurnToOpenOne(): void
    {
        self::play(['a' => ['tells' => self::WRITES]], true, static function (ScriptedGroup $group, Waiter $waiter): void {
            $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter));
            $lease = $pool->acquire();
            $group->servers['a']->refuses = ['session' => '(deaf)'];
            $done = 0;
            for ($call = 0; $call < 3; $call++) {
                EventLoop::queue(static function () use ($pool, &$done): void {
                    if (self::failureOrNull(static fn() => $pool->execute('WORK')) === null) {
                        $done++;
                    }
                });
            }
            $waiter->wait(null, 0, $waiter->now() + 0.05);
            $lease->release();
            $waiter->wait(null, 0, $waiter->now() + 0.2);
            self::assertGreaterThan(0, $done);
            $pool->close();
        });
    }

    /** A call that pauses before it tries again ends with the pool, and says so rather than what it met before. */
    public function testACallThatPausesEndsWhenThePoolCloses(): void
    {
        $long = ScriptedGroup::timers(pauseFirstMs: 20_000, pauseMostMs: 20_000);
        $retry = new TransactionOptions(retry: new RetryPolicy(initialDelay: 20.0, maxDelay: 20.0));
        $busy = ['Transient/BUSY, nothing in doubt'];
        foreach ([
            'a statement' => [['WORK' => $busy], static fn(Pool $pool) => $pool->execute('WORK')],
            'a read' => [['ROWS' => $busy], static fn(Pool $pool) => $pool->query('ROWS', options: new RequestOptions(reads: 'nearest'))->toList()],
            'a function' => [['WORK' => $busy], static fn(Pool $pool) => $pool->runTransaction(static fn(Transaction $transaction) => $transaction->execute('WORK'), $retry)],
            'a COMMIT that is asked after' => [['COMMIT' => ['(close)']], static fn(Pool $pool) => $pool->runTransaction(static fn(Transaction $transaction) => $transaction->execute('WORK'), $retry)],
            'a question of the application' => [['SHOW' => ['(close)']], static fn(Pool $pool) => $pool->transactionOutcome(self::ID, 1.0, 1.0)],
            'a function on a server alone' => [['WORK' => ['Transient/BUSY']], static fn(Pool $pool) => $pool->runTransaction(static fn(Transaction $transaction) => $transaction->execute('WORK'), $retry)],
        ] as $what => [$answers, $call]) {
            self::play(['a' => ($what === 'a function on a server alone' ? [] : ['tells' => self::WRITES]) + ['answers' => $answers]], true, static function (ScriptedGroup $group, Waiter $waiter) use ($what, $call, $long): void {
                $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter, settleTimeout: 60.0, timers: $long));
                [$ended, $error] = [false, null];
                EventLoop::queue(static function () use ($pool, $call, &$ended, &$error): void {
                    $error = self::failureOrNull(static fn() => $call($pool));
                    $ended = true;
                });
                self::until($waiter, static fn(): bool => $group->servers['a']->received !== [], $what . ': it pauses');
                self::settle($waiter);
                $pool->close();
                self::until($waiter, static function () use (&$ended): bool {
                    return $ended;
                }, $what . ': it ends');
                // Of a transaction that may have committed it never says only that the pool is closed.
                $isInDoubt = \in_array($what, ['a COMMIT that is asked after', 'a question of the application'], true);
                self::assertInstanceOf($isInDoubt ? TransactionOutcomeUnknownException::class : InvalidOperationException::class, $error, $what);
                self::assertStringContainsString('pool', $error->getMessage(), $what);
                if ($error instanceof TransactionOutcomeUnknownException) {
                    self::assertSame(self::ID, $error->transactionId->toString());
                }
            });
        }
    }

    /** It takes each session and ends it at once: the calls that wait for one that lives do not storm it. */
    #[DataProvider('waiters')]
    public function testAServerThatEndsEachSessionIsNotStormed(bool $loop): void
    {
        self::play(['a' => ['tells' => self::WRITES]], $loop, static function (ScriptedGroup $group, Waiter $waiter) use ($loop): void {
            $group->servers['a']->hangsUp = true;
            $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter, selectTimeout: 1.0));
            [$began, $ended, $succeeded] = [$waiter->now(), 0, 0];
            $call = static function () use ($pool, &$ended, &$succeeded): void {
                $succeeded += self::failureOrNull(static fn() => $pool->execute('WORK')) === null ? 1 : 0;
                $ended++;
            };
            if ($loop) {
                for ($number = 0; $number < 4; $number++) {
                    EventLoop::queue($call);
                }
                self::until($waiter, static function () use (&$ended): bool {
                    return $ended === 4;
                }, 'every call ends');
            } else {
                $call();
            }
            self::assertSame(0, $succeeded);
            self::assertLessThan(1.5, $waiter->now() - $began);
            self::assertLessThan(100, $group->servers['a']->connects);
            $pool->close();
        });
    }

    /** The end of a watch may arrive with the answer to its Connect, before anything listens for it. */
    public function testAWatchThatEndsAsItBeginsFailsNoCall(): void
    {
        self::play(['a' => ['tells' => self::WRITES], 'b' => ['tells' => self::READS]], true, static function (ScriptedGroup $group, Waiter $waiter): void {
            $group->servers['a']->endsWatches = $group->servers['b']->endsWatches = true;
            $pool = new Pool(self::url($group, 'a', 'b'), self::poolOptions($waiter));
            $began = $waiter->now();
            while ($waiter->now() < $began + 1.0) {
                $pool->execute('WORK');
                $waiter->wait(null, 0, $waiter->now() + 0.01);
            }
            // At most one for each check, which begin 20 ms apart here.
            self::assertLessThan(120, $group->servers['a']->connects + $group->servers['b']->connects);
            $group->servers['a']->endsWatches = $group->servers['b']->endsWatches = false;
            self::until($waiter, static fn(): bool => $pool->servers()[0]->state === ServerState::Up && $pool->servers()[1]->state === ServerState::Up, 'both are up');
            $pool->close();
        });
    }

    /** Only what waits in front of the Ping shows that the connection lives, not what the application goes on sending. */
    public function testStatementsSentToASilentServerDoNotKeepItAlive(): void
    {
        self::play(['a' => ['tells' => self::WRITES, 'answers' => ['WORK' => ['(deaf)', ['waitMs' => 60_000]]]]], true, static function (ScriptedGroup $group, Waiter $waiter): void {
            $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter));
            $lease = $pool->acquire();
            [$error, $began] = [null, $waiter->now()];
            EventLoop::queue(static function () use ($lease, &$error): void {
                $error = self::failure(static fn() => $lease->execute('WORK'));
            });
            while ($error === null && $waiter->now() < $began + 3.0) {
                $waiter->wait(null, 0, $waiter->now() + 0.04);
                EventLoop::queue(static fn() => self::failureOrNull(static fn() => $lease->execute('MORE')));
            }
            self::assertInstanceOf(TransactionOutcomeUnknownException::class, $error);
            self::assertLessThan(2.0, $waiter->now() - $began);
            $lease->release();
            $pool->close();
        });
    }

    /** A server that takes no byte any more is found out while a statement is being sent. */
    #[DataProvider('waiters')]
    public function testAServerThatTakesNoByteIsFoundOut(bool $loop): void
    {
        self::play(['a' => ['tells' => self::WRITES]], $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter));
            $pool->execute('WORK');
            $group->servers['a']->stands = true;
            $began = $waiter->now();
            $error = self::failure(static fn() => $pool->execute('WORK @p', ['p' => str_repeat('x', 15_000_000)]));
            self::assertInstanceOf(TransactionOutcomeUnknownException::class, $error);
            self::assertLessThan(2.5, $waiter->now() - $began);
            $group->servers['a']->stands = false;
            $pool->close();
        });
    }

    /** A server that takes a long statement and then says nothing is given up within a bound, however slowly it took it. */
    #[DataProvider('waiters')]
    public function testAServerThatFallsSilentAfterALongStatementIsFoundOut(bool $loop): void
    {
        self::play(['a' => ['tells' => self::WRITES, 'answers' => ['WORK' => [['done'], ['(deaf)', ['waitMs' => 60_000]]]]]], $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter));
            $pool->execute('WORK');
            $group->servers['a']->slowly = 4_000_000;
            $began = $waiter->now();
            $error = self::failure(static fn() => $pool->execute('WORK @p', ['p' => str_repeat('x', 6_000_000)]));
            self::assertInstanceOf(TransactionOutcomeUnknownException::class, $error);
            self::assertLessThan(6.0, $waiter->now() - $began);
            $pool->close();
        });
    }

    private static function leave(Rows $rows): void
    {
        unset($rows);
        gc_collect_cycles();
    }

    private static function cancelAfterOne(Rows $rows, CancelHandle $cancel, Waiter $waiter): void
    {
        self::assertTrue($rows->getIterator()->valid());
        $cancel->cancel();
        self::settle($waiter);
    }

    /** @return array{string, string, array{maxStalenessMs: int, minPosition: ?int}|null} what reached a server last */
    private static function lastOrder(ScriptedGroup $group): array
    {
        return $group->order[\count($group->order) - 1] ?? self::fail('No statement reached a server.');
    }

    /** The processor time the process used, in seconds. */
    private static function processorTime(): float
    {
        $used = Kit::object(getrusage());
        return Kit::int($used['ru_utime.tv_sec']) + Kit::int($used['ru_utime.tv_usec']) / 1e6;
    }
}
