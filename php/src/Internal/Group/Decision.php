<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

use Mnemic\ServerAddress;

/**
 * One thing to do, as the rules decided it.
 *
 * @internal
 */
final readonly class Decision
{
    public function __construct(
        public Action $action,
        public ?KnownServer $server = null,
        /** Where the server was reached at that moment. */
        public ?ServerAddress $address = null,
        /** The number of the check that begins. */
        public int $check = 0,
        public ?GroupCall $call = null,
    ) {}
}
