<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol\Schema;

/**
 * A subtype of a polymorphic value: its discriminator value and its extension fields.
 */
final readonly class Subtype
{
    /**
     * @param list<Field> $fields the extension fields, which lay out the extension document of each envelope
     */
    public function __construct(
        public string $value,
        public array $fields,
        /** The subtype's extension version, in a collection's polymorphic mapping only; informative. */
        public ?int $extensionVersion = null,
    ) {}
}
