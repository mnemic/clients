<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Transport;

use Mnemic\CancelHandle;

/**
 * How a connection waits for its socket, the one thing that differs between a blocking process and an event loop: the
 * client's calls are the same over every waiter, so a statement is one blocking-looking call in a script, an FPM
 * request, a worker or a fiber.
 *
 * `SelectWaiter`, the default, blocks the process in `stream_select`, and nothing else runs meanwhile. `RevoltWaiter`
 * suspends the calling fiber on the Revolt event loop, which AMPHP v3 runs on and ReactPHP reaches through its
 * adapter, so other fibers run while a call waits, several of them on one connection included.
 */
interface Waiter
{
    /** The stream can be read. */
    public const int READ = 1;
    /** The stream can be written, or, on Windows, its connection attempt failed. */
    public const int WRITE = 2;

    /**
     * A monotonic clock in seconds, which every deadline a waiter takes is read on.
     */
    public function now(): float;

    /**
     * Wait until `$stream` is ready for what `$events` asks, until `$deadline` passes, until `$cancel` is cancelled or
     * until `notify($key)` wakes the wait, whichever comes first; the events that are ready, 0 for any other end.
     * Without a stream or events it waits only for the rest. A wait that nothing could ever end, such as one without
     * a deadline that only another fiber could wake under a waiter that runs no other fiber, is refused.
     *
     * @param resource|null $stream
     */
    public function wait(mixed $stream, int $events, ?float $deadline, ?CancelHandle $cancel = null, ?object $key = null): int;

    /** Wake every wait of `$key`. */
    public function notify(object $key): void;

    /** Whether other code, another fiber, can run while a call waits. */
    public function isConcurrent(): bool;

    /**
     * Run `$tick` every `$interval` seconds without keeping the process alive for it, and return the timer's
     * identifier, or null when the waiter runs no timers, as one that blocks the process cannot.
     *
     * @param \Closure(): void $tick
     */
    public function repeat(float $interval, \Closure $tick): ?string;

    public function cancelRepeat(string $id): void;

    /**
     * Run `$task` on the waiter's loop once the code running now lets it, in a fiber of its own, and return true, or
     * return false and run nothing when the waiter runs no loop. A destructor and a generator's cleanup hand what they
     * would read to it, so that they read nothing themselves.
     *
     * @param \Closure(): void $task
     */
    public function defer(\Closure $task): bool;
}
