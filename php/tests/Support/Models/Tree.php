<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support\Models;

use Mnemic\Model\Variants;

/**
 * A polymorphic model of an `OBJECT` value that nests itself: a `Leaf` or a `Branch`, whose children are trees.
 *
 * @phpstan-sealed Leaf|Branch
 */
#[Variants(Leaf::class, Branch::class)]
interface Tree {}
