<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support\Models;

use Mnemic\Model\Field;
use Mnemic\Model\Subtype;
use Mnemic\MqlType;

/** A cell whose subtype is `Door`. */
#[Subtype('Door')]
final readonly class Door implements Cell
{
    public function __construct(
        public string $kind,
        #[Field('_type')]
        public string $type,
        #[Field('Width', MqlType::INT32, extension: true)]
        public int $width,
    ) {}
}
