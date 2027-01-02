<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support;

use Mnemic\CancelHandle;
use Mnemic\Internal\Background;
use Mnemic\Transport\RevoltWaiter;
use Mnemic\Transport\Waiter;

/**
 * An event loop that is always a little late, as one of a busy process, and in which something happens in the moment after each
 * timer ran: `$after`, which is given the timer's seconds.
 */
final class LateLoop implements Waiter, Background
{
    private const int LATE_US = 5_000;

    /** @var ?\Closure(float): void */
    public ?\Closure $after = null;

    public function __construct(private readonly RevoltWaiter $loop = new RevoltWaiter()) {}

    public function now(): float
    {
        return $this->loop->now();
    }

    public function wait(mixed $stream, int $events, ?float $deadline, ?CancelHandle $cancel = null, ?object $key = null): int
    {
        return $this->loop->wait($stream, $events, $deadline, $cancel, $key);
    }

    public function notify(object $key): void
    {
        $this->loop->notify($key);
    }

    public function isConcurrent(): bool
    {
        return true;
    }

    public function repeat(float $interval, \Closure $tick): string
    {
        return $this->loop->repeat($interval, $tick);
    }

    public function cancelRepeat(string $id): void
    {
        $this->loop->cancelRepeat($id);
    }

    public function defer(\Closure $task): bool
    {
        return $this->loop->defer($task);
    }

    public function delay(float $seconds, \Closure $task): string
    {
        return $this->loop->delay($seconds, function () use ($seconds, $task): void {
            usleep(self::LATE_US);
            $task();
            if ($this->after !== null) {
                ($this->after)($seconds);
            }
        });
    }

    public function readable(mixed $stream, \Closure $task): string
    {
        return $this->loop->readable($stream, $task);
    }

    public function cancel(string $id): void
    {
        $this->loop->cancel($id);
    }
}
