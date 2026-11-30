<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support\Models;

use Mnemic\Model\Field;
use Mnemic\MqlType;

/** The in-process engine's rows of `[Id] INT32`. */
final readonly class Ids
{
    public function __construct(
        #[Field('Id', MqlType::INT32)]
        public int $id,
    ) {}
}
