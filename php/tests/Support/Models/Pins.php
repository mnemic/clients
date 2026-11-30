<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support\Models;

use Mnemic\Decimal;
use Mnemic\Model\Field;
use Mnemic\MqlType;
use Mnemic\PinnedReference;
use Mnemic\Uuid;

/** A hand-written model of the kit's projection of `[Kit].[Orders]`: a reference, a pinned one and an array of them. */
final readonly class Pins
{
    /**
     * @param list<PinnedReference>|null $pins
     */
    public function __construct(
        public Uuid $id,
        #[Field('CustomerId', MqlType::INT64)]
        public ?int $customerId,
        #[Field('Pin', MqlType::INT64, pinned: true)]
        public ?PinnedReference $pin,
        #[Field('Pins', MqlType::INT64, array: 1, pinned: true)]
        public ?array $pins,
        public Decimal $total,
    ) {}
}
