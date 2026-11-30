<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol\Schema;

/**
 * The mapping of a polymorphic collection's rows: the discriminator field and the subtypes.
 */
final readonly class PolymorphicMapping
{
    /**
     * @param list<Subtype> $subtypes
     */
    public function __construct(
        public string $discriminator,
        public array $subtypes,
    ) {}
}
