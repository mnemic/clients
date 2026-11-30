<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support\Models;

use Mnemic\Bytes;
use Mnemic\DateOnly;
use Mnemic\DateTime;
use Mnemic\Decimal;
use Mnemic\Model\Field;
use Mnemic\MqlType;
use Mnemic\TimeOnly;
use Mnemic\Uuid;

/**
 * A hand-written model of the kit's every-scalar projection of `[Kit].[Scalars]`: its parameters named as the
 * columns are, but for case, and `#[Field]` only where the parameter's type leaves the MQL type open.
 */
final readonly class Scalars
{
    public function __construct(
        #[Field(type: MqlType::INT32)]
        public int $id,
        #[Field(type: MqlType::INT8)]
        public ?int $i8,
        #[Field(type: MqlType::INT16)]
        public ?int $i16,
        public ?int $i64,
        #[Field(type: MqlType::FLOAT32)]
        public ?float $f32,
        public ?float $f64,
        public ?Decimal $dec,
        public ?bool $flag,
        public ?Uuid $uid,
        public ?DateTime $at,
        public ?DateOnly $day,
        public ?TimeOnly $time,
        public ?string $text,
        public ?Bytes $data,
    ) {}
}
