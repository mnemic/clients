<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support;

use Mnemic\Internal\Group\Timers;
use Mnemic\Transport\RevoltWaiter;
use Mnemic\Transport\Waiter;
use Revolt\EventLoop;

/**
 * The scripted servers of one scenario of `groups.json`, which answer whenever the client waits: a waiter serves them, or
 * the event loop does.
 */
final class ScriptedGroup
{
    /** @var array<string, ScriptedServer> */
    public array $servers = [];
    /** @var array<string, string> whole frames by name */
    public readonly array $frames;
    public readonly int $settleMs;
    /** @var list<array{string, string, array{maxStalenessMs: int, minPosition: ?int}|null}> every statement, whoever received it, in order */
    public array $order = [];
    /** @var list<string> the statements sent without asking what became of their commit */
    public array $unasked = [];
    /** @var ?\Closure(ScriptedServer, ScriptedConnection, string): (list<mixed>|null) what answers each statement in place of the script */
    public ?\Closure $decides = null;
    /** @var ?\Closure(): bool whether a server can carry a session on to the one that takes writes now */
    public ?\Closure $carries = null;
    /** @var ?\Closure(): void what goes on beside the answers */
    public ?\Closure $onTick = null;
    /** @var array<string, mixed> */
    private readonly array $answers;
    /** @var list<string> the servers that count the arrivals of a statement together */
    private readonly array $across;
    /** @var array<string, int> */
    private array $arrived = [];
    /** @var array<int, array{float, \Closure(): void}> what is to be done, and when */
    private array $changes = [];
    /** @var array<int, string> */
    private array $watchers = [];
    private ?string $timer = null;

    /**
     * @param array<string, mixed> $kit      the whole file
     * @param array<string, mixed> $scenario
     * @param bool $replacedKnows whether a server knows, once it is asked again, that another took over from it. The
     *        scenarios leave it saying that it takes writes, which a client with a watch on the other one sees through,
     *        and one without cannot.
     */
    public function __construct(array $kit, array $scenario, private readonly bool $replacedKnows = false)
    {
        $this->frames = array_map(Kit::bytes(...), Kit::object($kit['frames']));
        $this->answers = Kit::object($kit['answers']);
        $this->settleMs = Kit::int(Kit::object($kit['times'])['settleMs']);
        $this->across = array_map(Kit::string(...), Kit::list($scenario['countsAnswersAcross'] ?? []));
        foreach (Kit::object($scenario['servers']) as $id => $script) {
            $this->servers[$id] = new ScriptedServer($this, $id, Kit::object($script));
        }
        foreach (Kit::object($scenario['servers']) as $id => $script) {
            $leadsTo = Kit::object($script)['leadsTo'] ?? null;
            $this->servers[$id]->leadsTo = $leadsTo === null ? null : $this->servers[Kit::string($leadsTo)];
        }
    }

    /** The times the kit plays its scenarios by, and 100 ms for the next check of a client without background work. */
    public static function timers(int $pauseFirstMs = 20, int $pauseMostMs = 1_000, mixed $others = []): Timers
    {
        /** @var array<string, int> $times */
        $times = array_map(Kit::int(...), Kit::object($others) + Kit::object(Kit::load('groups.json')['times']));
        return new Timers(...['pauseFirstMs' => $pauseFirstMs, 'pauseMostMs' => $pauseMostMs, 'nextCheckMs' => 100] + $times);
    }

    /**
     * Run `$body` against the servers of `$group`, on an event loop or with a waiter that blocks, and close them.
     *
     * @param \Closure(self, Waiter): void $body
     */
    public static function play(self $group, bool $loop, \Closure $body): void
    {
        try {
            if (!$loop) {
                $body($group, new GroupWaiter($group));
                return;
            }
            $group->attachToLoop();
            $done = EventLoop::getSuspension();
            $failure = null;
            EventLoop::queue(static function () use ($group, $body, $done, &$failure): void {
                try {
                    $body($group, new RevoltWaiter());
                } catch (\Throwable $error) {
                    $failure = $error;
                }
                $done->resume();
            });
            $done->suspend();
            if ($failure !== null) {
                throw $failure;
            }
        } finally {
            $group->close();
        }
    }

    /**
     * What a server sends for a statement, or null when it never answers.
     *
     * @return list<mixed>|null
     */
    public function answer(ScriptedServer $server, string $word): ?array
    {
        $answer = $server->answers[$word] ?? $this->answers[$word] ?? null;
        if (!\is_array($answer)) {
            return null;
        }
        $answer = Kit::list($answer);
        if (!\is_array($answer[0] ?? null) || !array_is_list($answer[0])) {
            return $answer;
        }
        $who = (\in_array($server->id, $this->across, true) ? '' : $server->id) . ' ' . $word;
        $this->arrived[$who] = ($this->arrived[$who] ?? 0) + 1;
        return Kit::list($answer[min($this->arrived[$who], \count($answer)) - 1]);
    }

    /** @param array<string, mixed> $reports */
    public function change(array $reports): void
    {
        foreach ($reports as $id => $report) {
            $report = Kit::object($report);
            $this->servers[$id]->change($report);
            foreach ($this->replacedKnows && \in_array('writes', Kit::list($report['flags']), true) ? $this->servers : [] as $other) {
                if (!isset($reports[$other->id]) && $other->tells !== null && Kit::int($other->tells['epoch']) < Kit::int($report['epoch'])) {
                    $flags = array_values(array_filter(Kit::list($other->tells['flags']), static fn(mixed $flag): bool => $flag !== 'writes'));
                    $other->tells = ['epoch' => $report['epoch'], 'flags' => $flags, 'writable' => $id] + $other->tells;
                }
            }
        }
    }

    /** @param array<string, mixed> $reports */
    public function changeAfter(int $milliseconds, array $reports): void
    {
        $this->after($milliseconds, fn() => $this->change($reports));
    }

    /** The whole process stands still for so long, the client and the servers alike. */
    public function standStillAfter(int $milliseconds, int $for): void
    {
        $this->after($milliseconds, static fn() => usleep($for * 1000));
    }

    /** @param \Closure(): void $task */
    private function after(int $milliseconds, \Closure $task): void
    {
        $this->changes[] = [microtime(true) + $milliseconds / 1000, $task];
    }

    /** Do what is due, and go on with every answer. */
    public function tick(): void
    {
        if ($this->onTick !== null) {
            ($this->onTick)();
        }
        foreach ($this->changes as $place => [$at, $task]) {
            if (microtime(true) >= $at) {
                unset($this->changes[$place]);
                $task();
            }
        }
        foreach ($this->servers as $server) {
            if ($server->frozen) {
                continue;
            }
            $server->accept();
            foreach ($server->connections as $connection) {
                $connection->readable();
                $connection->tick();
            }
        }
    }

    /** @return list<resource> every stream something may arrive on */
    public function streams(): array
    {
        $streams = [];
        foreach ($this->servers as $server) {
            if ($server->frozen) {
                continue;
            }
            if (\is_resource($server->listener)) {
                $streams[] = $server->listener;
            }
            foreach ($server->connections as $connection) {
                $streams[] = $connection->stream;
            }
        }
        return $streams;
    }

    /** Serve from the event loop. */
    public function attachToLoop(): void
    {
        foreach ($this->servers as $server) {
            if (\is_resource($server->listener)) {
                $this->watchers[(int) $server->listener] = EventLoop::unreference(EventLoop::onReadable($server->listener, $this->tick(...)));
            }
        }
        $this->timer = EventLoop::unreference(EventLoop::repeat(0.005, $this->tick(...)));
    }

    public function attach(ScriptedConnection $connection): void
    {
        if ($this->timer !== null) {
            $this->watchers[(int) $connection->stream] = EventLoop::unreference(EventLoop::onReadable($connection->stream, $this->tick(...)));
        }
    }

    public function detach(ScriptedConnection $connection): void
    {
        $this->unwatch($connection->stream);
    }

    /** @param resource $stream */
    public function unwatch(mixed $stream): void
    {
        $watcher = $this->watchers[(int) $stream] ?? null;
        if ($watcher !== null) {
            EventLoop::cancel($watcher);
            unset($this->watchers[(int) $stream]);
        }
    }

    /** @return list<string> the callbacks the event loop holds beside those of these servers */
    public function others(): array
    {
        return array_values(array_diff(EventLoop::getIdentifiers(), $this->watchers, [$this->timer]));
    }

    /** How many connections are open, over all servers. */
    public function open(): int
    {
        return array_sum(array_map(static fn(ScriptedServer $server): int => \count($server->connections), $this->servers));
    }

    public function close(): void
    {
        foreach ($this->servers as $server) {
            foreach ($server->connections as $connection) {
                $connection->close();
            }
        }
        foreach ($this->watchers as $watcher) {
            EventLoop::cancel($watcher);
        }
        if ($this->timer !== null) {
            EventLoop::cancel($this->timer);
        }
        foreach ($this->servers as $server) {
            if (\is_resource($server->listener)) {
                fclose($server->listener);
            }
        }
    }
}
