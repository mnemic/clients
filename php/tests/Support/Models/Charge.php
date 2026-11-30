<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support\Models;

use Mnemic\Model\Variants;

/**
 * A polymorphic model no row of one of its subtypes can fill: a `PlainCharge` or a `TwiceCharge`, whose own field is
 * the name of one every subtype has.
 *
 * @phpstan-sealed PlainCharge|TwiceCharge
 */
#[Variants(PlainCharge::class, TwiceCharge::class)]
interface Charge {}
