<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

use Mnemic\Protocol\GroupServer;
use Mnemic\Protocol\ServerGroup;
use Mnemic\ServerState;
use Mnemic\Uuid;

/**
 * What the rules hold true of a client's servers, and what follows from it at any moment. The rules alone change it.
 *
 * @internal
 */
final class Knowledge
{
    /** @var list<KnownServer> in the order the client learned of them */
    public array $servers = [];
    /** The client's group: the option's, or the first one a server told of. */
    public ?Uuid $group;
    /** @var list<GroupServer> the server list the client follows */
    public array $list = [];
    /** The version of that list, or null before the first. */
    public ?string $revision = null;
    /** The highest epoch of any report the client accepted. */
    public int $epoch = 0;
    /** Whether a server told of the client's group. */
    public bool $following = false;
    /** The server that takes writes, as far as the client believes one. */
    public ?KnownServer $writable = null;

    public function __construct(
        public readonly GroupSettings $settings,
    ) {
        $this->group = $settings->group;
    }

    public function state(): GroupState
    {
        if ($this->settings->direct) {
            return GroupState::Single;
        }
        foreach ($this->servers as $server) {
            foreach ($server->addresses as $address) {
                if ($address->answersForAnother) {
                    return GroupState::Split;
                }
            }
        }
        if ($this->following) {
            return GroupState::Following;
        }
        return $this->servers[0]->isUp() ? GroupState::Single : GroupState::Finding;
    }

    /**
     * Whether the client works as with any single server: it stays on its one address, or was given one and no server told
     * of a group yet. Each call then opens that address itself, and nothing runs between calls.
     */
    public function isAlone(): bool
    {
        return $this->settings->direct || (!$this->following && \count($this->settings->given) === 1 && $this->state() !== GroupState::Split);
    }

    public function withId(string $id): ?KnownServer
    {
        foreach ($this->servers as $server) {
            if ($server->id === $id) {
                return $server;
            }
        }
        return null;
    }

    /** What the list the client follows says of a server, by its id. */
    public function listed(KnownServer $server): ?GroupServer
    {
        foreach ($server->id === null ? [] : $this->list as $listed) {
            if ($listed->id === $server->id) {
                return $listed;
            }
        }
        return null;
    }

    /** The server the newest report of the highest epoch names as the one that takes writes. */
    public function named(): ?KnownServer
    {
        $newest = null;
        foreach ($this->servers as $server) {
            if ($server->report?->epoch === $this->epoch && ($newest === null || $server->reportOrder > $newest->reportOrder)) {
                $newest = $server;
            }
        }
        $named = $newest?->report?->writableServer();
        return $named === null ? null : $this->withId($named->id);
    }

    /**
     * The servers whose own newest reports count now.
     *
     * @return list<array{KnownServer, ServerGroup}>
     */
    public function speaking(): array
    {
        $speaking = [];
        foreach ($this->servers as $server) {
            if ($server->isUp() && $server->report !== null) {
                $speaking[] = [$server, $server->report];
            }
        }
        return $speaking;
    }

    /**
     * The epoch the group goes on from once it started again: that of a server that takes writes, below the highest one the
     * client knows, while no server that is up says a higher one than it. One that only reads may be cut off, and one that
     * knows a higher epoch shows that the one that takes writes is, so neither means that anything started again.
     */
    public function epochStartedAgain(): ?int
    {
        $said = null;
        foreach ($this->speaking() as [, $report]) {
            $said = max($said ?? 0, $report->epoch);
        }
        if ($said === null || $said >= $this->epoch) {
            return null;
        }
        foreach ($this->servers as $server) {
            if ($server->claims($said)) {
                return $said;
            }
        }
        return null;
    }

    public function areAllRefused(): bool
    {
        foreach ($this->servers as $server) {
            if ($server->state() !== ServerState::Refused) {
                return false;
            }
        }
        return true;
    }

    /** The server that refused the user, or whose certificate is not trusted, last of all that did. */
    public function latestRefusal(): ?KnownServer
    {
        $latest = null;
        foreach ($this->servers as $server) {
            if ($server->state() === ServerState::Refused && $server->lastFailure?->isRefusal() === true && ($latest === null || $server->lastFailureAt > $latest->lastFailureAt)) {
                $latest = $server;
            }
        }
        return $latest;
    }

    /** Whether a call reads after a position that is none of its group and database, as far as is known. */
    public function isAfterAnother(GroupCall $call): bool
    {
        if ($call->after === null) {
            return false;
        }
        return $this->group === null ? $this->servers[0]->isUp() : !$call->after->isOf($this->group, $call->database);
    }
}
