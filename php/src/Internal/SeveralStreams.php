<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal;

use Mnemic\CancelHandle;

/**
 * What a waiter that blocks the process offers beside `Waiter`: one wait for the streams of several openings, so that a
 * call without an event loop opens connections to several servers at once. Under a waiter without it they are looked at
 * in turn, every 20 milliseconds.
 *
 * @internal
 */
interface SeveralStreams
{
    /**
     * Wait until a stream of one of `$waits` is ready, until `$deadline` or until `$cancel` is cancelled.
     *
     * @param non-empty-array<int, StreamWait> $waits
     *
     * @return list<int> the keys of those with a stream that is ready
     */
    public function waitForAny(array $waits, float $deadline, ?CancelHandle $cancel = null): array;
}
