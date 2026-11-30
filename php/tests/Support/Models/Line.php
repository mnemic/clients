<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support\Models;

use Mnemic\Model\Field;
use Mnemic\MqlType;

/** A hand-written model of an array's object elements. */
final readonly class Line
{
    public function __construct(
        public string $sku,
        #[Field('Qty', MqlType::INT32)]
        public int $qty,
    ) {}
}
