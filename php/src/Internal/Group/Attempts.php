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
 * failed is what the table of `SentAgain` says, at most `Timers::$attempts` times and never past the caller's own time.
 *
 * @internal
 */
final class Attempts
{
    /** The attempt that runs, counted from 1; one of which nothing was written counts as none. */
    public int $number = 1;
    private GroupCall $call;
    private ?Member $member = null;
    private bool $sent = false;
    private bool $used = false;
    /** How many attempts in a row nothing was written of. */
    private int $unwritten = 0;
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
        $connection = $this->servers->connection($this->call, $this->acquire, $this->deadline, $this->cancel, !$this->sent);
        $member = $connection->link()->observer();
        \assert($member instanceof Member);
        $this->member = $member;
        if ($this->after !== null && $connection->link()->core->serverGroup() === null) {
            $this->servers->giveBack($connection);
            throw new ValueException('A position to read after belongs to a server group, and this server is of none.');
        }
        return $connection;
    }

    /** What the read is declared with on the server it goes to, or null for work that is sent like a write. */
    public function bounds(): ?ReadBounds
    {
        return $this->servers->note(fn(GroupRules $rules): ?ReadBounds => $rules->bounds($this->call));
    }

    /**
     * What follows an attempt that ended so, whose connection was given back. `Again`, `Uncounted` and `OnWritable` are
     * answered once the pause before the next attempt is over, and `Fail` instead of them when there is no next.
     */
    public function after(AttemptEnd $end): Next
    {
        $next = SentAgain::after($this->work, $end);
        $this->sent = $this->sent || $end->kind !== EndKind::NotWritten;
        if (!\in_array($next, [Next::Again, Next::Uncounted, Next::OnWritable], true)) {
            return $next;
        }
        return $this->goOn($end, $next === Next::Uncounted, $next === Next::OnWritable) ? $next : Next::Fail;
    }

    /** Has the next attempt begin after its pause; false when there is none. */
    public function goOn(AttemptEnd $end, bool $uncounted = false, bool $onWritable = false): bool
    {
        if (!$uncounted && $this->number >= ($this->retry->maxAttempts ?? $this->servers->settings->timers->attempts)) {
            return false;
        }
        $failedOn = $this->call->failedOn;
        if ($this->member !== null && SentAgain::failedOn($end) && !\in_array($this->member->server, $failedOn, true)) {
            $failedOn[] = $this->member->server;
        }
        // What nobody counts shares the time to choose a server with what follows it.
        $within = $uncounted ? $this->servers->choosesUntil($this->call) : \INF;
        $this->call = $this->newCall($failedOn, $uncounted ? $this->call : null);
        $this->call->writableDecides = $this->call->writableDecides || $onWritable;
        $pause = $this->servers->note(fn(GroupRules $rules): int => $rules->pauseMs($this->call, $this->number, Servers::unit()));
        $seconds = $pause === 0 || $this->retry === null ? $pause / 1000 : $this->retry->delay($this->number);
        if (!$uncounted) {
            $this->number++;
            $this->unwritten = 0;
        } else {
            // Its connection had ended. When the next one has, too, the server may end every one as it begins.
            $this->unwritten++;
            $seconds = $this->unwritten === 1 ? 0.0 : ($this->retry ?? new RetryPolicy())->delay($this->unwritten - 1);
        }
        $this->used = false;
        return $this->pause(max(0.0, min($seconds, $within - $this->waiter->now())));
    }

    /** Wait, unless the caller's time ends before; false when it did, or the caller cancelled. */
    public function pause(float $seconds): bool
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

    /** @param list<KnownServer> $failedOn */
    private function newCall(array $failedOn = [], ?GroupCall $goesOnFrom = null): GroupCall
    {
        return new GroupCall($this->reads, $this->stalenessMs, $this->servers->database(), $this->after, $failedOn, $goesOnFrom, [Servers::unit(), Servers::unit()]);
    }
}
