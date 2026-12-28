<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support;

use Mnemic\Internal\Group\Action;
use Mnemic\Internal\Group\Failure;
use Mnemic\Internal\Group\GroupCall;
use Mnemic\Internal\Group\GroupRules;
use Mnemic\Internal\Group\GroupSettings;
use Mnemic\Internal\Group\GroupState;
use Mnemic\Internal\Group\KnownAddress;
use Mnemic\Internal\Group\KnownServer;
use Mnemic\Internal\Group\Next;
use Mnemic\Internal\Group\Opened;
use Mnemic\Internal\Group\Reads;
use Mnemic\Protocol\ServerGroup;
use Mnemic\ServerAddress;
use Mnemic\ServerState;
use Random\Engine\Mt19937;
use Random\Randomizer;

/**
 * Servers that take over, stop, start, move, forget, lie and refuse, and a pool around `GroupRules` that does what the
 * rules decide, all in made-up time and drawn from one seed. After every event it holds the rules to what must always be
 * true, and `settle` to what must become true once the servers behave.
 *
 * A world without watches is what a request of PHP lives in: nothing happens between its calls, and what it learns comes
 * from its answers and its own checks alone.
 *
 * @phpstan-type Watch object{machine: GroupMachine, address: ServerAddress}
 */
final class GroupWorld
{
    private const int OURS = 1;
    private const int THEIRS = 2;
    private const string DATABASE = 'shop';

    private readonly Randomizer $random;
    private readonly GroupSettings $settings;
    private readonly GroupRules $rules;
    /** @var array<string, GroupMachine> the server behind each address */
    private array $machines = [];
    /** @var \SplPriorityQueue<array{int, int}, \Closure(): void> */
    private readonly \SplPriorityQueue $pending;
    /** @var \SplObjectStorage<KnownServer, Watch> */
    private readonly \SplObjectStorage $watches;
    /** @var list<array{Opened, GroupMachine}> connections of the pool that are still open, whoever is at their address now */
    private array $connections = [];
    /** @var \SplObjectStorage<KnownServer, int> when the last check of each server began */
    private readonly \SplObjectStorage $checkBegan;
    /** @var \SplObjectStorage<GroupCall, int> the calls that have no connection yet, each with when it asked first */
    private readonly \SplObjectStorage $calls;
    /** @var \WeakMap<GroupCall, int> how often each call was answered */
    private readonly \WeakMap $answers;
    /** Whether a call asks that is not among `$calls`. */
    private bool $isAnyCallHidden = false;
    private int $now = 0;
    private int $order = 0;
    private int $starts = 0;
    private int $epoch = 5;
    private int $revision = 1;
    private int $lists = 0;
    private int $written = 0;
    private ?int $known = null;
    private ?int $claimedSince = null;

    public function __construct(int $seed, ?bool $watches = null)
    {
        $this->random = new Randomizer(new Mt19937($seed));
        $this->pending = new \SplPriorityQueue();
        $this->watches = new \SplObjectStorage();
        $this->checkBegan = new \SplObjectStorage();
        $this->calls = new \SplObjectStorage();
        /** @var \WeakMap<GroupCall, int> $answers */
        $answers = new \WeakMap();
        $this->answers = $answers;
        foreach (['a', 'b', 'c', 'd'] as $id) {
            $this->machines[$id] = new GroupMachine($id, ++$this->starts);
        }
        // Any address may lead to any server, as a forwarded port does.
        $this->machines['g'] = $this->machines['a'];
        foreach ($this->members() as $machine) {
            $this->teach($machine, 'a', ['a', 'b', 'c']);
        }
        $letters = \array_slice($this->random->shuffleArray(['a', 'b', 'g']), 0, $this->random->getInt(1, 3));
        $given = array_map(GroupTrace::address(...), $letters);
        \assert($given !== []);
        $this->settings = new GroupSettings(
            $given,
            direct: \count($given) === 1 && $this->chance(6),
            group: $this->chance(3) ? GroupTrace::group(self::OURS) : null,
            watches: $watches ?? !$this->chance(2),
        );
        $this->rules = new GroupRules($this->settings);
        $this->rules->start(0);
        $this->obey();
    }

    /** How the world came to be and what the client holds true of it, for a message. */
    public function shape(): string
    {
        $servers = [];
        foreach ($this->rules->known->servers as $server) {
            $addresses = array_map(static fn(KnownAddress $known): string => $known->address->host[0] . ($known->given ? '!' : '') . ($known->answersForAnother ? 'x' : ''), $server->addresses);
            $servers[] = \sprintf(
                '%s at %s %s epoch %s list %s check %d due %s ping %s',
                $server->id ?? '-',
                implode('/', $addresses),
                $server->state()->value,
                $server->report->epoch ?? '-',
                $server->report === null ? '-' : ltrim(bin2hex($server->report->revision), '0'),
                $server->check,
                $server->checkDue ?? '-',
                $server->pingDue ?? '-',
            );
        }
        return \sprintf(
            'given %s, watches %s, direct %s, group %s; at %d %s, epoch %d, %s',
            implode(', ', $this->settings->given),
            var_export($this->settings->watches, true),
            var_export($this->settings->direct, true),
            $this->settings->group ?? '-',
            $this->now,
            $this->rules->known->state()->value,
            $this->rules->known->epoch,
            implode('; ', $servers),
        );
    }

    /** Lets `$count` random things happen. */
    public function play(int $count): void
    {
        for ($i = 0; $i < $count; $i++) {
            $this->runUntil($this->now + $this->random->getInt(0, match ($this->random->getInt(0, 4)) {
                0 => 8_000,
                1 => 30_000,
                default => 300,
            }));
            if ($this->chance(4)) {
                $this->write();
            }
            $known = $this->rules->known->servers;
            if (!$this->settings->watches && $known !== [] && $this->chance(3)) {
                $this->rules->unheard($this->now, $known[$this->random->getInt(0, \count($known) - 1)]);
                $this->obey();
            }
            if ($this->connections !== [] && $this->chance(6)) {
                $this->read();
                $this->obey();
            }
            if ($this->chance(3)) {
                $this->change();
            } else {
                $this->ask(Reads::cases()[$this->random->getInt(0, 4)], $this->chance(2) ? null : $this->random->getInt(1, 20) * 1_000);
            }
            $this->obey();
        }
    }

    /** Every server behaves from now on. The client then knows them all, and a write goes to the one that takes writes. */
    public function settle(): void
    {
        $this->machines['g'] = $this->machines['a'];
        $this->epoch++;
        $this->revision++;
        $this->lists++;
        foreach ($this->members() as $machine) {
            $machine->alive = true;
            $machine->group = self::OURS;
            $machine->refusal = $machine->declines = null;
            $machine->starting = $machine->silent = false;
            $this->teach($machine, 'b', ['a', 'b', 'c', 'd']);
        }
        if (!$this->settings->watches && !$this->settings->direct) {
            // One that takes no writes may stay silent for ever, unless it is the only one the client was given: it holds a
            // call back for its second and no longer.
            $silent = $this->machines[['a', 'c', 'd'][$this->random->getInt(0, 2)]];
            $others = array_filter($this->settings->given, fn(ServerAddress $address): bool => $this->machineAt($address) !== $silent);
            $silent->silent = $others !== [] && $this->chance(2);
        }
        $this->push();
        $this->runUntil($this->now + 120_000);
        // A client without watches learns only while it works, and so does one of a single address that told of no group yet.
        for ($i = 0; $i < 4 && !$this->settings->direct && (!$this->settings->watches || \in_array($this->rules->known->state(), [GroupState::Finding, GroupState::Single], true)); $i++) {
            $this->ask(Reads::Writable, null);
            $this->runUntil($this->now + 15_000);
        }
        // It keeps the first group it was told of, and a client of the other one has nothing to find here.
        if ($this->rules->known->group?->equals(GroupTrace::group(self::THEIRS)) === true) {
            return;
        }
        $call = $this->ask(Reads::Writable, null, reaches: true);
        $this->runUntil($this->now + ($this->settings->watches ? 14_000 : 3_000));
        self::hold($call->refusal === null && $call->server !== null, \sprintf('A write got %s from servers that all behave.', $call->refusal->value ?? 'nothing'));
        if ($this->settings->direct) {
            return;
        }
        self::hold($call->server?->id === 'b' && !$call->through, \sprintf('A write went to %s.', $call->server->id ?? '-'));
        self::hold($this->rules->known->state() === GroupState::Following, 'The client follows no group.');
        foreach ($this->settings->watches ? ['a', 'b', 'c', 'd'] : [] as $id) {
            $server = $this->rules->known->withId($id);
            self::hold($server !== null && $server->isUp() && $this->rules->known->listed($server) !== null, \sprintf('The client does not have %s up and in its list.', $id));
        }
        $this->rules->leave($this->now, $call);
    }

    /** The pool closes, and nothing that was under way changes anything any more. */
    public function end(): void
    {
        $waiting = iterator_to_array($this->calls, false);
        $this->rules->close($this->now);
        $this->obey();
        foreach ($waiting as $call) {
            self::hold($call->refusal !== null, 'A call still waits for a pool that is closed.');
        }
        $this->runUntil($this->now + 60_000);
        self::hold($this->rules->take() === [], 'A closed pool still does something.');
        self::hold($this->rules->due() === null, 'Something is due in a closed pool.');
    }

    private static function hold(bool $holds, string $message): void
    {
        if (!$holds) {
            throw new \RuntimeException($message);
        }
    }

    private function chance(int $of): bool
    {
        return $this->random->getInt(1, $of) === 1;
    }

    private function unit(): float
    {
        return $this->random->nextFloat();
    }

    /** @return list<GroupMachine> */
    private function members(): array
    {
        return array_values(array_diff_key($this->machines, ['g' => 0]));
    }

    private function machineAt(ServerAddress $address): GroupMachine
    {
        return $this->machines[$address->host[0]];
    }

    /** @param list<string> $members */
    private function teach(GroupMachine $machine, string $writable, array $members): void
    {
        $machine->epoch = $this->epoch;
        // No two lists ever have one revision.
        $machine->revision = pack('JJ', $this->revision, $this->lists);
        $machine->writable = $writable;
        $machine->members = $members;
        $machine->number++;
    }

    /** Something happens to the servers. */
    private function change(): void
    {
        $machine = $this->members()[$this->random->getInt(0, 3)];
        $some = array_values(array_filter($this->members(), fn(GroupMachine $_): bool => !$this->chance(3)));
        switch ($this->random->getInt(0, $this->settings->watches ? 13 : 15)) {
            case 0:
            case 1:
            case 2:
                // Another server takes the writes, and only some of the servers have heard of it.
                $this->epoch++;
                foreach ([...array_filter($some, static fn(GroupMachine $hears): bool => $hears !== $machine), $machine] as $hears) {
                    $this->teach($hears, $machine->id, $machine->members);
                }
                break;
            case 3:
            case 4:
                $machine->alive = false;
                if ($this->chance(2)) {
                    $this->cut($machine);
                }
                break;
            case 5:
            case 6:
                $this->restart($machine);
                break;
            case 7:
                $this->revision++;
                $this->lists++;
                $members = array_values(array_filter(['a', 'b', 'c', 'd'], fn(string $_): bool => !$this->chance(4)));
                foreach ($some as $hears) {
                    $this->teach($hears, $hears->writable, $members);
                }
                break;
            case 8:
                // The group is set up again, so that its numbers start low.
                $this->epoch = $this->random->getInt(0, 2);
                $this->revision = 1;
                $this->lists++;
                foreach ($this->members() as $hears) {
                    $this->teach($hears, $machine->id, $machine->members);
                }
                break;
            case 9:
                $machine->refusal = $this->chance(2) ? Failure::Credentials : Failure::Certificate;
                $this->cut($machine);
                break;
            case 10:
                $machine->group = [self::THEIRS, null, self::OURS][$this->random->getInt(0, 2)];
                $this->cut($machine);
                break;
            case 11:
                $machine->declines = $this->chance(2) ? Failure::ConnectRefused : Failure::ConnectBusy;
                $this->later($this->random->getInt(1, 20_000), static function () use ($machine): void {
                    $machine->declines = null;
                });
                break;
            case 14:
            case 15:
                $machine->silent = true;
                $this->later($this->random->getInt(1, 40_000), static function () use ($machine): void {
                    $machine->silent = false;
                });
                break;
            default:
                $this->machines['g'] = $machine;
                break;
        }
        $this->push();
    }

    /** A server ends, or had ended, and starts again. */
    private function restart(GroupMachine $machine): void
    {
        $machine->alive = true;
        $machine->refusal = null;
        // What the start that ended told last may still be on its way on a connection nobody read.
        $machine->number++;
        $old = $machine->tell();
        $known = $this->rules->known->withId($machine->id);
        if ($old?->writer() !== null && $known?->report?->instance === $old->instance && $this->rules->known->group?->equals($old->groupId) === true) {
            $this->later($this->random->getInt(1, 2_000), function () use ($known, $old): void {
                if ($known->gone || $known->report?->writer() === null || $known->report->instance === $old->instance) {
                    return;
                }
                [$writable, $report] = [$this->rules->known->writable, $known->report];
                $this->rules->reported($this->now, new Opened($known, $known->address()), $old);
                self::hold($this->rules->known->writable === $writable && $known->report === $report, \sprintf('A report of a start of %s that ended changed what the client knows.', $known->id ?? '-'));
            });
        }
        $machine->instance = ++$this->starts;
        $machine->number = 1;
        // A server that starts names nobody until it has read its own list.
        $machine->starting = $this->chance(2);
        if ($machine->starting) {
            $this->later($this->random->getInt(1, 1_000), function () use ($machine): void {
                $machine->starting = false;
                $machine->number++;
                $this->push();
            });
        }
        $this->cut($machine);
    }

    /** A write was answered with its position, or its answer was lost: a read within an age asks for what covers it. */
    private function write(): void
    {
        if ($this->rules->known->group === null) {
            return;
        }
        $own = $this->rules->ownWrites;
        $asked = $own->stamp($this->now);
        if ($this->chance(5)) {
            $own->lost($this->now, self::DATABASE);
            $own->told(self::DATABASE, $this->written, true, $asked);
            self::hold($own->isLost(self::DATABASE), 'An answer to what was sent before a write was lost covers it.');
            return;
        }
        $own->told(self::DATABASE, ++$this->written, true, $asked);
        self::hold($own->highest(self::DATABASE) === $this->written, 'A position told last is not the highest.');
        self::hold(!$own->isLost(self::DATABASE), 'A write is still in doubt after a current answer to what was sent later.');
    }

    /**
     * A position is forgotten only when the group's numbers started again: a server that takes writes says a lower epoch for
     * two heartbeats. On one address nothing says so.
     */
    private function holdPosition(): void
    {
        $claims = array_filter($this->rules->known->servers, static fn(KnownServer $server): bool => $server->isUp() && $server->report?->has(ServerGroup::TAKES_WRITES) === true);
        // The list may start again in the same moment, and the server that spoke be none of it.
        $since = $this->claimedSince;
        // Without watches the time a server has said so runs on until one that is up says the highest epoch.
        $quiet = !$this->settings->watches && array_filter($this->rules->known->servers, fn(KnownServer $server): bool => $server->isUp() && ($server->report->epoch ?? -1) >= $this->rules->known->epoch) === [];
        $this->claimedSince = $claims !== [] ? $since ?? $this->now : ($quiet ? $since : null);
        $known = $this->rules->ownWrites->highest(self::DATABASE);
        if ($this->known !== null && $known === null) {
            self::hold(!$this->settings->direct, 'A client that stays on one address forgot what it wrote.');
            self::hold(
                $since !== null && (!$this->settings->watches || $this->now - $since >= 20_000),
                \sprintf('The client forgot what it wrote, and a server that takes writes has spoken since %s.', $since ?? 'never'),
            );
        }
        $this->known = $known;
    }

    /**
     * A call asks for a server. It gets a connection there, or fails on it, unless it always `$reaches` it. After work that
     * failed, `$before` is the attempt before.
     */
    private function ask(Reads $reads, ?int $stalenessMs, bool $reaches = false, ?GroupCall $before = null): GroupCall
    {
        $call = new GroupCall(
            $reads,
            $stalenessMs,
            self::DATABASE,
            goesOnFrom: $before,
            draw: [$this->unit(), $this->unit()],
        );
        $this->rules->act($this->now);
        $this->obey();
        if (!$reaches) {
            $this->calls[$call] = $this->now;
        }
        $this->isAnyCallHidden = $reaches;
        $this->rules->choose($this->now, $call);
        if (!$this->settings->watches && !$this->rules->known->isAlone() && $call->server !== null) {
            self::hold($this->now - $call->server->answeredAt < 10_000, 'A call went to a server that said nothing for a heartbeat.');
        }
        $this->obey();
        return $call;
    }

    private function open(GroupCall $call): void
    {
        [$server, $address, $through] = [$call->server, $call->address, $call->through];
        \assert($server !== null && $address !== null);
        $after = $this->settings->watches || $through || $this->rules->known->isAlone() ? $this->random->getInt(1, 40) : $this->answersAfter($this->machineAt($address));
        if ($after > 1_000) {
            $this->later(1_000, function () use ($call, $server, $address, $after): void {
                if (!self::isGiven($call, $server) || $call->address !== $address || !isset($this->calls[$call])) {
                    return;
                }
                $answers = $this->answers[$call];
                $check = $this->rules->silent($this->now, new Opened($server, $address), $call);
                self::hold($check !== 0 && $check === $server->check, 'An opening that takes long is nobody\'s.');
                $this->checkBegan[$server] = $this->now - 1_000;
                $this->answer(new Opened($server, $address, $check), $after - 1_000);
                $this->obey();
                self::hold($this->answers[$call] > $answers && $call->server !== $server, 'A call still waits for a server that is silent.');
            });
            return;
        }
        $this->later($after, function () use ($call, $server, $address, $through): void {
            if (!self::isGiven($call, $server) || $call->address !== $address || !isset($this->calls[$call])) {
                return;
            }
            $machine = $this->machineAt($address);
            $opened = new Opened($server, $address, 0, $through);
            $answers = $this->answers[$call];
            if (!$machine->alive || $machine->silent || ($through && $this->chance(2))) {
                $this->rules->failed($this->now, $opened, Failure::Opening, 1.0, $call);
            } elseif ($machine->refusal !== null) {
                $this->rules->failed($this->now, $opened, $machine->refusal, 1.0, $call);
            } elseif ($machine->declines !== null) {
                $before = $server->state();
                $this->rules->failed($this->now, $opened, $machine->declines, 0.5 + $this->unit() / 2, $call);
                self::hold($server->state() === $before, 'A Connect a server did not take said something about the server.');
            } else {
                $owner = $this->rules->reported($this->now, new Opened($server, $address, 0, $through, true), $machine->tell());
                if ($owner !== null && !$through && $this->chance(3)) {
                    $this->connections[] = [new Opened($owner, $address), $machine];
                }
                if ($owner !== null && self::isGiven($call, $owner)) {
                    $this->rules->leave($this->now, $call);
                    unset($this->calls[$call]);
                    $this->obey();
                    if ($this->chance(4)) {
                        $this->fail($call, $owner, $address);
                    }
                    return;
                }
            }
            $this->obey();
            self::hold($this->answers[$call] > $answers, 'A call whose connection is of no use to it was told nothing.');
        });
    }

    private static function isGiven(GroupCall $call, KnownServer $server): bool
    {
        return $call->refusal === null && $call->server === $server;
    }

    /** The work of a call failed on the connection it had, and is sent again, as the pool does it. */
    private function fail(GroupCall $call, KnownServer $server, ServerAddress $address): void
    {
        $this->rules->failed($this->now, new Opened($server, $address), Failure::Ended);
        $this->obey();
        $next = [Next::Again, Next::Changed, Next::Uncounted, Next::OnWritable][$this->random->getInt(0, 3)];
        $made = $call->attempts;
        $most = $this->chance(10) ? 1 : 5;
        $pause = $this->rules->attemptEnded($this->now, $call, $next, $this->unit(), $most);
        $over = match ($next) {
            Next::Again => $made->counted + 1 >= $most,
            Next::Changed => $most === 1 || ($made->until !== null && $made->until <= $this->now),
            default => false,
        };
        self::hold(($pause === null) === $over, \sprintf('After %d conflicts and %s the next attempt waits %s ms.', $made->counted, $next->value, $pause ?? 'no'));
        if ($pause === null) {
            return;
        }
        self::hold($pause >= 0 && $pause < 1_000, 'A pause is longer than the longest.');
        // Only after a conflict is the pause waited out. Any other call asks at once, and the pause is for the servers it failed on.
        $this->later($next === Next::Again ? $pause : 0, function () use ($call): void {
            $another = $this->ask($call->reads, $call->stalenessMs, false, $call);
            $row = $another->attempts->until;
            self::hold($row === null || $another->deadline === $row, 'An attempt in a row has more time than the row.');
        });
    }

    /** Every watch of a server that lives reads its newest report. */
    /** Something arrives on a connection that was opened a while ago. */
    private function read(): void
    {
        $place = $this->random->getInt(0, \count($this->connections) - 1);
        [$opened, $machine] = $this->connections[$place];
        if ($opened->server->gone || !$machine->alive || $this->chance(4)) {
            array_splice($this->connections, $place, 1);
            return;
        }
        if ($this->rules->reported($this->now, $opened, $machine->tell()) !== $opened->server) {
            array_splice($this->connections, $place, 1);
        }
    }

    private function push(): void
    {
        foreach (iterator_to_array($this->watches, false) as $server) {
            $watch = $this->watches[$server];
            if (!$watch->machine->alive || $watch->machine->refusal !== null) {
                continue;
            }
            $this->later(2, function () use ($server, $watch): void {
                $told = $watch->machine->tell();
                if ($this->watchOf($server) !== $watch || $told === null) {
                    return;
                }
                $opened = new Opened($server, $watch->address);
                if ($this->rules->reported($this->now, $opened, $told) !== $server && isset($this->watches[$server])) {
                    unset($this->watches[$server]);
                    $this->rules->failed($this->now, $opened, Failure::WatchEnded);
                }
            });
        }
    }

    /** The connections to `$machine` end. */
    private function cut(GroupMachine $machine): void
    {
        foreach (iterator_to_array($this->watches, false) as $server) {
            $watch = $this->watches[$server];
            if ($watch->machine !== $machine) {
                continue;
            }
            unset($this->watches[$server]);
            $failure = $this->chance(2) ? Failure::WatchEnded : Failure::Ended;
            $this->later(1, function () use ($server, $watch, $failure): void {
                if (!isset($this->watches[$server]) && !$server->gone) {
                    $this->rules->failed($this->now, new Opened($server, $watch->address), $failure);
                }
            });
        }
    }

    /** @return ?Watch */
    private function watchOf(KnownServer $server): ?object
    {
        return isset($this->watches[$server]) ? $this->watches[$server] : null;
    }

    private function later(int $after, \Closure $action): void
    {
        $this->pending->insert($action, [-($this->now + $after), -$this->order++]);
    }

    private function nextPending(): ?int
    {
        if ($this->pending->isEmpty()) {
            return null;
        }
        $this->pending->setExtractFlags(\SplPriorityQueue::EXTR_PRIORITY);
        /** @var array{int, int} $priority */
        $priority = $this->pending->top();
        $this->pending->setExtractFlags(\SplPriorityQueue::EXTR_DATA);
        return -$priority[0];
    }

    private function runUntil(int $end): void
    {
        while (true) {
            $next = min($this->nextPending() ?? \PHP_INT_MAX, $this->rules->due() ?? \PHP_INT_MAX);
            if ($next > $end) {
                break;
            }
            self::hold($next >= $this->now, \sprintf('Something is due at %d, and it is %d.', $next, $this->now));
            $this->now = $next;
            // What was due is looked at before what happens next can change it.
            $this->rules->act($this->now);
            $this->obey();
            if (($this->nextPending() ?? \PHP_INT_MAX) <= $this->now) {
                /** @var \Closure(): void $action */
                $action = $this->pending->extract();
                $action();
            }
            $this->obey();
        }
        $this->now = $end;
        $this->rules->act($this->now);
        $this->obey();
    }

    /** Does what the rules decided, as the pool does. */
    private function obey(): void
    {
        foreach ($this->rules->take() as $decision) {
            $server = $decision->server;
            switch ($decision->action) {
                case Action::Check:
                    \assert($server !== null && $decision->address !== null);
                    self::hold(!isset($this->checkBegan[$server]) || $this->now - $this->checkBegan[$server] >= 500, \sprintf('%s was checked twice within half a second.', $server->id ?? $decision->address));
                    if (!$this->settings->watches) {
                        $running = array_filter($this->rules->known->servers, fn(KnownServer $known): bool => $known !== $server && $known->check !== 0 && $this->now - $this->checkBegan[$known] < 1_000);
                        self::hold($running === [], 'Without watches, a check began beside one that has run for less than a second.');
                        self::hold($this->isAnyCallWaiting() || $server === $this->rules->known->named(), 'Without watches, a check began while no call waits.');
                    }
                    $this->checkBegan[$server] = $this->now;
                    unset($this->watches[$server]);
                    $this->check(new Opened($server, $decision->address, $decision->check));
                    break;
                case Action::CloseCheck:
                    \assert($server !== null);
                    self::hold(!$this->settings->watches && $server->check === 0, 'A check was closed that is to go on.');
                    self::hold(array_filter(iterator_to_array($this->calls, false), static fn(GroupCall $call): bool => $call->refusal === null) === [], 'A check was closed while a call has no connection.');
                    break;
                case Action::Ping:
                    \assert($server !== null);
                    self::hold($this->settings->watches, 'Without watches, a watch sent a Ping.');
                    $this->ping($server);
                    break;
                case Action::ProbeShort:
                    \assert($server !== null);
                    self::hold($this->settings->watches, 'Without watches, a server was asked that another took over from.');
                    self::hold($server !== $this->rules->known->writable, 'The server that takes writes was asked as one that another took over from.');
                    self::hold(\in_array($server->state(), [ServerState::Up, ServerState::Suspect], true), \sprintf('A server was asked as one another took over from, though it is %s.', $server->state()->value));
                    break;
                case Action::Forget:
                    \assert($server !== null);
                    unset($this->watches[$server]);
                    break;
                case Action::Answer:
                    \assert($decision->call !== null);
                    $this->holdAnswer($decision->call);
                    if ($decision->call->server !== null) {
                        $this->open($decision->call);
                    }
                    break;
                default:
                    break;
            }
        }
        $this->holdAll();
    }

    private function isAnyCallWaiting(): bool
    {
        // The world's own list misses the call it asks for at this moment to see where it goes.
        return $this->calls->count() === 0 || array_filter(iterator_to_array($this->calls, false), static fn(GroupCall $call): bool => $call->server === null) !== [];
    }

    private function ping(KnownServer $server): void
    {
        $watch = $this->watchOf($server);
        if ($watch === null) {
            return;
        }
        if ($watch->machine->alive) {
            $trip = $this->random->getInt(1, 60);
            $this->later($trip, function () use ($server, $watch, $trip): void {
                if ($this->watchOf($server) === $watch) {
                    $this->rules->ponged($this->now, $server, $trip);
                }
            });
            return;
        }
        $this->later(5_000, function () use ($server, $watch): void {
            if ($this->watchOf($server) === $watch) {
                unset($this->watches[$server]);
                $this->rules->failed($this->now, new Opened($server, $watch->address), Failure::Ping);
            }
        });
    }

    private function check(Opened $opened): void
    {
        $this->answer($opened, $this->answersAfter($this->machineAt($opened->address)));
    }

    /** How long an opening takes until it ends in some way, when nobody gives it up before. */
    private function answersAfter(GroupMachine $machine): int
    {
        return match (true) {
            $machine->silent => 30_000,
            // Many clients sign in to it at once.
            $machine->alive && !$this->settings->watches && $this->chance(8) => $this->random->getInt(500, 3_000),
            $machine->alive => $this->random->getInt(1, 30),
            $this->chance(2) => 1,
            default => 5_000,
        };
    }

    /** The check that opened `$opened` ends `$after` milliseconds from now. */
    private function answer(Opened $opened, int $after): void
    {
        $this->later($after, function () use ($opened): void {
            $machine = $this->machineAt($opened->address);
            if (!$machine->alive || $machine->silent) {
                $this->rules->failed($this->now, $opened, Failure::Opening, 0.5 + $this->unit() / 2);
                return;
            }
            if ($machine->refusal !== null) {
                $this->rules->failed($this->now, $opened, $machine->refusal);
                return;
            }
            if ($machine->declines !== null) {
                $wasUp = $opened->server->isUp();
                $this->rules->failed($this->now, $opened, $machine->declines, 0.5 + $this->unit() / 2);
                self::hold(!$wasUp || $machine->declines !== Failure::ConnectBusy || $opened->server->isUp(), 'A server that has no place for a watch is used no more.');
                return;
            }
            $owner = $this->rules->reported($this->now, $opened, $machine->tell());
            if ($owner !== null && $this->settings->watches && !$this->settings->direct) {
                $this->watches[$owner] = (object) ['machine' => $machine, 'address' => $opened->address];
            }
        });
    }

    /** What must be true of an answer to a call. */
    private function holdAnswer(GroupCall $call): void
    {
        $this->answers[$call] = ($this->answers[$call] ?? 0) + 1;
        $server = $call->server;
        $state = $this->rules->known->state();
        if ($call->refusal !== null || $server === null || $this->settings->direct || \in_array($state, [GroupState::Finding, GroupState::Single], true)) {
            return;
        }
        $name = $server->id ?? 'a server without an id';
        self::hold($state === GroupState::Following, 'A call got a server of a group that is split.');
        self::hold($server->isUp() && !$server->gone, \sprintf('A call got %s, which is %s.', $name, $server->state()->value));
        $report = $server->report;
        if ($report === null) {
            throw new \RuntimeException(\sprintf('A call got %s, which told nothing.', $name));
        }
        $highest = 0;
        foreach ($this->rules->known->speaking() as [, $said]) {
            $highest = max($highest, $said->epoch);
        }
        self::hold($report->epoch === $highest, \sprintf('A call got %s of epoch %d, and another says %d.', $name, $report->epoch, $highest));
        $mayWrite = $call->reads !== Reads::ReadOnly || $call->writableDecides;
        $takesWrites = $report->has(ServerGroup::TAKES_WRITES);
        self::hold(!$call->isPausedAt($server), \sprintf('A call asks %s again before its pause is over.', $name));
        if ($call->through) {
            self::hold(!$takesWrites && $mayWrite, \sprintf('A call is carried on by %s, which it could use itself.', $name));
            return;
        }
        if ($takesWrites) {
            self::hold($mayWrite || $call->notServedBy !== [], 'A read for servers that only read went to the one that takes writes.');
            return;
        }
        self::hold(!\in_array($server, $call->notServedBy, true), \sprintf('A call went to %s again, which had refused it for good.', $name));
        self::hold($call->isDeclared(), \sprintf('A write went to %s, which only reads.', $name));
        self::hold($this->rules->known->listed($server) !== null, \sprintf('A read went to %s, which the list does not name.', $name));
        self::hold(
            $call->stalenessMs === null ? $report->has(ServerGroup::CURRENT_READS) : $report->has(ServerGroup::STALE_READS) && $report->stalenessMs <= max(2_000, $call->stalenessMs),
            \sprintf('A read went to %s, which does not serve it.', $name),
        );
    }

    /** What must be true at any time. */
    private function holdAll(): void
    {
        $due = $this->rules->due();
        self::hold($due === null || $due > $this->now, \sprintf('Something is still due at %s, and it is %d.', $due ?? 'never', $this->now));
        $servers = $this->rules->known->servers;
        foreach ($this->settings->given as $address) {
            self::hold(\count(array_filter($servers, static fn(KnownServer $server): bool => $server->at($address)?->given === true)) === 1, \sprintf('Not one server has the given address %s.', $address));
        }
        $ids = array_values(array_filter(array_map(static fn(KnownServer $server): ?string => $server->id, $servers), static fn(?string $id): bool => $id !== null));
        self::hold(array_unique($ids) === $ids, 'Two servers have one id.');
        foreach ($this->rules->known->list as $listed) {
            self::hold(\in_array($listed->id, $ids, true), \sprintf('The client does not know %s of its list.', $listed->id));
        }
        foreach ($servers as $server) {
            self::hold($server->addresses !== [] && isset($server->addresses[$server->place]), 'A server has no address.');
        }
        $this->holdPosition();
        foreach (iterator_to_array($this->calls, false) as $call) {
            if ($call->refusal !== null) {
                unset($this->calls[$call]);
                continue;
            }
            if ($call->server === null) {
                self::hold($this->now <= $this->calls[$call] + 30_000, \sprintf('A call waits since %d, and it is %d.', $this->calls[$call], $this->now));
                self::hold($this->rules->known->state() !== GroupState::Split, 'A call waits for a group that is split.');
                self::hold($due !== null || $this->isAnyChecked(), 'A call waits, and nothing will ever happen.');
            }
        }
        if (!$this->settings->watches && $this->calls->count() === 0) {
            self::hold($this->isAnyCallHidden || !$this->isAnyChecked(), 'A check runs, and no call needs it.');
        }
        if (!$this->settings->watches || $due === null) {
            return;
        }
        foreach ($servers as $server) {
            self::hold(
                $server->check !== 0 || $server->checkDue !== null || ($server->pingDue !== null && $server->state() === ServerState::Up),
                \sprintf('Nothing will ever tell of %s again, which is %s.', $server->id ?? $server->address(), $server->state()->value),
            );
        }
    }

    private function isAnyChecked(): bool
    {
        return array_filter($this->rules->known->servers, static fn(KnownServer $server): bool => $server->check !== 0) !== [];
    }
}
