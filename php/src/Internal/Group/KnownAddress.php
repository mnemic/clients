<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

use Mnemic\ServerAddress;

/**
 * One address a server is reached at, and what the last server that answered there told.
 *
 * @internal
 */
final class KnownAddress
{
    public readonly string $key;
    /** Whether a server of the client's group ever answered there. */
    public bool $answeredForGroup = false;
    /** Whether the last answer there was of another group or of none, and no server of the client's group ever answered there. */
    public bool $answersForAnother = false;

    public function __construct(
        public readonly ServerAddress $address,
        /** Whether the application gave it, rather than a report. */
        public readonly bool $given,
    ) {
        $this->key = $address->key();
    }
}
