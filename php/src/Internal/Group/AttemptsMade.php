<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

/**
 * What the attempts of a call's work came to that ended before it: how many count, and the time and the pause the next one
 * goes on with. Work that never failed has none.
 *
 * @internal
 */
final readonly class AttemptsMade
{
    public function __construct(
        /** How many ended in a conflict or for a lack of resources, the only ones whose number is bounded. */
        public int $counted = 0,
        /** How many in a row ended since their server changed or went away. One that counts ends the row. */
        public int $changed = 0,
        /** When the time that row has is over, or null outside of one. */
        public ?int $until = null,
        /** How many in a row, the last among them, wrote nothing. */
        public int $unwritten = 0,
        /** The end of the time to choose a server that the next one shares with one that wrote nothing, or null for its own. */
        public ?int $deadline = null,
        /** Whether that time started again already. */
        public bool $moved = false,
        /** Until when no server the work failed on is asked, or null for no pause, or for one that holds for every server. */
        public ?int $pausedUntil = null,
    ) {}
}
