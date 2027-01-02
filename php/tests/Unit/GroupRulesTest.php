<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\Internal\Group\Action;
use Mnemic\Internal\Group\Failure;
use Mnemic\Internal\Group\GroupCall;
use Mnemic\Internal\Group\GroupRules;
use Mnemic\Internal\Group\GroupSettings;
use Mnemic\Internal\Group\Opened;
use Mnemic\Internal\Group\Timers;
use Mnemic\ServerAddress;
use Mnemic\ServerState;
use Mnemic\Tests\Support\GroupMachine;
use Mnemic\Tests\Support\GroupTrace;
use Mnemic\Tests\Support\GroupWorld;
use Mnemic\Tests\Support\Kit;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;

/**
 * What must hold for the rules whatever happens to the servers, played to many seeds of `GroupWorld`: a write is only ever
 * given to the server that takes writes in the highest epoch, a read only to one that serves it, no call waits past its
 * time, no server is checked twice in half a second or forgotten, and once the servers behave the client finds them all.
 *
 * `MNEMIC_GROUP_WORLDS` plays that many worlds of each kind instead, `MNEMIC_GROUP_SEED` from that seed on.
 */
final class GroupRulesTest extends TestCase
{
    private const int THINGS = 80;

    /**
     * @return array<string, array{bool, int}>
     */
    public static function worlds(): array
    {
        return ['without watches' => [false, 400], 'with watches' => [true, 200]];
    }

    public function testAServerThatCannotPushWhatChangesIsAskedOnceMoreWhileACallWaits(): void
    {
        $rules = new GroupRules(new GroupSettings([new ServerAddress('a.test')], watches: false));
        $rules->start(0);
        $write = new GroupCall();
        $rules->choose(0, $write);
        $machine = new GroupMachine('a', 1);
        [$machine->epoch, $machine->revision, $machine->writable, $machine->members] = [1, str_repeat("\1", 16), 'nobody', ['a']];
        $a = $rules->known->servers[0];
        $rules->reported(1, new Opened($a, $a->address()), $machine->tell());
        self::assertSame([ServerState::Up, null], [$a->state(), $write->server]);
        $rules->take();
        $rules->unheard(10, $a);
        self::assertSame([Action::Check], array_column($rules->take(), 'action'));
        $machine->writable = 'a';
        $machine->number++;
        $rules->reported(20, new Opened($a, $a->address(), $a->check), $machine->tell());
        self::assertSame($a, $write->server);
        $rules->leave(20, $write);
        $rules->take();
        $rules->unheard(600, $a);
        self::assertSame([], $rules->take(), 'nobody waits');
    }

    /**
     * A server works on whose Connects are refused for now, and its next check waits, longer after each. When a connection
     * to it ends then, it is checked at once and not when that wait is over.
     */
    public function testASuspectServerIsCheckedAtOnce(): void
    {
        GroupTrace::play(Kit::object(json_decode(<<<'JSON'
            {"name": "a suspect server", "given": ["a", "b"], "servers": ["a", "b"], "steps": [
                {"at": 0, "start": true, "then": {"check": ["a", "b"]}},
                {"at": 1, "report": {"from": "a", "epoch": 7, "flags": ["writes", "reads", "staleReads"]}, "then": {"writable": "a"}},
                {"at": 2, "report": {"from": "b", "epoch": 7, "flags": ["reads", "staleReads"], "writable": "a"}, "then": {}},
                {"at": 2000, "failed": {"server": "a", "by": "watchEnded"}, "then": {"check": ["a"]}},
                {"at": 2003, "failed": {"server": "a", "by": "connectBusy"}, "then": {"states": {"a": "Up"}, "check": []}},
                {"at": 2503, "wait": true, "then": {"check": ["a"]}},
                {"at": 2504, "failed": {"server": "a", "by": "connectBusy"}, "then": {"states": {"a": "Up"}, "check": []}},
                {"at": 3100, "failed": {"server": "a", "by": "ended"}, "then": {"states": {"a": "Suspect"}, "check": ["a"], "probe": ["a"]}},
                {"at": 3101, "failed": {"server": "a", "by": "opening"}, "then": {"states": {"a": "Down"}, "check": []}},
                {"at": 3601, "wait": true, "then": {"check": ["a"]}}
            ]}
            JSON, true, 32, \JSON_THROW_ON_ERROR)), new Timers());
    }

    /** Of several servers that could carry a call on, those it failed on go last, also once the pause for them is over. */
    public function testAServerACallFailedOnCarriesItOnOnlyWhenNoOtherCan(): void
    {
        GroupTrace::play(Kit::object(json_decode(<<<'JSON'
            {"name": "carried on by one it did not fail on", "given": ["a", "b", "c"], "servers": ["a", "b", "c"], "steps": [
                {"at": 0, "start": true, "then": {}},
                {"at": 1, "report": {"from": "b", "epoch": 7, "flags": [], "writable": "a"}, "then": {}},
                {"at": 2, "report": {"from": "c", "epoch": 7, "flags": [], "writable": "a"}, "then": {}},
                {"at": 3, "failed": {"server": "a", "by": "opening"}, "then": {"states": {"a": "Down"}}},
                {"at": 10, "choose": {"call": 1}, "then": {"chosen": {"1": {"through": "b"}}}},
                {"at": 11, "left": {"call": 1}, "then": {}},
                {"at": 20, "ended": {"call": 1, "next": "changed", "unit": 0.5}, "then": {"pauseMs": 10}},
                {"at": 40, "choose": {"call": 2, "goesOnFrom": 1}, "then": {"chosen": {"2": {"through": "c"}}}},
                {"at": 41, "choose": {"call": 3, "failedOn": ["b", "c"]}, "then": {"chosen": {"3": {"through": "b"}}}}
            ]}
            JSON, true, 32, \JSON_THROW_ON_ERROR)), new Timers());
    }

    /** The same without watches, where an `Up` server is asked again while a call waits and nobody hears it. */
    public function testASuspectServerIsCheckedAtOnceWithoutWatches(): void
    {
        $rules = new GroupRules(new GroupSettings([new ServerAddress('a.test')], watches: false));
        $rules->start(0);
        $write = new GroupCall();
        $rules->choose(0, $write);
        $machine = new GroupMachine('a', 1);
        [$machine->epoch, $machine->revision, $machine->writable, $machine->members] = [1, str_repeat("\1", 16), 'nobody', ['a']];
        $a = $rules->known->servers[0];
        $rules->reported(1, new Opened($a, $a->address()), $machine->tell());
        $rules->unheard(1000, $a);
        foreach ([1000 => 1500, 1501 => 2501] as $refused => $next) {
            $rules->act($refused);
            self::assertNotSame(0, $a->check);
            $rules->take();
            $rules->failed($refused + 1, new Opened($a, $a->address(), $a->check), Failure::ConnectBusy, 1.0);
            self::assertSame([ServerState::Up, []], [$a->state(), $rules->take()]);
            self::assertGreaterThanOrEqual($next, $rules->due());
        }
        $rules->failed(2100, new Opened($a, $a->address()), Failure::Ended);
        self::assertSame([ServerState::Suspect, [Action::Probe, Action::Check, Action::Changed]], [$a->state(), array_column($rules->take(), 'action')]);
        // Nobody is left to wait for a check that is due: the next call has it at once.
        $rules->failed(2101, new Opened($a, $a->address(), $a->check), Failure::Opening, 1.0);
        $rules->leave(2102, $write);
        $rules->act(9000);
        self::assertNotContains(Action::Check, array_column($rules->take(), 'action'));
        $rules->choose(9000, new GroupCall());
        self::assertContains(Action::Check, array_column($rules->take(), 'action'));
    }

    #[DataProvider('worlds')]
    public function testTheRulesHoldWhateverHappens(bool $watches, int $count): void
    {
        $first = (int) getenv('MNEMIC_GROUP_SEED');
        $asked = (int) getenv('MNEMIC_GROUP_WORLDS');
        $count = $asked > 0 ? $asked : $count;
        $played = 0;
        for ($seed = $first; $seed < $first + $count; $seed++) {
            $world = new GroupWorld($seed, $watches);
            try {
                $world->play(self::THINGS);
                $world->settle();
                $world->end();
                $played++;
            } catch (\RuntimeException $broken) {
                self::fail(\sprintf('Seed %d: %s The world: %s', $seed, $broken->getMessage(), $world->shape()));
            }
        }
        self::assertSame($count, $played);
    }
}
