<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\Internal\Group\Action;
use Mnemic\Internal\Group\GroupCall;
use Mnemic\Internal\Group\GroupRules;
use Mnemic\Internal\Group\GroupSettings;
use Mnemic\Internal\Group\Opened;
use Mnemic\ServerAddress;
use Mnemic\ServerState;
use Mnemic\Tests\Support\GroupMachine;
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
