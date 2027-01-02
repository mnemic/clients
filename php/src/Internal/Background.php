<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal;

/**
 * What a waiter with an event loop offers beside `Waiter`: work between the client's calls, on which a pool keeps a watch
 * to each of its servers. None of it keeps the process alive.
 *
 * @internal
 */
interface Background
{
    /**
     * Run `$task` once, `$seconds` from now; `cancel` takes the identifier.
     *
     * @param \Closure(): void $task
     */
    public function delay(float $seconds, \Closure $task): string;

    /**
     * Run `$task` each time `$stream` can be read, until `cancel` takes the identifier.
     *
     * @param resource $stream
     * @param \Closure(): void $task
     */
    public function readable(mixed $stream, \Closure $task): string;

    public function cancel(string $id): void;
}
