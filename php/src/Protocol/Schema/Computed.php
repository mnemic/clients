<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol\Schema;

/**
 * A computed column's expression as MQL text, whether it is stored, and its reference bindings.
 */
final readonly class Computed
{
    /**
     * @param list<ReferenceBinding> $bindings
     */
    public function __construct(
        public string $expression,
        public bool $stored,
        public array $bindings,
    ) {}
}
