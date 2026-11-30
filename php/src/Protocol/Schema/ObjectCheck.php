<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol\Schema;

/**
 * A `CHECK` an `OBJECT` carries from its named type; an empty name is an anonymous check.
 */
final readonly class ObjectCheck
{
    /**
     * @param list<ReferenceBinding> $bindings
     */
    public function __construct(
        public string $name,
        public string $expression,
        public array $bindings,
    ) {}
}
