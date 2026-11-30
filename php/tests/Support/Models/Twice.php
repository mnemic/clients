<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support\Models;

use Mnemic\Model\Field;

/** A model of an `OBJECT` value no value can fill: its two fields are one name as MQL compares names. */
final readonly class Twice
{
    public function __construct(
        public string $sku,
        #[Field('SKU')]
        public string $code,
    ) {}
}
