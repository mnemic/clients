<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support\Models;

use Mnemic\Bytes;
use Mnemic\Model\Field;
use Mnemic\Model\Meta;
use Mnemic\Model\Subtype;
use Mnemic\MqlType;

/** A row of `[Kit].[Vehicles]` whose subtype is `Car`. */
#[Subtype('Car')]
final readonly class Car implements Vehicle
{
    public function __construct(
        #[Field('_type')]
        public string $type,
        #[Field('Id', MqlType::INT32)]
        public int $id,
        public string $label,
        #[Field('Doors', MqlType::INT32, extension: true)]
        public int $doors,
        public Meta $meta,
        public Bytes $envelope,
    ) {}
}
