<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support\Models;

use Mnemic\Model\Field;
use Mnemic\Model\Subtype;

/** A tree whose subtype is `leaf`. */
#[Subtype('leaf')]
final readonly class Leaf implements Tree
{
    public function __construct(
        #[Field('_type')]
        public string $type,
        public string $label,
    ) {}
}
