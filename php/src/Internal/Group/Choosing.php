<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

use Mnemic\Protocol\ServerGroup;
use Mnemic\ServerState;

/**
 * Which server a call is given, from what is known now. It changes nothing.
 *
 * @internal
 */
final readonly class Choosing
{
    public function __construct(
        private Knowledge $known,
    ) {}

    /**
     * The server a call is to go to, by its `reads`, or null when none fits. One the call already failed on is taken only
     * when no other fits, and not before its pause there is over.
     */
    public function pick(GroupCall $call): ?KnownServer
    {
        foreach ([false, true] as $again) {
            $server = $this->pickAmong($call, $again);
            if ($server !== null) {
                return $server;
            }
        }
        // No server that only reads would serve it, whatever its `reads`.
        $writable = $call->notServedBy === [] ? null : $this->writableOf($this->known->servers);
        return $writable === null || $call->isPausedAt($writable) ? null : $writable;
    }

    /** Whether a server given to a call earlier is still one it may go to. */
    public function fits(GroupCall $call, KnownServer $server): bool
    {
        if ($this->known->isAlone()) {
            return true;
        }
        if ($server->gone) {
            return false;
        }
        if (($this->mayWrite($call) || $call->notServedBy !== []) && $server->claims($this->known->epoch)) {
            $writable = $this->known->writable;
            // Of two that take writes in one epoch, the second serves a call the first refused.
            if ($server === $writable || ($writable !== null && \in_array($writable, $call->failedOn, true))) {
                return true;
            }
        }
        return $this->mayRead($call) && $this->serves($server, $call);
    }

    /**
     * A server that may carry a call on to the one that takes writes, when that one is named and cannot be reached from
     * here, or null when there is none, or no need.
     */
    public function carrier(GroupCall $call): ?KnownServer
    {
        if (!$this->mayWrite($call)) {
            return null;
        }
        $carriers = array_values(array_filter($this->known->servers, fn(KnownServer $server): bool => !\in_array($server, $call->notCarriedBy, true) && !$call->isPausedAt($server) && $this->carriesOn($server)));
        // Those the call already failed on go last, as any other server does.
        $fresh = array_values(array_filter($carriers, static fn(KnownServer $server): bool => !\in_array($server, $call->failedOn, true)));
        return $carriers === [] ? null : $this->draw($fresh === [] ? $carriers : $fresh, $call->draw);
    }

    public function carriesOn(KnownServer $server): bool
    {
        return $this->known->writable === null && $server->isUp() && $server->report?->epoch === $this->known->epoch
            && $this->known->listed($server) !== null
            && \in_array($this->known->named()?->state(), [ServerState::Down, ServerState::Refused], true);
    }

    private function pickAmong(GroupCall $call, bool $again): ?KnownServer
    {
        $candidates = array_values(array_filter($this->known->servers, static fn(KnownServer $server): bool => \in_array($server, $call->failedOn, true) === $again && !$call->isPausedAt($server)));
        $writable = $this->mayWrite($call) ? $this->writableOf($candidates) : null;
        $readers = $this->mayRead($call) ? array_values(array_filter($candidates, fn(KnownServer $server): bool => $this->serves($server, $call))) : [];
        // A read that failed on a server goes on to the one that takes writes, whose answer is final.
        $goesOn = $call->failedOn !== [];
        if ($writable !== null) {
            if ($call->reads === Reads::Nearest && !$goesOn) {
                $readers[] = $writable;
            } elseif ($call->reads !== Reads::PreferReadOnly || $goesOn || $readers === []) {
                return $writable;
            }
        }
        return $readers === [] ? null : $this->draw($readers, $call->draw);
    }

    /**
     * The one of `$candidates` that takes writes: the one the client believes, or another that says so in the same epoch,
     * the one that said so first.
     *
     * @param list<KnownServer> $candidates
     */
    private function writableOf(array $candidates): ?KnownServer
    {
        $first = null;
        foreach ($candidates as $server) {
            if ($server === $this->known->writable) {
                return $server;
            }
            if ($server->claims($this->known->epoch) && ($first === null || $server->claimOrder < $first->claimOrder)) {
                $first = $server;
            }
        }
        return $first;
    }

    /**
     * Of several servers, those within the window of the fastest and those not measured yet; two of them are drawn, and the
     * one with fewer connections in use is taken.
     *
     * @param non-empty-list<KnownServer> $servers
     * @param array{float, float}         $draw
     */
    private function draw(array $servers, array $draw): KnownServer
    {
        $measured = array_filter(array_map(static fn(KnownServer $server): ?float => $server->roundTripMs, $servers), static fn(?float $ms): bool => $ms !== null);
        $slowest = $measured === [] ? \INF : min($measured) + $this->known->settings->timers->latencyWindowMs;
        $near = array_values(array_filter($servers, static fn(KnownServer $server): bool => $server->roundTripMs === null || $server->roundTripMs <= $slowest));
        usort($near, static fn(KnownServer $a, KnownServer $b): int => strcmp((string) $a->id, (string) $b->id));
        $count = \count($near);
        if ($count === 1) {
            return $near[0];
        }
        $first = min((int) ($draw[0] * $count), $count - 1);
        $second = min((int) ($draw[1] * ($count - 1)), $count - 2);
        if ($second >= $first) {
            $second++;
        }
        return $near[$second]->inUse < $near[$first]->inUse ? $near[$second] : $near[$first];
    }

    /** Whether a call may go to the server that takes writes. */
    private function mayWrite(GroupCall $call): bool
    {
        return $call->reads !== Reads::ReadOnly || $call->writableDecides;
    }

    /** Whether a call may go to a server that only reads. */
    private function mayRead(GroupCall $call): bool
    {
        return $call->isDeclared() && !$call->writableDecides;
    }

    /** Whether a server only reads, and can answer a declared read. */
    private function serves(KnownServer $server, GroupCall $call): bool
    {
        $report = $server->report;
        if (!$server->isUp() || $report === null || $report->has(ServerGroup::TAKES_WRITES) || \in_array($server, $call->notServedBy, true)
            || $report->epoch !== $this->known->epoch || $this->known->listed($server) === null) {
            return false;
        }
        if ($call->stalenessMs === null) {
            return $report->has(ServerGroup::CURRENT_READS);
        }
        return $report->has(ServerGroup::STALE_READS) && $report->stalenessMs !== ServerGroup::UNKNOWN_STALENESS
            && $report->stalenessMs <= max($call->stalenessMs, $this->known->settings->timers->staleFloorMs);
    }
}
