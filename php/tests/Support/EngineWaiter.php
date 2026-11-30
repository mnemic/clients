<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support;

use Mnemic\CancelHandle;
use Mnemic\Exception\InvalidOperationException;
use Mnemic\Transport\Waiter;

/**
 * A waiter that blocks as `SelectWaiter` does and runs an in-process `Engine` while it waits, so a test's client and
 * its server share one process without an event loop. A wait that the engine never ends fails the test after a
 * bound, rather than hanging it. `ticks` counts the waits, and `onWait` runs before each one.
 */
final class EngineWaiter implements Waiter
{
    private const float BOUND = 20.0;

    public int $waits = 0;
    /** @var ?\Closure(): void */
    public ?\Closure $onWait = null;

    public function __construct(
        private readonly Engine $engine,
    ) {}

    public function now(): float
    {
        return hrtime(true) / 1e9;
    }

    public function wait(mixed $stream, int $events, ?float $deadline, ?CancelHandle $cancel = null, ?object $key = null): int
    {
        $this->waits++;
        if ($this->onWait !== null) {
            ($this->onWait)();
        }
        $client = \is_resource($stream) && $events !== 0 ? $stream : null;
        if ($client === null && $deadline === null) {
            throw new InvalidOperationException('The call would wait for another fiber, and the waiter runs none.');
        }
        $bound = $this->now() + self::BOUND;
        while (true) {
            if ($cancel?->isCancelled() === true) {
                return 0;
            }
            [$read, $write] = $this->engine->streams();
            if ($client !== null && ($events & self::READ) !== 0) {
                $read[] = $client;
            }
            if ($client !== null && ($events & self::WRITE) !== 0) {
                $write[] = $client;
            }
            // Windows reports a connection attempt that failed among the exceptions, never as writable.
            $except = $client !== null && ($events & self::WRITE) !== 0 && \PHP_OS_FAMILY === 'Windows' ? [$client] : [];
            $now = $this->now();
            if ($now >= $bound) {
                throw new \RuntimeException('A wait on the engine did not end within its bound.');
            }
            $until = min($deadline ?? $bound, $bound);
            $remaining = max(0.0, $until - $now);
            if ($read !== [] || $write !== []) {
                $seconds = (int) floor($remaining);
                @stream_select($read, $write, $except, $seconds, (int) (($remaining - $seconds) * 1e6));
            } else {
                usleep((int) ($remaining * 1e6));
            }
            $this->engine->serve(array_values(array_filter($read, static fn($ready): bool => $ready !== $client)), array_values(array_filter($write, static fn($ready): bool => $ready !== $client)));
            $mask = 0;
            if ($client !== null && \in_array($client, $read, true)) {
                $mask |= self::READ;
            }
            if ($client !== null && (\in_array($client, $write, true) || \in_array($client, $except, true))) {
                $mask |= self::WRITE;
            }
            if ($mask !== 0) {
                return $mask;
            }
            if ($deadline !== null && $this->now() >= $deadline) {
                return 0;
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
