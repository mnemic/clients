<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol\Schema;

/**
 * The reads a statement made, and which of them each column's values came from.
 */
final readonly class ReadSources
{
    /**
     * @param list<Read>      $reads
     * @param list<ReadEntry> $entries
     */
    public function __construct(
        public array $reads,
        public array $entries,
    ) {}
}
