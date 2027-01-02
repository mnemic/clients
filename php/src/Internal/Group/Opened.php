<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

use Mnemic\ServerAddress;

/**
 * Which connection an event is about: where it was opened, for which server, and what for.
 *
 * @internal
 */
final readonly class Opened
{
    public function __construct(
        public KnownServer $server,
        public ServerAddress $address,
        /** The number of the check that opened it, or 0 for a connection of the pool. */
        public int $check = 0,
        /** Whether it was opened without `ServedHere`, for the server to carry the session on to another. */
        public bool $through = false,
        /** Whether the report is the one of its Connect-Ok, which no start that ended can have written. */
        public bool $fresh = false,
    ) {}
}
