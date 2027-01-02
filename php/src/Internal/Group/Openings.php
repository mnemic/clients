<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

use Mnemic\CancelHandle;
use Mnemic\Internal\SeveralStreams;
use Mnemic\Internal\StreamWait;
use Mnemic\Transport\Waiter;

/**
 * The connections being opened at once without an event loop. They go on only inside a call that waits, all of them over
 * one wait, so that a server that never answers holds back none of the others.
 *
 * @internal
 */
final class Openings
{
    /** @var array<int, Opening> by the identifier of the object */
    private array $running = [];

    public function __construct(
        private readonly Waiter $waiter,
    ) {}

    public function add(Opening $opening): void
    {
        $this->running[spl_object_id($opening)] = $opening;
    }

    /** Give one up, or let one go that is over. */
    public function close(Opening $opening): void
    {
        unset($this->running[spl_object_id($opening)]);
        $opening->close();
    }

    /**
     * Have them go on until one is over, and until `$until` at most, unless the caller cancels or somebody wakes `$key`
     * before.
     *
     * @return list<Opening> those that are over now, which are the caller's
     */
    public function goOn(float $until, ?CancelHandle $cancel, object $key): array
    {
        $waits = [];
        foreach ($this->running as $id => $opening) {
            $wait = $opening->waitsFor();
            if ($wait !== null) {
                $waits[$id] = $wait;
            }
        }
        $over = $this->over();
        if ($over !== []) {
            return $over;
        }
        if ($waits === []) {
            $this->waiter->wait(null, 0, $until, $cancel, $key);
            return [];
        }
        foreach ($this->ready($waits, $until, $cancel, $key) as $id) {
            ($this->running[$id] ?? null)?->goOn();
        }
        return $this->over();
    }

    /**
     * @param non-empty-array<int, StreamWait> $waits
     *
     * @return list<int> which of them may go on
     */
    private function ready(array $waits, float $until, ?CancelHandle $cancel, object $key): array
    {
        $first = min($until, ...array_map(static fn(StreamWait $wait): float => $wait->until, array_values($waits)));
        if ($this->waiter instanceof SeveralStreams) {
            $ready = $this->waiter->waitForAny($waits, $first, $cancel);
        } else {
            $ready = StreamWait::select($waits, 0.0) ?? [];
            if ($ready === []) {
                $this->waiter->wait(null, 0, min($first, $this->waiter->now() + StreamWait::SLICE), $cancel, $key);
                $ready = StreamWait::select($waits, 0.0) ?? [];
            }
        }
        $now = $this->waiter->now();
        $late = array_keys(array_filter($waits, static fn(StreamWait $wait): bool => $wait->until <= $now));
        return array_values(array_unique([...$ready, ...$late]));
    }

    /** @return list<Opening> */
    private function over(): array
    {
        $over = array_filter($this->running, static fn(Opening $opening): bool => $opening->isOver());
        $this->running = array_diff_key($this->running, $over);
        return array_values($over);
    }
}
