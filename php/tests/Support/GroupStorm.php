<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support;

use Random\Engine\Mt19937;
use Random\Randomizer;

/**
 * Three servers that hold the same data while everything goes wrong at random: another takes over, the one replaced learns
 * of it late, a server stops or stands still, answers are lost before and after their effect. It keeps the truth of what took effect, for a
 * test to hold what the client says against.
 */
final class GroupStorm
{
    public readonly ScriptedGroup $group;
    /** @var array<int, int> how often each numbered write took effect */
    public array $applied = [];
    /** @var list<string> what no client may ever do */
    public array $wrong = [];
    public int $takeovers = 0;
    private int $epoch = 7;
    private ?string $writer = 'a';
    private float $next = 0.0;
    private bool $calm = false;
    /** @var \WeakMap<ScriptedConnection, array{string, list<int>}> the transaction each connection holds: its id and its writes */
    private \WeakMap $open;
    /** @var array<string, bool> the transactions that ended, and whether they committed */
    private array $ended = [];
    /** @var array<string, float> when each stopped server starts again */
    private array $stopped = [];
    /** @var array<string, float> when each server that stands still goes on */
    private array $frozen = [];
    private readonly Randomizer $random;

    public function __construct(int $seed)
    {
        $this->random = new Randomizer(new Mt19937($seed));
        $this->open = new \WeakMap();
        $servers = [];
        foreach (['a', 'b', 'c'] as $id) {
            $servers[$id] = ['tells' => $this->tells($id)];
        }
        $this->group = new ScriptedGroup(Kit::load('groups.json'), ['servers' => $servers]);
        $this->group->decides = $this->decide(...);
        $this->group->onTick = $this->tick(...);
        $this->group->carries = fn(): bool => $this->writer !== null;
    }

    /** A number from `$from` to `$to`. */
    public function draw(int $from, int $to): int
    {
        return $this->random->getInt($from, $to);
    }

    /** Nothing goes wrong from now on. */
    public function calm(): void
    {
        $this->calm = true;
        foreach (array_keys($this->stopped) as $id) {
            $this->group->servers[$id]->start();
        }
        $this->stopped = $this->frozen = [];
        foreach ($this->group->servers as $server) {
            $server->frozen = false;
            $server->refuses = [];
        }
        $this->takeOver('a', false);
    }

    /** @return array<string, mixed> */
    private function tells(string $id): array
    {
        return ['epoch' => $this->epoch, 'flags' => $id === $this->writer ? ['writes', 'reads', 'staleReads', 'outcomes'] : ['reads', 'staleReads'], 'writable' => $this->writer];
    }

    private function tick(): void
    {
        $now = microtime(true);
        foreach ($this->stopped as $id => $until) {
            if ($now >= $until) {
                unset($this->stopped[$id]);
                $this->group->servers[$id]->start();
                $this->group->servers[$id]->change($this->tells($id));
            }
        }
        foreach ($this->frozen as $id => $until) {
            if ($now >= $until) {
                unset($this->frozen[$id]);
                $this->group->servers[$id]->frozen = false;
            }
        }
        if ($this->calm || $now < $this->next) {
            return;
        }
        $this->next = $now + $this->draw(5, 80) / 1000;
        $id = 'abc'[$this->draw(0, 2)];
        $server = $this->group->servers[$id];
        switch ($this->draw(0, 7)) {
            case 0:
            case 1:
                if (!isset($this->stopped[$id])) {
                    $this->takeOver($id, $this->draw(0, 1) === 1);
                }
                return;
            case 2:
                // Nobody takes writes until the next one takes over.
                $this->writer = null;
                foreach ($this->group->servers as $name => $each) {
                    $each->change($this->tells($name));
                }
                return;
            case 3:
                if (\count($this->stopped) < 2) {
                    $this->stopped[$id] = $now + $this->draw(20, 200) / 1000;
                    if ($id === $this->writer) {
                        $this->writer = null;
                    }
                    $server->stop();
                }
                return;
            case 4:
                foreach ($server->connections as $connection) {
                    if ($this->draw(0, 1) === 1) {
                        $connection->close();
                    }
                }
                return;
            case 5:
                // It takes no more sessions for a while, or not even a watch, and works on for those it has.
                $server->refuses = $server->refuses !== [] ? [] : ['session' => 'Transient/BUSY'] + ($this->draw(0, 1) === 1 ? ['watch' => 'Transient/BUSY'] : []);
                return;
            case 6:
                $this->frozen[$id] = $now + $this->draw(20, 400) / 1000;
                $server->frozen = true;
                return;
            default:
                // The one replaced learns of it.
                $server->change($this->tells($id));
        }
    }

    /** Another server takes writes from now on, and `$quietly` the others do not know it yet. */
    private function takeOver(string $id, bool $quietly): void
    {
        $this->takeovers++;
        $this->epoch++;
        $this->writer = $id;
        foreach ($this->group->servers as $name => $server) {
            if ($name === $id || !$quietly) {
                $server->change($this->tells($name));
            }
        }
    }

    /** @return list<mixed> */
    private function decide(ScriptedServer $server, ScriptedConnection $connection, string $text): array
    {
        $writes = $server->id === $this->writer || ($connection->through && $this->writer !== null);
        $word = explode(' ', $text)[0];
        $fate = $this->calm ? 99 : $this->draw(0, 99);
        switch ($word) {
            case 'WORK':
            case 'INSERT':
                $number = (int) explode(' ', $text)[1];
                $held = $this->open[$connection] ?? null;
                if ($held === null) {
                    return $this->lone($writes, $number, $fate);
                }
                if (!$writes || $fate < 10) {
                    return $fate % 2 === 0 ? ['SessionTerminated', '(close)'] : ['(close)'];
                }
                $this->open[$connection] = [$held[0], [...$held[1], $number]];
                return $fate < 15 ? ['(close)'] : ['done'];
            case 'BEGIN':
                if (!$writes || $fate < 5) {
                    return $fate % 2 === 0 ? ['Transient/BUSY, nothing in doubt'] : ['(close)'];
                }
                $id = $this->random->getBytes(16);
                $this->open[$connection] = [$id, []];
                return [str_replace((string) hex2bin('0193f2a17b5c7d118e2a91b7c4d05f13'), $id, $this->group->frames['began'])];
            case 'COMMIT':
                if (!isset($this->open[$connection])) {
                    // The batch committed by itself before.
                    return $fate < 15 ? ['(close)'] : ['done, no transaction'];
                }
                [$id, $numbers] = $this->open[$connection];
                unset($this->open[$connection]);
                $commits = $writes && $fate >= 15;
                $this->ended[$id] = $commits;
                foreach ($commits ? $numbers : [] as $number) {
                    $this->apply($number);
                }
                return match (true) {
                    $fate < 5, $fate >= 15 && $fate < 30 => ['(close)'],
                    $fate < 10, $fate >= 30 && $fate < 40 => ['Transient/BUSY, in doubt'],
                    !$commits => ['Transient/BUSY, nothing in doubt'],
                    default => ['done'],
                };
            case 'SHOW':
                if (!$writes) {
                    return ['Transient/BUSY, nothing in doubt'];
                }
                if ($fate < 10) {
                    return ['(close)'];
                }
                $id = (string) hex2bin(str_replace('-', '', explode("'", $text)[1]));
                return ['schema of an outcome', match (true) {
                    $fate < 15 => 'unknown',
                    $fate < 25, !isset($this->ended[$id]) && !$this->ends($id) => 'running',
                    default => $this->ended[$id] ?? false ? 'committed' : 'not-committed',
                }, 'end of rows'];
            case 'ROWS':
                return $fate < 10 ? ['schema', '(close)'] : ['schema', 'row', 'end of rows'];
            default:
                unset($this->open[$connection]);
                return ['done, no transaction'];
        }
    }

    /** Whether nothing can commit the transaction any more: no connection holds it. */
    private function ends(string $id): bool
    {
        foreach ($this->open as $connection => [$other]) {
            if ($other === $id && $connection->open) {
                return false;
            }
        }
        $this->ended[$id] = false;
        return true;
    }

    /** @return list<mixed> the answer to a statement that is a transaction of its own */
    private function lone(bool $writes, int $number, int $fate): array
    {
        if (!$writes) {
            return ['Transient/BUSY, nothing in doubt'];
        }
        if ($fate >= 15) {
            $this->apply($number);
        }
        return match (true) {
            $fate < 3, $fate >= 15 && $fate < 20 => ['(close)'],
            $fate < 6, $fate >= 20 && $fate < 25 => ['Transient/BUSY, in doubt'],
            $fate < 10 => ['SessionTerminated', '(close)'],
            $fate < 15 => ['Transient/BUSY, nothing in doubt'],
            default => ['done'],
        };
    }

    private function apply(int $number): void
    {
        $this->applied[$number] = ($this->applied[$number] ?? 0) + 1;
        if ($this->applied[$number] > 1) {
            $this->wrong[] = \sprintf('Write %d took effect %d times.', $number, $this->applied[$number]);
        }
    }
}
