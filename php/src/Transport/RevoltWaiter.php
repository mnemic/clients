<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Transport;

use Mnemic\CancelHandle;
use Mnemic\Internal\Background;
use Revolt\EventLoop;

/**
 * The waiter of the Revolt event loop, which AMPHP v3 runs on and ReactPHP reaches through its adapter: a call that
 * waits suspends its fiber, or runs the loop when called outside one, until its stream is ready, so other fibers run
 * meanwhile, on other connections or on the same one, whose statements pipeline. Its timers are unreferenced, so a
 * heartbeat never keeps a loop alive. It needs the `revolt/event-loop` package.
 *
 * PHP 8.3 lets no fiber switch while a destructor runs, a generator's cleanup as a loop left early destroys it
 * included, so a wait there cannot suspend its fiber: it blocks the process instead, and the loop with it, through the
 * waiter given, the select waiter by default, until its stream is ready or its deadline passes, and a wait that only
 * another fiber could end is refused with PHP's `\FiberError`. The client itself waits for nothing there: rows left
 * early or dropped, a transaction dropped open, a lease given back and a subscription's loop left early write what
 * they must and hand the reading of its answer to the loop, through `defer`.
 */
final class RevoltWaiter implements Waiter, Background
{
    /** @var \WeakMap<object, array<int, \Closure(): void>> the wakers of the waits of each key */
    private \WeakMap $waits;
    private int $next = 0;
    private readonly Waiter $blocking;

    /**
     * @param ?Waiter $blocking how a wait blocks where PHP lets no fiber switch; the select waiter by default
     */
    public function __construct(?Waiter $blocking = null)
    {
        $this->waits = new \WeakMap();
        $this->blocking = $blocking ?? new SelectWaiter();
    }

    public function now(): float
    {
        return hrtime(true) / 1e9;
    }

    public function wait(mixed $stream, int $events, ?float $deadline, ?CancelHandle $cancel = null, ?object $key = null): int
    {
        if ($cancel?->isCancelled() === true) {
            return 0;
        }
        try {
            return $this->suspend($stream, $events, $deadline, $cancel, $key);
        } catch (\FiberError $blocked) {
            // A destructor on PHP 8.3, where no fiber may switch: what a stream or a deadline ends blocks instead, and
            // what only another fiber could end is refused.
            if ($key !== null && (!\is_resource($stream) || $events === 0)) {
                throw $blocked;
            }
            return $this->blocking->wait($stream, $events, $deadline, $cancel);
        }
    }

    public function notify(object $key): void
    {
        $wakers = $this->waits[$key] ?? [];
        $this->waits[$key] = [];
        foreach ($wakers as $wake) {
            $wake();
        }
    }

    public function isConcurrent(): bool
    {
        return true;
    }

    public function repeat(float $interval, \Closure $tick): string
    {
        return EventLoop::unreference(EventLoop::repeat($interval, static function () use ($tick): void {
            $tick();
        }));
    }

    public function cancelRepeat(string $id): void
    {
        EventLoop::cancel($id);
    }

    public function defer(\Closure $task): bool
    {
        EventLoop::queue($task);
        return true;
    }

    /** @internal */
    public function delay(float $seconds, \Closure $task): string
    {
        return EventLoop::unreference(EventLoop::delay(max(0.0, $seconds), static function () use ($task): void {
            $task();
        }));
    }

    /** @internal */
    public function readable(mixed $stream, \Closure $task): string
    {
        return EventLoop::unreference(EventLoop::onReadable($stream, static function () use ($task): void {
            $task();
        }));
    }

    /** @internal */
    public function cancel(string $id): void
    {
        EventLoop::cancel($id);
    }

    /**
     * @param resource|null $stream
     */
    private function suspend(mixed $stream, int $events, ?float $deadline, ?CancelHandle $cancel, ?object $key): int
    {
        $suspension = EventLoop::getSuspension();
        $settled = false;
        $resume = static function (int $ready) use (&$settled, $suspension): void {
            if (!$settled) {
                $settled = true;
                $suspension->resume($ready);
            }
        };
        $callbacks = [];
        if (\is_resource($stream) && ($events & self::READ) !== 0) {
            $callbacks[] = EventLoop::onReadable($stream, static fn() => $resume(self::READ));
        }
        if (\is_resource($stream) && ($events & self::WRITE) !== 0) {
            $callbacks[] = EventLoop::onWritable($stream, static fn() => $resume(self::WRITE));
        }
        if ($deadline !== null) {
            $callbacks[] = EventLoop::delay(max(0.0, $deadline - $this->now()), static fn() => $resume(0));
        }
        $listener = $cancel?->subscribe(static fn() => $resume(0));
        $waker = null;
        if ($key !== null) {
            $waker = $this->next++;
            $wakers = $this->waits[$key] ?? [];
            $wakers[$waker] = static fn() => $resume(0);
            $this->waits[$key] = $wakers;
        }
        try {
            $ready = $suspension->suspend();
            return \is_int($ready) ? $ready : 0;
        } finally {
            foreach ($callbacks as $callback) {
                EventLoop::cancel($callback);
            }
            if ($listener !== null) {
                $cancel?->unsubscribe($listener);
            }
            if ($key !== null && $waker !== null && isset($this->waits[$key])) {
                $wakers = $this->waits[$key];
                unset($wakers[$waker]);
                $this->waits[$key] = $wakers;
            }
        }
    }
}
