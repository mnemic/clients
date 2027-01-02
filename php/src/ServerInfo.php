<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

/**
 * What a client knows of one of the servers that hold its data.
 */
final readonly class ServerInfo
{
    public function __construct(
        /** Its id in the server group, or null until it told it. */
        public ?string $id,
        /** Where the client reaches it. */
        public ServerAddress $address,
        public ServerState $state,
        /** Whether it takes writes, as the client believes it. */
        public bool $takesWrites,
        /** The number that rises each time another server takes over, or null until it told it. */
        public ?int $epoch,
        /** Seconds its data may be behind, as it told last, or null when it does not know. */
        public ?float $staleness,
        /** Why it does not take writes, a stable code such as `MAINTENANCE`, or empty. */
        public string $reason,
        /** Seconds a Ping takes there and back, on an event loop, or null while none was measured. */
        public ?float $roundTrip,
        /** What went wrong with it last, or null when nothing did. */
        public ?string $lastFailure,
        /** How many seconds ago that was. */
        public ?float $lastFailureAge,
    ) {}
}
