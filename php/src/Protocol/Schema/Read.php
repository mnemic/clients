<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol\Schema;

/**
 * One read of a statement: its mode, the collection read, its instants and where its version bounds lie in the rows.
 */
final readonly class Read
{
    /**
     * @param list<int> $validFrom the path of ordinals to the read's `Meta.ValidFrom` in each row, empty when absent
     * @param list<int> $validTo   the path to its `Meta.ValidTo`, empty when absent
     */
    public function __construct(
        public ReadMode $mode,
        /** The stored collection read, or 0 for a relation that is no stored collection. */
        public int $collectionId,
        /** The UTC ticks of an AsOf read. */
        public ?int $at,
        /** The UTC ticks a Range or LastPer read starts at. */
        public ?int $from,
        /** The UTC ticks a Range or LastPer read ends at. */
        public ?int $to,
        public array $validFrom,
        public array $validTo,
    ) {}
}
