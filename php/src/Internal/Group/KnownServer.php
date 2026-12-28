<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

use Mnemic\Protocol\ServerGroup;
use Mnemic\ServerAddress;
use Mnemic\ServerState;

/**
 * One server the client knows, by its id, or by its address until a report told its id. The rules alone change it.
 *
 * @internal
 */
final class KnownServer
{
    private const int EARLIER_STARTS = 4;

    /** Its id in the group, or null until a report told it. */
    public ?string $id = null;
    /** @var list<KnownAddress> where it is reached: the given addresses first, then the one the group's list names */
    public array $addresses = [];
    /** The place among them of the one in use. */
    public int $place = 0;
    /** The fingerprint the group's list names for it. */
    public ?string $fingerprint = null;
    private ServerState $state = ServerState::New;
    /** Whether it was up since its idle connections were closed last, so that there may be some. */
    public bool $hasConnections = false;
    /** Whether the client knows it no more. */
    public bool $gone = false;
    /** Its own newest report. */
    public ?ServerGroup $report = null;
    /** The start that told the last report which named it. */
    public ?string $namedBy = null;
    /** What it refused the client for, while it is `Refused`. */
    public ?Failure $refusedFor = null;
    /** The place of that report among all the client accepted. */
    public int $reportOrder = 0;
    /** The place of the report in which it first said that it takes writes in the epoch it says so for. */
    public int $claimOrder = 0;
    public ?float $roundTripMs = null;
    /** How many of its connections are in use. */
    public int $inUse = 0;
    public ?Failure $lastFailure = null;
    public int $lastFailureAt = 0;
    /** The number of the check that runs, or 0. */
    public int $check = 0;
    public ?int $checkBegan = null;
    /** Where that check asks it, or where the last one did. */
    public ?ServerAddress $checkedAt = null;
    public ?int $checkDue = null;
    /** The wait before the check after its last failure, or 0 before the first. */
    public int $step = 0;
    /** When its watch sends the next Ping, or null while it has no watch. */
    public ?int $pingDue = null;
    /** When it answered last. */
    public int $answeredAt = 0;
    /** Without watches: whether it kept a check or a call waiting for longer than the next check waits, and answered nothing since. */
    public bool $silent = false;
    /** Whether connections were opened to it for it to carry on. */
    public bool $carriesOn = false;
    /** @var list<string> the starts that told and that none replaced yet, in the order they were heard of */
    private array $starts = [];
    /** @var list<string> the last starts of it that another replaced, the oldest first: what one of them still tells is old */
    private array $earlierStarts = [];

    public function address(): ServerAddress
    {
        return $this->addresses[$this->place]->address;
    }

    public function become(ServerState $state): void
    {
        $this->state = $state;
        $this->hasConnections = $this->hasConnections || $state === ServerState::Up;
    }

    public function state(): ServerState
    {
        return $this->state;
    }

    public function isUp(): bool
    {
        return $this->state === ServerState::Up;
    }

    public function at(ServerAddress $address): ?KnownAddress
    {
        $key = $address->key();
        foreach ($this->addresses as $known) {
            if ($known->key === $key) {
                return $known;
            }
        }
        return null;
    }

    /** Uses the address `$known`, when it is still one of its own. */
    public function useAddress(KnownAddress $known): void
    {
        $this->place = (int) array_search($known, $this->addresses, true);
    }

    public function hasGivenAddress(): bool
    {
        return array_filter($this->addresses, static fn(KnownAddress $known): bool => $known->given) !== [];
    }

    /** It answered something at `$now`. */
    public function answered(int $now): void
    {
        $this->answeredAt = $now;
        $this->silent = false;
    }

    /** Whether it is up and says itself that it takes writes in `$epoch`. */
    public function claims(int $epoch): bool
    {
        return $this->isUp() && $this->report !== null && $this->report->epoch === $epoch && $this->report->has(ServerGroup::TAKES_WRITES);
    }

    /**
     * Whether a report is newer than its last: a higher number of the same start, or any of another start, unless another
     * replaced that one before.
     */
    public function isNewer(ServerGroup $report): bool
    {
        if ($this->report === null) {
            return true;
        }
        if (\in_array($report->instance, $this->earlierStarts, true)) {
            return false;
        }
        return $report->instance !== $this->report->instance || $report->number > $this->report->number;
    }

    public function keep(ServerGroup $report, int $order): void
    {
        $claimed = $this->report !== null && $this->report->has(ServerGroup::TAKES_WRITES) && $this->report->epoch === $report->epoch;
        if ($report->has(ServerGroup::TAKES_WRITES) && !$claimed) {
            $this->claimOrder = $order;
        }
        $this->reportOrder = $order;
        $this->heardOf($report->instance);
        // A report that names nobody may be another server's, so it replaces no start of this one. One that names it
        // replaces every start heard of before its own. One heard of later may run already, and tell more soon.
        if ($report->writer() !== null) {
            $own = (int) array_search($report->instance, $this->starts, true);
            $this->earlierStarts = \array_slice([...$this->earlierStarts, ...\array_slice($this->starts, 0, $own)], -self::EARLIER_STARTS);
            $this->starts = \array_slice($this->starts, $own);
            $this->namedBy = $report->instance;
        }
        $this->report = $report;
    }

    /** A start of it told something, of whatever group. */
    public function heardOf(string $start): void
    {
        if (!\in_array($start, $this->starts, true)) {
            $this->starts = \array_slice([...$this->starts, $start], -self::EARLIER_STARTS);
        }
    }
}
