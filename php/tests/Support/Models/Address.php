<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support\Models;

use Mnemic\Model\Field;

/** A hand-written model of an `OBJECT` value. */
final readonly class Address
{
    public function __construct(
        #[Field('City')]
        public string $city,
        #[Field('PostalCode')]
        public ?string $postalCode,
    ) {}
}
