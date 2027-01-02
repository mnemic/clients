<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

use Mnemic\ServerAddress;
use Mnemic\Uuid;

/**
 * What the application set for the rules.
 *
 * @internal
 */
final readonly class GroupSettings
{
    /**
     * @param non-empty-list<ServerAddress> $given
     */
    public function __construct(
        public array $given,
        public bool $direct = false,
        public ?Uuid $group = null,
        public bool $ownWrites = true,
        /** Whether the application trusts certificates by their fingerprints, so that those a list names are trusted too. */
        public bool $trustsFingerprints = false,
        /** Whether the client has background work, and with it a watch to each server. */
        public bool $watches = true,
        public Timers $timers = new Timers(),
    ) {}
}
