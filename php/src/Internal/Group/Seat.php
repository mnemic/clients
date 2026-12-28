<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

use Mnemic\CancelHandle;
use Mnemic\ServerAddress;

/**
 * A call that has no connection yet, as the pool sees it: where it is trying to get one, and what gives that up when the
 * call is to go elsewhere. A waiter wakes the call through it.
 *
 * @internal
 */
final class Seat
{
    /** Gives up what the call waits for at the server it was given, or null while it waits for a server. */
    public ?CancelHandle $giveUp = null;
    /** Why the last connection opened for the call did not come about. */
    public ?\Throwable $failure = null;
    private ?KnownServer $server = null;
    private ?ServerAddress $address = null;
    private bool $through = false;

    public function __construct(
        public readonly GroupCall $call,
    ) {}

    /** The call tries the server it was given. */
    public function aim(): CancelHandle
    {
        $this->server = $this->call->server;
        $this->address = $this->call->address;
        $this->through = $this->call->through;
        return $this->giveUp = new CancelHandle();
    }

    /** The rules gave the call an answer: what it tries is given up unless that is where it is still to go. */
    public function answered(): void
    {
        if ($this->call->server !== $this->server || $this->call->address !== $this->address || $this->call->through !== $this->through) {
            $this->giveUp?->cancel();
        }
    }
}
