<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

use Mnemic\CancelHandle;
use Mnemic\Connection;
use Mnemic\Exception\CancelledException;
use Mnemic\Exception\ValueException;
use Mnemic\RetryPolicy;
use Mnemic\Transport\Waiter;

/**
 * The attempts of one piece of work on a pool's servers: each chooses a server anew, and what is sent again after one that
 * failed is what the table of `SentAgain` says, as often and for as long as `GroupRules::attemptEnded` allows, and never past
 * the caller's own time.
 *
 * @internal
 */
final class Attempts
{
    private ?\Throwable $failure = null;
    private GroupCall $call;
    private bool $sent = false;
    private bool $used = false;
    private readonly ?Position $after;

    /**
     * @param Work   $work    what a pool that follows a server group makes of it; a server alone sends nothing again
     * @param ?float $deadline when the caller's own time ends
     */
    public function __construct(
        private readonly Servers $servers,
        private readonly Waiter $waiter,
        private readonly Work $work,
        private readonly Reads $reads,
        private readonly ?int $stalenessMs,
        ?string $after,
        private readonly float $acquire,
        private readonly ?float $deadline,
        private readonly ?CancelHandle $cancel,
        private readonly ?RetryPolicy $retry = null,
    ) {
        $this->after = $after === null ? null : Position::parse($after);
        $this->call = $this->newCall();
    }

    /** A connection to the server of this attempt, leased to it. */
    public function connection(): Connection
    {
        if ($this->used) {
            $this->call = $this->newCall();
        }
        $this->used = true;
        $connection = $this->servers->connection($this->call, $this->acquire, $this->deadline, $this->cancel, !$this->sent, $this->failure);
        if ($this->after !== null && $connection->link()->core->serverGroup() === null) {
            $this->servers->giveBack($connection);
            throw new ValueException('A position to read after belongs to a server group, and this server is of none.');
        }
        return $connection;
    }

    /** What the last attempt failed with, or null before one did. */
    public function failure(): ?\Throwable
    {
        return $this->failure;
    }

    /** What the read is declared with on the server it goes to, or null for work that is sent like a write. */
    public function bounds(): ?ReadBounds
    {
        return $this->servers->note(fn(GroupRules $rules): ?ReadBounds => $rules->bounds($this->call));
    }

    /**
     * What follows an attempt that ended so, with `$failure`, whose connection was given back. Another attempt is answered once
     * it may begin, and `Fail` in place of one when there is no next.
     */
    public function after(AttemptEnd $end, \Throwable $failure): Next
    {
        $next = SentAgain::after($this->work, $end);
        return !$next->isAnother() || $this->goOn($next, $failure) ? $next : Next::Fail;
    }

    /**
     * Has another attempt begin, as `$next` says; false when there is none. The pause after a conflict holds for every server
     * and is waited out here. After any other end the next attempt asks at once, and waits only while no other server fits.
     */
    public function goOn(Next $next, \Throwable $failure): bool
    {
        $most = $this->retry->maxAttempts ?? $this->servers->settings->timers->attempts;
        $pause = $this->servers->note(fn(GroupRules $rules, int $now): ?int => $rules->attemptEnded($now, $this->call, $next, Servers::unit(), $most));
        if ($pause === null) {
            return false;
        }
        $this->failure = $failure;
        $this->sent = $this->sent || $next !== Next::Uncounted;
        $this->call = $this->newCall($this->call);
        $this->call->writableDecides = $this->call->writableDecides || $next === Next::OnWritable;
        $this->used = false;
        return $this->pause($next === Next::Again ? $this->retry?->delay($this->call->attempts->counted) ?? $pause / 1000 : 0.0);
    }

    /** Wait, unless the caller's time ends before; false when it did, or the caller cancelled. */
    private function pause(float $seconds): bool
    {
        $until = $this->waiter->now() + $seconds;
        if ($this->deadline !== null && $until >= $this->deadline) {
            return false;
        }
        if ($seconds > 0) {
            $this->servers->pause($until, $this->cancel);
        }
        return $this->cancel?->isCancelled() !== true;
    }

    /** @throws CancelledException */
    public function checkNotCancelled(string $message): void
    {
        if ($this->cancel?->isCancelled() === true) {
            throw new CancelledException($message, false);
        }
    }

    private function newCall(?GroupCall $goesOnFrom = null): GroupCall
    {
        return new GroupCall($this->reads, $this->stalenessMs, $this->servers->database(), $this->after, [], $goesOnFrom, [Servers::unit(), Servers::unit()]);
    }
}
