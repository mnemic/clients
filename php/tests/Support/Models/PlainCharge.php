<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support\Models;

use Mnemic\Model\Field;
use Mnemic\Model\Subtype;

/** A charge whose subtype is `plain`, which a row can fill. */
#[Subtype('plain')]
final readonly class PlainCharge implements Charge
{
    public function __construct(
        #[Field('_type')]
        public string $type,
        public string $sku,
    ) {}
}
