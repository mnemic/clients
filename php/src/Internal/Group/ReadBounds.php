<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

/**
 * What a declared read is sent with: how old its data may be, 0 for current data, and the position it must have reached,
 * -1 for none.
 *
 * @internal
 */
final readonly class ReadBounds
{
    public function __construct(
        public int $maxStalenessMs = 0,
        public int $minPosition = -1,
    ) {}
}
