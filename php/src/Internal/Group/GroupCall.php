<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

use Mnemic\ServerAddress;

/**
 * One attempt of a piece of work that asks for a server, and what the rules gave it.
 *
 * @internal
 */
final class GroupCall
{
    /** The server it is to open or lease a connection to, or null while it waits, or once it was refused. */
    public ?KnownServer $server = null;
    /** Where that server is reached. */
    public ?ServerAddress $address = null;
    /** Whether that server is to carry it on to the one that takes writes. */
    public bool $through = false;
    public ?Refusal $refusal = null;
    /** The server whose own failure the refusal is. */
    public ?KnownServer $refusedBy = null;

    public bool $waits = false;
    public int $deadline = 0;
    /** Whether its time to choose a server started again, which happens once. */
    public bool $moved = false;
    /** Whether the server it was given was to take writes. */
    public bool $toWritable = false;
    /** Whether a server that only reads refused its user, so that the one that takes writes decides. */
    public bool $writableDecides = false;
    /** @var list<KnownServer> the servers that did not carry it on */
    public array $notCarriedBy = [];

    /** @var list<KnownServer> the servers that only read and refused its Connect for good, for a reason of their own */
    public array $notServedBy = [];
    /** The pause after the last Connect a server refused for now, in milliseconds, or 0 while none did. */
    public int $pauseMs = 0;
    /** @var array<int, int> by the object id of a server it failed on, when it may ask that one again */
    public array $pausedOn = [];
    /** The last server that refused its Connect for now. */
    public ?KnownServer $busy = null;
    /** The server the attempt before ran on, or null for a first one. */
    public readonly ?KnownServer $before;
    /** What the attempts before it came to, and once its own ended, what the next one goes on from. */
    public AttemptsMade $attempts;

    /**
     * @param list<KnownServer>   $failedOn the servers the work already failed on
     * @param array{float, float} $draw     the two numbers drawn for it, each from 0 up to 1, 1 not included
     */
    public function __construct(
        public readonly Reads $reads = Reads::Writable,
        public readonly ?int $stalenessMs = null,
        public readonly string $database = '',
        public readonly ?Position $after = null,
        public array $failedOn = [],
        /** The call of the attempt before, whose failed servers, time and pause it goes on with. */
        ?self $goesOnFrom = null,
        public readonly array $draw = [0.0, 0.0],
    ) {
        $this->attempts = $goesOnFrom->attempts ?? new AttemptsMade();
        $this->before = $goesOnFrom?->server;
        if ($goesOnFrom !== null) {
            $this->failedOn = [...$failedOn, ...$goesOnFrom->failedOn];
            $this->writableDecides = $goesOnFrom->writableDecides;
        }
    }

    /** Has it leave this server, on which it failed, alone until then. */
    public function pauseAt(KnownServer $server, int $until): void
    {
        $this->pausedOn[spl_object_id($server)] = $until;
    }

    /** Whether it has to wait before it asks this server, on which it failed, again. */
    public function isPausedAt(KnownServer $server): bool
    {
        return isset($this->pausedOn[spl_object_id($server)]);
    }

    /** Whether it is a declared read, which may go to another server than the one that takes writes. */
    public function isDeclared(): bool
    {
        return $this->reads !== Reads::Writable;
    }
}
