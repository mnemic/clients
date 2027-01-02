<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support;

use Mnemic\Internal\Group\Failure;
use Mnemic\Protocol\GroupServer;
use Mnemic\Protocol\ServerGroup;

/**
 * One server of a `GroupWorld`, with what it knows of its group, which may be old or wrong.
 */
final class GroupMachine
{
    public bool $alive = true;
    /** Whether it accepts connections and never answers on one, as a process that was stopped. */
    public bool $silent = false;
    /** The group it is of, or null when it is of none. */
    public ?int $group = 1;
    public ?Failure $refusal = null;
    /** How it answers every Connect, though it works. */
    public ?Failure $declines = null;
    /** Whether it has not read its own list yet, so that it names nobody. */
    public bool $starting = false;
    public int $number = 0;
    public int $epoch = 0;
    public string $revision = '';
    public string $writable = '';
    /** @var list<string> */
    public array $members = [];

    public function __construct(
        public readonly string $id,
        public int $instance,
    ) {}

    /** What it tells of its group now, or null when it is of none. */
    public function tell(): ?ServerGroup
    {
        if ($this->group === null) {
            return null;
        }
        $members = $this->starting ? [] : $this->members;
        $place = static fn(string $id): int => \in_array($id, $members, true) ? (int) array_search($id, $members, true) : ServerGroup::NONE;
        $self = $place($this->id);
        $flags = match (true) {
            $self === ServerGroup::NONE => 0,
            $this->id === $this->writable => ServerGroup::TAKES_WRITES | ServerGroup::CURRENT_READS | ServerGroup::STALE_READS,
            $this->id === 'c' => ServerGroup::STALE_READS,
            default => ServerGroup::CURRENT_READS | ServerGroup::STALE_READS,
        };
        return new ServerGroup(
            GroupTrace::group($this->group),
            pack('J', $this->instance),
            $this->number,
            $this->starting ? 0 : $this->epoch,
            $this->starting ? str_repeat("\0", 16) : $this->revision,
            $flags,
            $this->id === 'd' ? 10_000 : 1_000,
            '',
            $self,
            $place($this->writable),
            array_map(static fn(string $id): GroupServer => new GroupServer($id, $id . '.test', 5150, null), $members),
        );
    }
}
