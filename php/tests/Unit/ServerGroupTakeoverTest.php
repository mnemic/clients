<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\ConnectionOptions;
use Mnemic\Exception\NoServerException;
use Mnemic\Exception\TransactionOutcomeUnknownException;
use Mnemic\Pool;
use Mnemic\PoolOptions;
use Mnemic\Protocol\RequestOptions;
use Mnemic\Telemetry\OpenTelemetry;
use Mnemic\Tests\Support\Otel\RecordingMeter;
use Mnemic\Tests\Support\Otel\RecordingTracerProvider;
use Mnemic\Tests\Support\PlaysServers;
use Mnemic\Tests\Support\RecordingTelemetry;
use Mnemic\Tests\Support\ScriptedGroup;
use Mnemic\Transport\Waiter;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;
use Revolt\EventLoop;

/** What a pool does, asks and measures around the moment another server takes over. */
final class ServerGroupTakeoverTest extends TestCase
{
    use PlaysServers;

    private const string ID = '0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13';

    /**
     * The pool ends the opening of a call since its server became suspect, and the server is well again before the call goes
     * on. No server can order these steps, so the kit has no scenario of it.
     */
    public function testACallWhoseOpeningThePoolEndedOpensAnewWhenItsServerIsWellAgain(): void
    {
        self::play(['a' => ['tells' => self::WRITES, 'answers' => ['MORE' => ['(close)']]]], true, static function (ScriptedGroup $group, Waiter $waiter): void {
            $a = $group->servers['a'];
            $telemetry = new RecordingTelemetry();
            $pool = new Pool(self::url($group, 'a'), new PoolOptions(new ConnectionOptions(heartbeatInterval: 0.0, waiter: $waiter, telemetry: $telemetry, selectTimeout: 5.0), timers: ScriptedGroup::timers()));
            $pool->execute('WORK');
            // The one idle connection is taken, so that the next call has to open one, whose sign-in nobody answers.
            $lease = $pool->acquire();
            $a->refuses = ['session' => '(deaf)'];
            [$ended, $error, $connects] = [false, null, $a->connects];
            EventLoop::queue(static function () use ($pool, &$ended, &$error): void {
                try {
                    $pool->execute('WORK');
                } catch (\Throwable $thrown) {
                    $error = $thrown;
                }
                $ended = true;
            });
            self::until($waiter, static fn(): bool => $a->connects > $connects, 'the call opens a connection');
            $a->refuses = [];
            $connects = $a->connects;
            // A connection to it ends, so it is suspect, and the check that follows at once finds it well.
            self::assertInstanceOf(TransactionOutcomeUnknownException::class, self::failure(static fn() => $lease->execute('MORE')));
            self::until($waiter, static function () use (&$ended): bool {
                return $ended;
            }, 'the call ends');
            self::assertNull($error, $error === null ? '' : $error::class . ': ' . $error->getMessage());
            self::assertSame(['WORK', 'MORE', 'WORK'], $a->received);
            // The two calls succeeded, each at its first attempt, and only the lease's statement failed.
            self::assertCount(2, array_filter(array_column($telemetry->ended, 1), static fn(?string $type): bool => $type === null));
            self::assertCount(3, $telemetry->ended);
            self::assertGreaterThan($connects + 1, $a->connects, 'a check, and a new connection for the call');
            $lease->release();
            $pool->close();
        });
    }

    /** What was on its way when the server froze is no answer to the question whether it still answers. */
    public function testAServerThatAnotherTookOverFromIsGivenUpSoonThoughARowOfItStillArrived(): void
    {
        $rows = ['(deaf)', 'schema', ['change' => ['b' => ['epoch' => 8, 'flags' => ['writes']]]], ['waitMs' => 150], 'row', '(silent)'];
        self::play(['a' => ['tells' => self::WRITES, 'answers' => ['ROWS' => $rows]], 'b' => ['tells' => self::READS]], true, static function (ScriptedGroup $group, Waiter $waiter): void {
            $pool = new Pool(self::url($group, 'a', 'b'), self::poolOptions($waiter, timers: ScriptedGroup::timers(others: ['heartbeatMs' => 10_000, 'pongMs' => 5_000])));
            $began = $waiter->now();
            self::assertInstanceOf(TransactionOutcomeUnknownException::class, self::failure(static fn() => iterator_to_array($pool->query('ROWS'))));
            self::assertLessThan(3.0, $waiter->now() - $began);
            foreach ($group->servers as $server) {
                $server->frozen = false;
            }
            $pool->close();
        });
    }

    /** What it says meanwhile does not take from it the time a long statement needs that the system still holds. */
    public function testAServerThatAnotherTookOverFromHasTheTimeItNeedsToReadALongStatement(): void
    {
        self::play(['a' => ['tells' => self::WRITES, 'readsBytesPerSecond' => 2_000_000], 'b' => ['tells' => self::READS]], true, static function (ScriptedGroup $group, Waiter $waiter): void {
            $pool = new Pool(self::url($group, 'a', 'b'), self::poolOptions($waiter, timers: ScriptedGroup::timers(others: ['heartbeatMs' => 10_000, 'pongMs' => 5_000, 'shortPongMs' => 300])));
            $pool->execute('WORK');
            $group->changeAfter(200, ['b' => ['epoch' => 8] + self::WRITES]);
            foreach ([1_000, 1_500, 2_000, 2_500] as $milliseconds) {
                $group->changeAfter($milliseconds, ['a' => ['epoch' => 8, 'writable' => 'b'] + self::READS]);
            }
            $pool->execute('WORK @p', ['p' => str_repeat('x', 7_000_000)]);
            self::assertSame(['WORK', 'WORK'], $group->servers['a']->received);
            $pool->close();
        });
    }

    /** The list that tells who took over may be the first without the server before, whose leased connections still await answers. */
    public function testAServerThatAnotherTookOverFromIsGivenUpSoonThoughTheGroupNamesItNoMore(): void
    {
        $leaves = [['change' => ['b' => ['epoch' => 8, 'flags' => ['writes', 'reads', 'outcomes'], 'servers' => ['b'], 'revision' => 2]]], '(silent)'];
        self::play(['a' => ['tells' => self::WRITES, 'answers' => ['WORK' => $leaves]], 'b' => ['tells' => self::READS]], true, static function (ScriptedGroup $group, Waiter $waiter): void {
            $pool = new Pool(self::url($group, 'a', 'b'), self::poolOptions($waiter, timers: ScriptedGroup::timers(others: ['heartbeatMs' => 10_000, 'pongMs' => 5_000])));
            $began = $waiter->now();
            self::assertInstanceOf(TransactionOutcomeUnknownException::class, self::failure(static fn() => $pool->execute('WORK')));
            self::assertLessThan(3.0, $waiter->now() - $began);
            self::assertSame([], $group->servers['b']->received);
            $group->servers['a']->frozen = false;
            $pool->close();
        });
    }

    /** The time to ask ends the question, whatever the last answer was and also while one is on its way. */
    #[DataProvider('waiters')]
    public function testAQuestionWhoseTimeIsOverEndsAsUnknown(bool $loop): void
    {
        foreach ([
            'an error to ask again after' => ['Transient/BUSY, nothing in doubt'],
            'no answer in time' => [['waitMs' => 5_000], 'done'],
            'the end of its connection' => ['(close)'],
        ] as $what => $answer) {
            self::play(['a' => ['tells' => self::WRITES, 'answers' => ['SHOW' => $answer]]], $loop, static function (ScriptedGroup $group, Waiter $waiter) use ($what): void {
                $pool = new Pool(self::url($group, 'a'), self::poolOptions($waiter, settleTimeout: 0.4, cancelGrace: 0.1));
                $began = $waiter->now();
                $error = self::failure(static fn() => $pool->transactionOutcome(self::ID, 1.0, 1.0));
                self::assertInstanceOf(TransactionOutcomeUnknownException::class, $error, $what);
                self::assertSame(self::ID, $error->transactionId->toString(), $what);
                self::assertLessThan(2.0, $waiter->now() - $began, $what);
                $pool->close();
            });
        }
    }

    /** The question waits for a server that takes writes for as long as it has, and not only for as long as a call does. */
    #[DataProvider('waiters')]
    public function testAQuestionWaitsForAServerUntilItsOwnTimeEnds(bool $loop): void
    {
        self::play(['a' => ['tells' => self::NOBODY, 'answers' => ['SHOW' => ['schema of an outcome', 'committed', 'end of rows']]]], $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            $options = static fn(float $settle): PoolOptions => new PoolOptions(new ConnectionOptions(heartbeatInterval: 0.0, waiter: $waiter, selectTimeout: 0.2), settleTimeout: $settle, timers: ScriptedGroup::timers());
            $pool = new Pool(self::url($group, 'a'), $options(0.7));
            $began = $waiter->now();
            $error = self::failure(static fn() => $pool->transactionOutcome(self::ID, 1.0, 1.0));
            self::assertInstanceOf(TransactionOutcomeUnknownException::class, $error);
            self::assertSame(self::ID, $error->transactionId->toString());
            self::assertInstanceOf(NoServerException::class, $error->getPrevious());
            // More than twice the time of a call. No question begins whose pause would outlast the time.
            self::assertGreaterThan(0.45, $waiter->now() - $began);
            self::assertLessThan(3.0, $waiter->now() - $began);
            $pool->close();
            $pool = new Pool(self::url($group, 'a'), $options(20.0));
            $group->changeAfter(600, ['a' => ['epoch' => 8] + self::WRITES]);
            self::assertSame('committed', $pool->transactionOutcome(self::ID, 1.0, 1.0)->state);
            $pool->close();
        });
    }

    #[DataProvider('waiters')]
    public function testThePoolMeasuresItsChoicesItsMovesTheTakeoversAndTheOutcomesNobodyKnows(bool $loop): void
    {
        $takesOver = [['change' => ['b' => ['epoch' => 8, 'flags' => ['writes', 'reads']]]], ['push' => ['epoch' => 8, 'flags' => ['reads'], 'writable' => 'b']], 'Transient/BUSY, nothing in doubt'];
        $servers = [
            'a' => ['tells' => self::WRITES, 'answers' => ['WORK' => $takesOver]],
            'b' => ['tells' => self::READS, 'answers' => ['MORE' => ['(close)']]],
        ];
        self::play($servers, $loop, static function (ScriptedGroup $group, Waiter $waiter): void {
            $telemetry = new RecordingTelemetry();
            $pool = new Pool(self::url($group, 'a', 'b'), new PoolOptions(new ConnectionOptions(heartbeatInterval: 0.0, waiter: $waiter, telemetry: $telemetry, selectTimeout: 0.5), timers: ScriptedGroup::timers()));
            $pool->execute('WORK');
            self::assertSame(['write found', 'write found', 'moved'], array_values(array_filter($telemetry->servers, static fn(string $what): bool => $what !== 'writable changed')));
            self::assertContains('writable changed', $telemetry->servers);
            $telemetry->servers = [];
            self::assertInstanceOf(TransactionOutcomeUnknownException::class, self::failure(static fn() => $pool->execute('MORE')));
            self::assertSame(['write found', 'outcome unknown'], $telemetry->servers);
            $telemetry->servers = [];
            $pool->query('ROWS', options: new RequestOptions(reads: 'nearest'))->close();
            self::assertSame(['read found'], $telemetry->servers);
            $telemetry->servers = [];
            $group->change(['a' => ['epoch' => 9] + self::NOBODY, 'b' => ['epoch' => 9] + self::NOBODY]);
            self::failure(static fn() => $pool->execute('WORK'));
            self::assertSame(['write found none'], $telemetry->servers);
            $pool->close();
        });
    }

    public function testOpenTelemetryReportsTheMeasuresOfAPoolsServersWithoutAServerOrADatabase(): void
    {
        self::play(['a' => ['tells' => self::WRITES, 'answers' => ['MORE' => ['(close)']]]], true, static function (ScriptedGroup $group, Waiter $waiter): void {
            $meter = new RecordingMeter();
            $pool = new Pool(self::url($group, 'a'), new PoolOptions(new ConnectionOptions(heartbeatInterval: 0.0, waiter: $waiter, telemetry: new OpenTelemetry(new RecordingTracerProvider(), $meter), selectTimeout: 0.3), timers: ScriptedGroup::timers()));
            self::failure(static fn() => $pool->execute('MORE'));
            $group->change(['a' => ['epoch' => 8] + self::NOBODY]);
            self::failure(static fn() => $pool->execute('WORK'));
            $pool->close();
            $system = ['db.system.name' => 'mnemic'];
            self::assertSame(
                [$system + ['mnemic.client.access' => 'write'], $system + ['mnemic.client.access' => 'write', 'error.type' => 'NoServer']],
                array_column($meter->measurements['mnemic.client.server.wait_time'], 1),
            );
            self::assertSame([[1, $system]], $meter->measurements['mnemic.client.unknown_outcomes']);
        });
    }
}
