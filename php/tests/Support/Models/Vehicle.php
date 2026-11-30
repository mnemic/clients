<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support\Models;

use Mnemic\Model\Collection;
use Mnemic\Model\Variants;

/**
 * A hand-written polymorphic model of `[Kit].[Vehicles]`'s rows: a `Car` or a `Bike`, by the row's `_type`.
 *
 * @phpstan-sealed Car|Bike
 */
#[Collection('[Kit].[Vehicles]', primaryKey: 'Id', discriminator: '_type')]
#[Variants(Car::class, Bike::class)]
interface Vehicle {}
