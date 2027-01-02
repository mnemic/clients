<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support;

use Mnemic\CancelHandle;
use Mnemic\Exception\InvalidOperationException;
use Mnemic\Internal\SeveralStreams;
use Mnemic\Internal\StreamWait;
use Mnemic\Transport\Waiter;

/**
 * A blocking waiter, as a PHP program without an event loop has, which has the scripted servers answer while the client
 * waits. `$onWait` runs in each wait, as a signal handler would.
 */
final class GroupWaiter implements Waiter, SeveralStreams
{
    private const float BOUND = 20.0;
    private const float SLICE = 0.002;

    /** @var ?\Closure(): void */
    public ?\Closure $onWait = null;

    public function __construct(
        private readonly ScriptedGroup $group,
    ) {}

    public function now(): float
    {
        return hrtime(true) / 1e9;
    }

    public function wait(mixed $stream, int $events, ?float $deadline, ?CancelHandle $cancel = null, ?object $key = null): int
    {
        $client = \is_resource($stream) && $events !== 0 ? $stream : null;
        if ($client === null && $deadline === null) {
            throw new InvalidOperationException('The call would wait for another fiber, and the waiter runs none.');
        }
        $bound = $this->now() + self::BOUND;
        while (true) {
            if ($this->onWait !== null) {
                ($this->onWait)();
            }
            if ($cancel?->isCancelled() === true) {
                return 0;
            }
            $this->group->tick();
            $read = $client !== null && ($events & self::READ) !== 0 ? [$client] : [];
            $write = $client !== null && ($events & self::WRITE) !== 0 ? [$client] : [];
            $watched = [...$this->group->streams(), ...$read];
            $except = [];
            $now = $this->now();
            if ($now >= $bound) {
                throw new \RuntimeException('A wait on the scripted servers did not end within its bound.');
            }
            $left = max(0.0, min($deadline ?? $bound, $now + self::SLICE) - $now);
            if ($watched === [] && $write === []) {
                usleep((int) ($left * 1e6));
            } else {
                @stream_select($watched, $write, $except, 0, (int) ($left * 1e6));
            }
            $mask = ($client !== null && \in_array($client, $watched, true) ? self::READ : 0) | ($write !== [] ? self::WRITE : 0);
            if ($mask !== 0) {
                return $mask;
            }
            if ($deadline !== null && $this->now() >= $deadline) {
                return 0;
            }
        }
    }

    public function waitForAny(array $waits, float $deadline, ?CancelHandle $cancel = null): array
    {
        while (true) {
            if ($this->onWait !== null) {
                ($this->onWait)();
            }
            if ($cancel?->isCancelled() === true) {
                return [];
            }
            $this->group->tick();
            $servers = $this->group->streams();
            $left = min($deadline - $this->now(), self::SLICE);
            $ready = StreamWait::select($servers === [] ? $waits : $waits + [-1 => new StreamWait($servers, self::READ, 0.0)], $left) ?? [];
            $ready = array_values(array_filter($ready, static fn(int $key): bool => $key !== -1));
            if ($ready !== [] || $this->now() >= $deadline) {
                return $ready;
            }
        }
    }

    public function notify(object $key): void {}

    public function isConcurrent(): bool
    {
        return false;
    }

    public function repeat(float $interval, \Closure $tick): ?string
    {
        return null;
    }

    public function cancelRepeat(string $id): void {}

    public function defer(\Closure $task): bool
    {
        return false;
    }
}
