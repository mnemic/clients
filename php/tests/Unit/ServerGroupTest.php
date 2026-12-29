<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\CancelHandle;
use Mnemic\Codegen\CodegenException;
use Mnemic\Codegen\Command;
use Mnemic\Connection;
use Mnemic\ConnectionOptions;
use Mnemic\ConnectionUrl;
use Mnemic\Exception\CancelledException;
use Mnemic\Exception\ConnectionException;
use Mnemic\Exception\InvalidOperationException;
use Mnemic\Exception\NoServerException;
use Mnemic\Exception\PoolExhaustedException;
use Mnemic\Exception\RequestTimeoutException;
use Mnemic\Exception\TransactionOutcomeUnknownException;
use Mnemic\Exception\UrlException;
use Mnemic\Exception\UserException;
use Mnemic\Exception\ValueException;
use Mnemic\Pool;
use Mnemic\PoolOptions;
use Mnemic\Protocol\RequestOptions;
use Mnemic\ServerInfo;
use Mnemic\ServerState;
use Mnemic\StatementAnswer;
use Mnemic\Tests\Support\Certificates;
use Mnemic\Tests\Support\GroupTrace;
use Mnemic\Tests\Support\GroupWaiter;
use Mnemic\Tests\Support\Harness;
use Mnemic\Tests\Support\Kit;
use Mnemic\Tests\Support\LateLoop;
use Mnemic\Tests\Support\PlaysServers;
use Mnemic\Tests\Support\RecordingTelemetry;
use Mnemic\Tests\Support\ScriptedConnection;
use Mnemic\Tests\Support\ScriptedGroup;
use Mnemic\Tests\Support\ScriptedServer;
use Mnemic\TlsOptions;
use Mnemic\Transaction;
use Mnemic\Transport\Waiter;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\Attributes\TestWith;
use PHPUnit\Framework\TestCase;
use Revolt\EventLoop;

/**
 * What a pool and a single connection do with several servers beside what the scenarios of the kit show: what they keep
 * open and leave behind, how a caller gives up, what they tell of the servers, and whom they trust.
 */
final class ServerGroupTest extends TestCase
{
    use PlaysServers;

    public static function tearDownAfterClass(): void
    {
        Certificates::remove();
    }

    #[DataProvider('waiters')]
    public function testAConnectionToSeveralServersIsOneToTheServerThatTakesWritesAndNothingElseStaysOpen(bool $loop): void
    {
        self::play(['b' => ['tells' => self::READS], 'a' => ['tells' => self::WRITES]], $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            $before = $group->others();
            $connection = Connection::connect(self::url($group, 'b'), self::options($waiter));
            $connection->execute('WORK');
            self::assertSame(['WORK'], $group->servers['a']->received);
            self::settle($waiter);
            self::assertSame([1, 0], [\count($group->servers['a']->connections), \count($group->servers['b']->connections)]);
            self::assertSame([], array_diff($group->others(), $before), 'a connection watches nothing');
            $connection->close();
        });
    }

    #[DataProvider('waiters')]
    public function testAConnectionThatReadsElsewhereDeclaresItsQueriesAndSendsAnExecuteAsItIs(bool $loop): void
    {
        self::play(['a' => ['tells' => self::WRITES], 'b' => ['tells' => self::READS]], $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            $connection = Connection::connect(self::url($group, 'a') . '?reads=read-only&staleness=5s', self::options($waiter));
            self::assertCount(1, $connection->query('ROWS')->toList());
            $connection->execute('WORK');
            $connection->execute('WORK', options: new RequestOptions(reads: 'nearest'));
            $connection->close();
            self::assertSame([], $group->servers['a']->received);
            self::assertSame([['maxStalenessMs' => 5_000, 'minPosition' => null], null, ['maxStalenessMs' => 5_000, 'minPosition' => null]], $group->servers['b']->declared);
        });
    }

    #[DataProvider('waiters')]
    public function testOneServerOfNoGroupIsSignedInToOnceAndNothingWatchesIt(bool $loop): void
    {
        self::play(['a' => []], $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            $connection = Connection::connect(self::url($group, 'a'), self::options($waiter));
            self::assertSame(1, $group->servers['a']->connects);
            $connection->close();
            $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter));
            $before = $group->others();
            $pool->execute('WORK');
            $pool->execute('WORK');
            self::assertSame(2, $group->servers['a']->connects);
            self::assertSame([], array_diff($group->others(), $before));
            [$server] = $pool->servers();
            self::assertSame([null, ServerState::Up, null], [$server->id, $server->state, $server->epoch]);
            self::assertNull($pool->position());
            $pool->close();
        });
    }

    #[DataProvider('waiters')]
    public function testNothingOfAPoolIsLeftOnceItClosedOrNobodyHoldsIt(bool $loop): void
    {
        self::play(['a' => ['tells' => self::WRITES], 'b' => ['tells' => self::READS], 'c' => ['silent' => true]], $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            foreach ([true, false] as $closes) {
                $before = $group->others();
                $pool = new Pool(self::url($group, 'a', 'b', 'c'), self::poolOptions($waiter));
                $pool->execute('WORK');
                self::assertGreaterThan(0, $group->open());
                if ($closes) {
                    $pool->close();
                }
                unset($pool);
                gc_collect_cycles();
                self::until($waiter, static fn(): bool => $group->open() === 0, 'a connection is left');
                self::settle($waiter);
                self::assertSame([], array_diff($group->others(), $before), $closes ? 'closed' : 'dropped');
            }
        });
    }

    #[DataProvider('waiters')]
    public function testACallThatWaitsForAServerFailsWhenThePoolCloses(bool $loop): void
    {
        if (!$loop) {
            // Nothing else runs while a call waits.
            $this->expectNotToPerformAssertions();
            return;
        }
        self::play(['a' => ['tells' => self::NOBODY]], $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter));
            EventLoop::delay(0.1, $pool->close(...));
            $began = $waiter->now();
            self::assertInstanceOf(InvalidOperationException::class, self::failure(static fn() => $pool->execute('WORK')));
            self::assertLessThan(1.0, $waiter->now() - $began);
        });
    }

    #[DataProvider('waiters')]
    public function testTheCallersTimeCoversTheChoiceOfAServer(bool $loop): void
    {
        self::play(['a' => ['tells' => self::NOBODY]], $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter));
            foreach ([static fn() => $pool->execute('WORK', timeout: 0.2), static fn() => $pool->query('ROWS', timeout: 0.2), static fn() => $pool->batch(['WORK'], timeout: 0.2)] as $call) {
                $began = $waiter->now();
                self::assertInstanceOf(RequestTimeoutException::class, self::failure($call));
                self::assertLessThan(1.0, $waiter->now() - $began);
            }
            self::assertSame([], $group->servers['a']->received);
            $pool->close();
        });
    }

    #[DataProvider('waiters')]
    public function testACallIsGivenUpWhileAServerThatNeverAnswersIsOpened(bool $loop): void
    {
        self::play(['a' => ['silent' => true], 'b' => ['silent' => true]], $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            $pool = new Pool(self::url($group, 'a', 'b'), self::poolOptions($waiter));
            $cancel = new CancelHandle();
            self::later($waiter, 0.1, $cancel->cancel(...));
            $began = $waiter->now();
            self::assertInstanceOf(CancelledException::class, self::failure(static fn() => $pool->execute('WORK', cancel: $cancel)));
            self::assertLessThan(1.0, $waiter->now() - $began);
            $pool->close();
        });
    }

    #[DataProvider('waiters')]
    public function testACallerThatCancelsBetweenTwoAttemptsIsToldSoAndNotOfTheFailureBefore(bool $loop): void
    {
        foreach (['Transient/BUSY, nothing in doubt', 'Conflict/WRITE_CONFLICT, in the transaction'] as $answer) {
            self::play(['a' => ['tells' => self::WRITES, 'answers' => ['WORK' => [$answer], 'INSERT' => [$answer]]]], $loop, static function (ScriptedGroup $group, Waiter $waiter) use ($answer): void {
                /** @var ?CancelHandle $cancel */
                $cancel = null;
                $options = new ConnectionOptions(heartbeatInterval: 0.0, waiter: $waiter, onStatementAnswered: static function (StatementAnswer $answered) use (&$cancel): void {
                    if ($answered->mql === 'WORK' || $answered->mql === 'INSERT') {
                        $cancel?->cancel();
                    }
                });
                $pool = new Pool(self::url($group, 'a'), new PoolOptions($options, timers: ScriptedGroup::timers()));
                $ways = [
                    'a transaction' => static fn(CancelHandle $cancel) => $pool->runTransaction(static fn(Transaction $transaction) => $transaction->execute('WORK'), cancel: $cancel),
                ];
                if (\str_starts_with($answer, 'Transient')) {
                    $ways += [
                        'a statement' => static fn(CancelHandle $cancel) => $pool->execute('WORK', cancel: $cancel),
                        'a query' => static fn(CancelHandle $cancel) => $pool->query('WORK', cancel: $cancel)->toList(),
                        'a batch' => static fn(CancelHandle $cancel) => $pool->batch(['INSERT'], cancel: $cancel),
                    ];
                }
                foreach ($ways as $way => $call) {
                    $cancel = new CancelHandle();
                    $sent = static fn(): int => \count(\array_intersect($group->servers['a']->received, ['WORK', 'INSERT']));
                    $before = $sent();
                    self::assertInstanceOf(CancelledException::class, self::failure(static fn() => $call($cancel)), $way);
                    self::assertSame($before + 1, $sent(), $way);
                }
                $pool->close();
            });
        }
    }

    #[DataProvider('waiters')]
    public function testACommitInDoubtStaysInDoubtWhenTheCallerCancelsAsItsAnswerComes(bool $loop): void
    {
        self::play(['a' => ['tells' => self::WRITES, 'answers' => ['COMMIT' => ['Transient/BUSY, in doubt']]]], $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            $cancel = new CancelHandle();
            $options = new ConnectionOptions(heartbeatInterval: 0.0, waiter: $waiter, onStatementAnswered: static function (StatementAnswer $answered) use ($cancel): void {
                if ($answered->mql === 'COMMIT') {
                    $cancel->cancel();
                }
            });
            $pool = new Pool(self::url($group, 'a'), new PoolOptions($options, timers: ScriptedGroup::timers()));
            $work = static fn(Transaction $transaction) => $transaction->execute('WORK');
            self::assertInstanceOf(TransactionOutcomeUnknownException::class, self::failure(static fn() => $pool->runTransaction($work, cancel: $cancel)));
            self::assertTrue($cancel->isCancelled());
            $pool->close();
        });
    }

    #[DataProvider('waiters')]
    public function testALeaseStaysOnTheServerItsReadsChose(bool $loop): void
    {
        self::play(['a' => ['tells' => self::WRITES], 'b' => ['tells' => self::READS]], $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter));
            $lease = $pool->acquire(options: new RequestOptions(reads: 'read-only'));
            self::assertCount(1, $lease->query('ROWS')->toList());
            $lease->execute('WORK');
            $lease->release();
            $lease = $pool->acquire();
            self::assertCount(1, $lease->query('ROWS')->toList());
            $lease->release();
            self::assertSame([['b', 'ROWS', ['maxStalenessMs' => 0, 'minPosition' => null]], ['b', 'WORK', null], ['a', 'ROWS', null]], $group->order);
            $pool->close();
        });
    }

    /** What changed while no server delivered it would be lost without a word, so nobody subscribes again but the application. */
    #[DataProvider('waiters')]
    public function testASubscriptionStaysOnItsServerAndEndsWithIt(bool $loop): void
    {
        $subscribed = [Harness::mqlOk(0, 0x04, subscriptionId: 'sub_1', subscriptionKind: 1)];
        self::play(['b' => ['tells' => self::READS], 'a' => ['tells' => self::WRITES, 'answers' => ['SUBSCRIBE' => [...$subscribed, Harness::changeNotification('sub_1', 1)]]]], $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            $pool = new Pool(self::url($group, 'b'), self::poolOptions($waiter));
            $subscription = $pool->subscribe('SUBSCRIBE TO [Shop].[Orders]');
            $heard = 0;
            $error = self::failure(static function () use ($subscription, $group, &$heard): void {
                foreach ($subscription as $_) {
                    $heard++;
                    $group->servers['a']->stop();
                    $group->change(['b' => ['epoch' => 8, 'flags' => ['writes', 'reads']]]);
                }
            });
            self::assertInstanceOf(ConnectionException::class, $error);
            self::assertSame(1, $heard);
            $pool->execute('WORK');
            self::assertSame([['SUBSCRIBE'], ['WORK']], [$group->servers['a']->received, $group->servers['b']->received]);
            $pool->close();
        });
    }

    /**
     * A busy computer, a debugger or a laptop that slept: the time of a Pong is over before the client read anything. The
     * Pong waits in the socket then, or comes a moment after, when the server's side stood still as well.
     */
    #[DataProvider('pauses')]
    public function testAProcessThatStoodStillTakesThatForNoSilenceOfTheServer(bool $loop, bool $answersAfter): void
    {
        $rows = [['waitMs' => 3500], 'schema', 'row', 'end of rows'];
        self::play(['a' => ['tells' => self::WRITES, 'answers' => ['ROWS' => $rows]]], $loop, static function (ScriptedGroup $group, Waiter $waiter) use ($answersAfter): void {
            $server = $group->servers['a'];
            $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter));
            $pool->execute('WORK');
            $connects = $server->connects;
            [$stalls, $late] = [0, []];
            $server->onPing = static function (\Closure $pong) use ($answersAfter, &$stalls, &$late): void {
                if (++$stalls > 2) {
                    $pong();
                    return;
                }
                $answersAfter ? $late[] = [hrtime(true) / 1e9 + 1.25, $pong] : $pong();
                usleep(1_200_000);
            };
            $group->onTick = static function () use (&$late): void {
                foreach ($late as $at => [$due, $pong]) {
                    if (hrtime(true) / 1e9 >= $due) {
                        unset($late[$at]);
                        $pong();
                    }
                }
            };
            self::assertCount(1, $pool->query('ROWS')->toList());
            self::assertGreaterThan(0, $stalls);
            self::assertSame([$connects, ServerState::Up, null], [$server->connects, $pool->servers()[0]->state, $pool->servers()[0]->lastFailure]);
            $pool->close();
        });
    }

    /**
     * The time for a Pong is counted in steps. What arrives in the moment one ends belongs to the next, also when that ends a
     * little late: a loop that goes on after it stood still reads everything in just that moment.
     */
    public function testWhatArrivesAsAStepOfTheTimeForAPongEndsIsASignOfLifeToo(): void
    {
        self::play(['a' => ['tells' => self::WRITES]], true, static function (ScriptedGroup $group): void {
            $server = $group->servers['a'];
            $loop = new LateLoop();
            $pool = new Pool(self::url($group, 'a'), self::poolOptions($loop));
            $pool->execute('WORK');
            $connects = $server->connects;
            $held = null;
            $server->onPing = static function (\Closure $pong) use (&$held): void {
                $held === null ? $held = $pong : $pong();
            };
            // The kit's Pong may take 500 ms, counted in ten steps.
            $loop->after = static function (float $seconds) use ($server): void {
                if ($seconds === 0.05) {
                    $server->change(self::WRITES);
                }
            };
            $loop->wait(null, 0, $loop->now() + 1.5);
            self::assertInstanceOf(\Closure::class, $held);
            self::assertSame([$connects, ServerState::Up, null], [$server->connects, $pool->servers()[0]->state, $pool->servers()[0]->lastFailure]);
            // Once it says nothing more, it is given up as before.
            $loop->after = null;
            $loop->wait(null, 0, $loop->now() + 0.9);
            self::assertStringContainsString('no Pong within', (string) $pool->servers()[0]->lastFailure);
            $pool->close();
        });
    }

    /** @return array<string, array{bool, bool}> */
    public static function pauses(): array
    {
        return [
            'on an event loop, the Pong is there' => [true, false],
            'on an event loop, the Pong comes after' => [true, true],
            'blocking, the Pong is there' => [false, false],
            'blocking, the Pong comes after' => [false, true],
        ];
    }

    #[DataProvider('waiters')]
    public function testTelemetryNamesTheServerThatWasUsedAndNoneWhenThereWasNone(bool $loop): void
    {
        self::play(['b' => ['tells' => self::READS], 'a' => ['tells' => self::WRITES, 'answers' => ['WORK' => [['Transient/BUSY, nothing in doubt'], ['done']]]]], $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            $telemetry = new RecordingTelemetry();
            $pool = new Pool(self::url($group, 'b'), new PoolOptions(new ConnectionOptions(heartbeatInterval: 0.0, waiter: $waiter, telemetry: $telemetry, selectTimeout: 0.3), timers: ScriptedGroup::timers()));
            $pool->execute('WORK');
            self::assertCount(1, $pool->query('ROWS', options: new RequestOptions(reads: 'read-only'))->toList());
            $group->change(['a' => self::NOBODY, 'b' => self::NOBODY]);
            self::failure(static fn() => $pool->execute('WORK'));
            $pool->close();
            [$a, $b] = [$group->servers['a']->port, $group->servers['b']->port];
            self::assertSame(
                [[$a, 'Transient/BUSY'], [$a, null], [$b, null], ['NoServer']],
                array_map(static fn(array $ended): array => $ended[1] === 'NoServer' ? [$ended[1]] : [$ended[0]->port, $ended[1]], $telemetry->ended),
            );
        });
    }

    #[DataProvider('waiters')]
    public function testTheServersAreToldWithWhatTheClientKnowsOfThem(bool $loop): void
    {
        self::play(['a' => ['tells' => self::WRITES], 'b' => ['tells' => ['reason' => 'MAINTENANCE'] + self::READS], 'c' => ['dead' => true]], $loop, static function (ScriptedGroup $group, Waiter $waiter) use ($loop): void {
            $views = [];
            $running = 0;
            $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter, onServersChanged: static function (array $servers) use (&$views, &$running): void {
                $running++;
                $views[] = [$running, $servers];
                $running--;
                throw new \LogicException('What an application throws here is its own.');
            }));
            $pool->execute('WORK');
            self::assertCount(1, $pool->query('ROWS', options: new RequestOptions(reads: 'read-only'))->toList());
            if ($loop) {
                self::until($waiter, static fn(): bool => $pool->servers()[2]->state === ServerState::Down, 'c is down');
                self::settle($waiter);
            }
            $servers = $pool->servers();
            self::assertSame(['a', 'b', 'c'], array_map(static fn(ServerInfo $server): ?string => $server->id, $servers));
            self::assertSame([true, false, false], array_map(static fn(ServerInfo $server): bool => $server->takesWrites, $servers));
            self::assertSame([7, 0.0, 'MAINTENANCE'], [$servers[1]->epoch, $servers[1]->staleness, $servers[1]->reason]);
            self::assertSame($group->servers['b']->port, $servers[1]->address->port);
            if ($loop) {
                self::assertNotNull($servers[0]->roundTrip);
                self::assertStringContainsString('refused', (string) $servers[2]->lastFailure);
            }
            $last = end($views);
            self::assertIsArray($last);
            self::assertEquals(array_column($servers, 'state'), array_column($last[1], 'state'));
            self::assertSame([1], array_values(array_unique(array_column($views, 0))), 'one view at a time');
            self::assertCount(\count($views), array_unique(array_map(serialize(...), $views)), 'no view is told twice');
            $pool->close();
        });
    }

    #[DataProvider('waiters')]
    public function testAServerGoneFromTheListIsUsedNoMoreAndALeaseOnItEndsItsWork(bool $loop): void
    {
        self::play(['a' => ['tells' => self::WRITES], 'b' => ['tells' => self::READS]], $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter));
            $read = new RequestOptions(reads: 'prefer-read-only');
            $lease = $pool->acquire(options: new RequestOptions(reads: 'read-only'));
            self::assertCount(1, $pool->query('ROWS', options: $read)->toList());
            $group->servers['a']->change(['servers' => ['a'], 'revision' => 2] + self::WRITES);
            $pool->execute('WORK');
            self::until($waiter, static fn(): bool => \count($group->servers['b']->connections) === 1, 'only the lease is left');
            $lease->execute('WORK');
            $lease->release();
            self::until($waiter, static fn(): bool => $group->servers['b']->connections === [], 'nothing is left');
            self::assertCount(1, $pool->query('ROWS', options: $read)->toList());
            self::assertSame(['WORK', 'ROWS'], $group->servers['a']->received);
            $pool->close();
        });
    }

    #[DataProvider('waiters')]
    public function testWhatBecameOfATransactionIsAskedOfTheServerThatTakesWrites(bool $loop): void
    {
        self::play(['b' => ['tells' => self::READS], 'a' => ['tells' => self::WRITES, 'answers' => ['SHOW' => [['schema of an outcome', 'committed', 'end of rows'], ['schema of an outcome', 'unknown', 'end of rows']]]]], $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            $pool = new Pool(self::url($group, 'b'), self::poolOptions($waiter));
            $id = '0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13';
            $outcome = $pool->transactionOutcome($id, age: 2.0, wait: 1.0);
            self::assertSame(['committed', '00000000-0000-4000-8000-000000000001:42:shop', null], [$outcome->state, $outcome->position, $outcome->reason]);
            self::assertSame('unknown', $pool->transactionOutcome($id, age: 2.0, wait: 1.0)->state);
            self::assertInstanceOf(ValueException::class, self::failure(static fn() => $pool->transactionOutcome($id, age: -1.0)));
            $pool->close();
        });
    }

    /** The age is the one at the call, and an age a server does not take is worse than none. */
    #[DataProvider('waiters')]
    public function testATransactionGrowsOlderWhileTheQuestionWaitsForAServer(bool $loop): void
    {
        self::play(['b' => ['tells' => ['writable' => null] + self::READS], 'a' => ['tells' => self::READS]], $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            $asked = [];
            $group->decides = static function (ScriptedServer $server, ScriptedConnection $connection, string $text) use (&$asked): array {
                $asked[] = $text;
                return ['schema of an outcome', 'committed', 'end of rows'];
            };
            // The server is asked to wait no longer than the question has left.
            $pool = new Pool(self::url($group, 'a', 'b'), self::poolOptions($waiter, settleTimeout: 10.0));
            $group->changeAfter(300, ['a' => ['epoch' => 8] + self::WRITES]);
            $id = '0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13';
            $pool->transactionOutcome($id, age: 2.0, wait: 1.0);
            $pool->transactionOutcome($id, age: 86_401.0, wait: 1.0);
            $pool->close();
            self::assertCount(2, $asked);
            self::assertSame(1, preg_match("/ OPTION\\(AGE '([0-9]+)ms', WAIT '1000ms'\\)\\z/", $asked[0], $match));
            self::assertGreaterThanOrEqual(2_250, (int) $match[1]);
            self::assertStringEndsWith(" OPTION(WAIT '1000ms')", $asked[1]);
        });
    }

    /** No server failed a call that waits for a place, so its time to choose a server ends it as a full pool does. */
    public function testACallWhoseTimeEndsInTheQueueOfAFullPoolSaysThatThePoolIsFull(): void
    {
        self::play(['a' => ['tells' => self::WRITES], 'b' => ['tells' => self::READS]], true, static function (ScriptedGroup $group, Waiter $waiter): void {
            $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter, maxConnections: 1, selectTimeout: 0.2));
            $lease = $pool->acquire();
            $error = self::failure(static fn() => $pool->execute('WORK'));
            self::assertInstanceOf(PoolExhaustedException::class, $error);
            self::assertGreaterThan(0.15, $error->waited);
            // A reason of its own stays what it is.
            $group->changeAfter(50, ['a' => self::NOBODY]);
            self::assertInstanceOf(NoServerException::class, self::failure(static fn() => $pool->execute('WORK')));
            $lease->release();
            $pool->close();
        });
    }

    #[DataProvider('waiters')]
    public function testAFullPoolOfOneServerHoldsNoCallOfAnother(bool $loop): void
    {
        self::play(['a' => ['tells' => self::WRITES], 'b' => ['tells' => self::READS]], $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter, maxConnections: 1, acquireTimeout: 0.1));
            $lease = $pool->acquire();
            self::assertCount(1, $pool->query('ROWS', options: new RequestOptions(reads: 'read-only'))->toList());
            $error = self::failure(static fn() => $pool->execute('WORK'));
            self::assertSame('PoolExhaustedException', (new \ReflectionClass($error))->getShortName());
            $lease->release();
            $pool->execute('WORK');
            $pool->close();
        });
    }

    #[DataProvider('waiters')]
    public function testAServerThatRefusesTheDatabaseSaysNothingOfItsHealth(bool $loop): void
    {
        self::play(['a' => ['tells' => self::WRITES, 'refuses' => ['session' => Harness::error(0, 'DATABASE_NOT_FOUND')]], 'b' => ['tells' => self::READS]], $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            $pool = new Pool(self::url($group, 'a', 'b'), self::poolOptions($waiter));
            foreach ([1, 2] as $_) {
                self::assertInstanceOf(UserException::class, self::failure(static fn() => $pool->execute('WORK')));
            }
            self::assertSame(ServerState::Up, $pool->servers()[0]->state);
            $pool->close();
        });
    }

    public function testWhatIsGivenTwiceIsTheSameOrRefused(): void
    {
        $two = 'tcp://app@a.test,b.test/shop?reads=read-only&staleness=5s';
        $same = new ConnectionOptions(addresses: ['b.test', 'a.test:5150'], reads: 'read-only', staleness: 5.0);
        self::assertCount(2, (new Pool($two, new PoolOptions($same)))->servers());
        self::assertCount(2, (new Pool('tcp://app@a.test/shop', new PoolOptions(new ConnectionOptions(addresses: ['a.test', 'b.test']))))->servers());
        foreach ([
            [$two, new ConnectionOptions(reads: 'nearest')],
            [$two, new ConnectionOptions(staleness: 6.0)],
            [$two, new ConnectionOptions(addresses: ['a.test', 'c.test'])],
            [$two, new ConnectionOptions(direct: true)],
            ['tcp://app@a.test/shop', new ConnectionOptions(addresses: ['b.test'])],
            ['tcp://app@a.test/shop?direct=true', new ConnectionOptions(direct: false)],
            ['tcp://app@a.test/shop?group=00000000-0000-4000-8000-000000000001', new ConnectionOptions(group: '00000000-0000-4000-8000-000000000002')],
        ] as [$url, $options]) {
            self::assertInstanceOf(ValueException::class, self::failure(static fn() => new Pool($url, new PoolOptions($options))));
            self::assertInstanceOf(ValueException::class, self::failure(static fn() => Connection::connect($url, $options)));
        }
        foreach ([
            static fn() => new ConnectionOptions(reads: 'sometimes'),
            static fn() => new ConnectionOptions(staleness: 0.0),
            static fn() => new ConnectionOptions(staleness: 3601.0),
            static fn() => new ConnectionOptions(selectTimeout: 0.0),
            static fn() => new ConnectionOptions(group: '00000000-0000-0000-0000-000000000000'),
        ] as $wrong) {
            self::assertInstanceOf(ValueException::class, self::failure($wrong));
        }
        self::assertInstanceOf(UrlException::class, self::failure(static fn() => new ConnectionOptions(addresses: ['a.test/shop'])));
    }

    #[DataProvider('waiters')]
    public function testTheErrorOfACallThatFoundNoServerTellsOfEachAndHoldsNoPassword(bool $loop): void
    {
        self::play(['a' => ['tells' => ['reason' => 'MAINTENANCE'] + self::NOBODY], 'b' => ['dead' => true]], $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter, selectTimeout: 0.3));
            $error = self::failure(static fn() => $pool->execute('WORK'));
            self::assertInstanceOf(NoServerException::class, $error);
            self::assertSame(['NO_WRITABLE_SERVER', true, true], [$error->errorCode, $error->isRetryable(), $error->nothingSent]);
            self::assertEqualsWithDelta(0.3, $error->waited, 0.2);
            self::assertMatchesRegularExpression('/\ANo server takes writes: 127\.0\.0\.1:[0-9]+ reads only \(MAINTENANCE\), 127\.0\.0\.1:[0-9]+ did not answer \(connection refused, 0 s ago\)\. Waited 0\.[0-9] s\. Nothing was sent\.\z/', $error->getMessage());
            ob_start();
            // The blocking waiter holds the scripted servers, which received the password.
            $shown = $waiter instanceof GroupWaiter ? null : $pool;
            var_dump($shown, $error, $pool->servers());
            foreach ([(string) ob_get_clean(), print_r($shown, true), print_r($error, true), (string) $error] as $view) {
                self::assertStringNotContainsString('kit-hush', $view);
            }
            $pool->close();
        });
    }

    #[DataProvider('waiters')]
    public function testOneFingerprintIsEnoughForAGroupWhoseServersTellOfTheOthers(bool $loop): void
    {
        $certificates = Certificates::get();
        $private = openssl_pkey_get_private((string) file_get_contents($certificates->clientKey));
        $key = $private === false ? false : openssl_pkey_get_details($private);
        $pem = \is_array($key) ? Kit::string($key['key']) : self::fail('The key cannot be read.');
        $der = base64_decode((string) preg_replace('/-----[A-Z ]+-----|[\r\n]+/', '', $pem), true);
        $other = hash('sha256', (string) $der, true);
        $servers = [
            'b' => ['tells' => self::READS, 'tls' => ['local_cert' => $certificates->server, 'local_pk' => $certificates->serverKey]],
            'a' => ['tells' => self::WRITES, 'tls' => ['local_cert' => $certificates->client, 'local_pk' => $certificates->clientKey]],
        ];
        $url = static fn(ScriptedGroup $group): string => str_replace('tcp:', 'tcps:', self::url($group, 'b'));
        self::play($servers, $loop, static function (ScriptedGroup $group, Waiter $waiter) use ($certificates, $other, $url): void {
            $group->servers['b']->fingerprints = $group->servers['a']->fingerprints = ['a' => $other];
            $pool = new Pool($url($group) . '?fingerprint=' . $certificates->serverFingerprint, self::poolOptions($waiter));
            $pool->execute('WORK');
            self::assertSame(['WORK'], $group->servers['a']->received);
            $pool->close();
        });
        // The one told for a server is of that server alone, and nothing where an authority vouches for the certificates.
        foreach ([['a' => hash('sha256', 'another key', true)], ['b' => $other], []] as $told) {
            self::play($servers, $loop, static function (ScriptedGroup $group, Waiter $waiter) use ($certificates, $told, $url): void {
                $group->servers['b']->fingerprints = $told;
                $pool = new Pool($url($group) . '?fingerprint=' . $certificates->serverFingerprint, self::poolOptions($waiter, selectTimeout: 0.5));
                // Another server is asked to carry the call on to the one the client does not trust.
                $pool->execute('WORK');
                self::assertSame(['WORK'], $group->servers['b']->received);
                self::assertSame(0, $group->servers['a']->connects, 'the password was sent');
                self::assertSame(ServerState::Refused, $pool->servers()[1]->state);
                $pool->close();
            });
        }
        self::play($servers, $loop, static function (ScriptedGroup $group, Waiter $waiter) use ($certificates, $other, $url): void {
            $group->servers['b']->fingerprints = ['a' => $other];
            $pool = new Pool($url($group), self::poolOptions($waiter, selectTimeout: 0.5, tls: new TlsOptions(caFile: $certificates->authority)));
            $pool->execute('WORK');
            self::assertSame(['WORK'], $group->servers['b']->received);
            self::assertSame(0, $group->servers['a']->connects, 'the password was sent');
            $pool->close();
        });
    }

    /** The platform's authorities are asked first, and refuse every server's certificate. */
    #[TestWith([false])]
    #[TestWith([true])]
    public function testTheCodeGeneratorAsksItsCaFileOfSeveralServers(bool $oneIsDown): void
    {
        $certificates = Certificates::get();
        $tls = ['local_cert' => $certificates->server, 'local_pk' => $certificates->serverKey];
        self::play(['a' => ['tells' => self::WRITES, 'tls' => $tls], 'b' => ['tells' => self::READS, 'tls' => $tls]], false, static function (ScriptedGroup $group, Waiter $waiter) use ($certificates, $oneIsDown): void {
            if ($oneIsDown) {
                $group->servers['b']->stop();
            }
            $asked = [];
            $read = static function (ConnectionUrl $url, string $database, ?TlsOptions $tls) use ($waiter, &$asked): never {
                $asked[] = $tls?->caFile !== null;
                Connection::connect($url, self::options($waiter, 0.5, $tls))->close();
                throw new CodegenException('Connected.');
            };
            [$stdout, $stderr] = [fopen('php://memory', 'w+'), fopen('php://memory', 'w+')];
            self::assertIsResource($stdout);
            self::assertIsResource($stderr);
            $url = str_replace('tcp:', 'tcps:', self::url($group, 'a', 'b'));
            Command::main(['--url', $url, '--out', sys_get_temp_dir() . '/mnemic-none', '--php-namespace', 'App', '--ca-file', $certificates->authority], static fn(): ?string => null, $stdout, $stderr, $read);
            rewind($stderr);
            self::assertSame([[false, true], "mnemic-codegen: Connected.\n"], [$asked, stream_get_contents($stderr)]);
        });
    }

    #[DataProvider('waiters')]
    public function testAPositionToReadAfterIsOfTheGroupAndTheDatabase(bool $loop): void
    {
        self::play(['a' => ['tells' => self::WRITES], 'b' => ['tells' => self::READS]], $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter));
            $read = static fn(string $after) => $pool->query('ROWS', options: new RequestOptions(reads: 'read-only', staleness: 5.0, after: $after))->toList();
            $of = GroupTrace::group(1)->toString();
            self::assertCount(1, $read($of . ':9007199254740993:SHOP'));
            self::assertSame(9_007_199_254_740_993, $group->servers['b']->declared[0]['minPosition'] ?? null);
            foreach ([$of . ':1:other', GroupTrace::group(2)->toString() . ':1:shop', 'somewhere', $of . ':01:shop'] as $wrong) {
                self::assertInstanceOf(ValueException::class, self::failure(static fn() => $read($wrong)), $wrong);
            }
            self::assertCount(1, $group->servers['b']->received);
            $pool->close();
        });
        self::play(['a' => []], $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter));
            self::assertInstanceOf(ValueException::class, self::failure(static fn() => $pool->query('ROWS', options: new RequestOptions(after: GroupTrace::group(1)->toString() . ':1:shop'))));
            self::assertSame([], $group->servers['a']->received);
            $pool->close();
        });
    }
}
