<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support\Models;

use Mnemic\Model\Field;
use Mnemic\Model\Subtype;

/** A charge whose subtype is `twice`, whose own field `SKU` is the name of `sku`, which every charge has. */
#[Subtype('twice')]
final readonly class TwiceCharge implements Charge
{
    public function __construct(
        #[Field('_type')]
        public string $type,
        public string $sku,
        #[Field('SKU', extension: true)]
        public string $code,
    ) {}
}
