<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol\Schema;

/**
 * Which reads the values at `$path` in the rows came from.
 */
final readonly class ReadEntry
{
    /**
     * @param non-empty-list<int> $path  the ordinals of the place in the rows, the first one a top-level field
     * @param non-empty-list<int> $reads the indices of the reads, in strictly ascending order
     */
    public function __construct(
        public array $path,
        public ReadEntryKind $kind,
        public array $reads,
    ) {}
}
