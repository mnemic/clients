<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support\Models;

use Mnemic\Model\Variants;

/**
 * A hand-written polymorphic model of an `OBJECT` value: a `Wall` or a `Door`, by its `_type`.
 *
 * @phpstan-sealed Wall|Door
 */
#[Variants(Wall::class, Door::class)]
interface Cell {}
