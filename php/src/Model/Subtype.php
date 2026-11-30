<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Model;

/**
 * The subtype a class of a polymorphic collection's rows, or of a polymorphic `OBJECT`'s values, holds: its name as
 * the schema declares it, and the discriminator field that names it, `_type` as MQL names every discriminator. A row
 * or value decoded into the class must be of this subtype.
 */
#[\Attribute(\Attribute::TARGET_CLASS)]
final readonly class Subtype
{
    public function __construct(
        public string $name,
        public string $discriminator = '_type',
    ) {}
}
