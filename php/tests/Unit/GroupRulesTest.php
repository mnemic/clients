<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\Internal\Group\Action;
use Mnemic\Internal\Group\GroupCall;
use Mnemic\Internal\Group\GroupRules;
use Mnemic\Internal\Group\GroupSettings;
use Mnemic\Internal\Group\Opened;
use Mnemic\Internal\Group\Reads;
use Mnemic\Internal\Group\Timers;
use Mnemic\ServerAddress;
use Mnemic\ServerState;
use Mnemic\Tests\Support\GroupMachine;
use Mnemic\Tests\Support\GroupTrace;
use Mnemic\Tests\Support\GroupWorld;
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

    /**
     * A server that starts names nobody until it has read its own list. What such a start tells later, on a connection
     * nobody read before the next start told, is as old as that of any other start that ended, and the start that runs is
     * still the one that counts.
     */
    public function testAStartThatNamedNobodyAtFirstIsReplacedTooAndDoesNotReplaceTheOneThatRuns(): void
    {
        $told = static fn(int $at, array $report, array $then): array => ['at' => $at, 'report' => ['from' => 'b', 'over' => 'connection', ...$report], 'then' => $then];
        GroupTrace::play([
            'name' => 'a start that named nobody at first',
            'given' => ['a', 'b'],
            'servers' => ['a', 'b'],
            'steps' => [
                ['at' => 0, 'start' => true, 'then' => ['check' => ['a', 'b']]],
                ['at' => 1, 'report' => ['from' => 'b', 'epoch' => 0, 'flags' => [], 'self' => null, 'servers' => [], 'revision' => 0, 'instance' => 8], 'then' => ['writable' => null]],
                $told(2, ['epoch' => 6, 'flags' => ['writes'], 'instance' => 9], ['writable' => 'b']),
                // The start before took writes too, in an epoch that is over, and its last report was never read.
                $told(3, ['epoch' => 5, 'flags' => ['writes'], 'instance' => 8, 'number' => 2], ['writable' => 'b']),
                $told(4, ['epoch' => 6, 'flags' => ['reads'], 'instance' => 9], ['writable' => null]),
                $told(5, ['epoch' => 7, 'flags' => ['writes'], 'instance' => 9], ['writable' => 'b']),
            ],
        ], new Timers());
    }

    /**
     * A database made a moment ago may be missing on a server that only reads. A read goes on to the next, each once, and
     * then to the one that takes writes, whatever its `reads`; only that one's refusal is final, as a write's always is.
     */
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

    public function testAReadThatServersThatOnlyReadWouldNotServeGoesOnToTheOneThatTakesWrites(): void
    {
        $rules = new GroupRules(new GroupSettings([new ServerAddress('a.test'), new ServerAddress('b.test'), new ServerAddress('e.test')]));
        $rules->start(0);
        foreach ($rules->take() as $decision) {
            if ($decision->action === Action::Check && $decision->server !== null && $decision->address !== null) {
                $machine = new GroupMachine($decision->address->host[0], 1);
                [$machine->epoch, $machine->revision, $machine->writable, $machine->members] = [1, str_repeat("\1", 16), 'a', ['a', 'b', 'e']];
                $rules->reported(1, new Opened($decision->server, $decision->address, $decision->check), $machine->tell());
            }
        }
        $read = new GroupCall(Reads::ReadOnly);
        $rules->choose(2, $read);
        $asked = [];
        while ($read->server !== null && \count($asked) < 5) {
            $server = $read->server;
            $asked[] = $server->id;
            if ($rules->refusedConnect(3, $server, $read)) {
                break;
            }
            self::assertSame(ServerState::Up, $server->state());
        }
        self::assertSame(['b', 'e', 'a'], $asked);

        $write = new GroupCall();
        $rules->choose(4, $write);
        self::assertSame('a', $write->server?->id);
        self::assertTrue($rules->refusedConnect(5, $write->server, $write));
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
