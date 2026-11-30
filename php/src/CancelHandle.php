<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

/**
 * Cancels the requests it is given, from another fiber, a timer or a signal handler: a request not written yet is
 * withdrawn, a written one gets one CancelRequest, and its own answer then decides what the call reports, so a write
 * that completed is reported with its outcome, never as cancelled. A request given a handle already cancelled is
 * never sent.
 */
final class CancelHandle
{
    private bool $cancelled = false;
    /** @var array<int, \Closure(): void> */
    private array $listeners = [];
    private int $next = 0;

    /** Cancel every request given this handle that is still awaiting its answer, and every later one. */
    public function cancel(): void
    {
        if ($this->cancelled) {
            return;
        }
        $this->cancelled = true;
        $listeners = $this->listeners;
        $this->listeners = [];
        foreach ($listeners as $listener) {
            $listener();
        }
    }

    public function isCancelled(): bool
    {
        return $this->cancelled;
    }

    /**
     * Run `$listener` once when the handle is cancelled; the identifier `unsubscribe` takes. A waiter wakes a waiting
     * fiber through it.
     *
     * @internal
     *
     * @param \Closure(): void $listener
     */
    public function subscribe(\Closure $listener): int
    {
        $id = $this->next++;
        $this->listeners[$id] = $listener;
        return $id;
    }

    /** @internal */
    public function unsubscribe(int $id): void
    {
        unset($this->listeners[$id]);
    }
}
