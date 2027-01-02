<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Transport;

use Mnemic\CancelHandle;
use Mnemic\Exception\InvalidOperationException;
use Mnemic\Internal\SeveralStreams;
use Mnemic\Internal\StreamWait;

/**
 * The default waiter: it blocks the process in `stream_select` until the stream is ready or the deadline passes, as a
 * script, an FPM request or a worker between its requests does, and runs no timers. A cancel handle reaches a wait
 * from a signal handler, which interrupts the select.
 */
final class SelectWaiter implements Waiter, SeveralStreams
{
    public function now(): float
    {
        return hrtime(true) / 1e9;
    }

    public function wait(mixed $stream, int $events, ?float $deadline, ?CancelHandle $cancel = null, ?object $key = null): int
    {
        if ($cancel?->isCancelled() === true) {
            return 0;
        }
        if (!\is_resource($stream) || $events === 0) {
            if ($deadline === null) {
                throw new InvalidOperationException(
                    'The call would wait for another fiber, and the waiter runs none; give it a timeout, or run it on the Revolt waiter.',
                );
            }
            $this->sleepUntil($deadline, $cancel);
            return 0;
        }
        $read = ($events & self::READ) !== 0 ? [$stream] : [];
        $write = ($events & self::WRITE) !== 0 ? [$stream] : [];
        // Windows reports a connection attempt that failed among the exceptions, never as writable.
        $except = ($events & self::WRITE) !== 0 && \PHP_OS_FAMILY === 'Windows' ? [$stream] : [];
        $seconds = null;
        $microseconds = null;
        if ($deadline !== null) {
            $remaining = max(0.0, $deadline - $this->now());
            $seconds = (int) floor($remaining);
            $microseconds = (int) (($remaining - $seconds) * 1e6);
        }
        set_error_handler(static fn(): bool => true);
        try {
            $ready = stream_select($read, $write, $except, $seconds, $microseconds);
        } finally {
            restore_error_handler();
        }
        if ($ready === false) {
            // A signal interrupted the select, whose handler may have cancelled the wait.
            // @phpstan-ignore identical.alwaysFalse (another fiber, a timer or a signal handler cancels the handle while a call waits)
            if ($cancel?->isCancelled() === true || ($deadline !== null && $this->now() >= $deadline)) {
                return 0;
            }
            return $events;
        }
        if ($ready === 0) {
            return 0;
        }
        return ($read !== [] ? self::READ : 0) | ($write !== [] || $except !== [] ? self::WRITE : 0);
    }

    /** @internal */
    public function waitForAny(array $waits, float $deadline, ?CancelHandle $cancel = null): array
    {
        return $cancel?->isCancelled() === true ? [] : StreamWait::select($waits, $deadline - $this->now()) ?? [];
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

    private function sleepUntil(float $deadline, ?CancelHandle $cancel): void
    {
        while ($cancel?->isCancelled() !== true) {
            $remaining = $deadline - $this->now();
            if ($remaining <= 0) {
                return;
            }
            usleep(max(1, (int) ceil($remaining * 1e6)));
        }
    }
}
