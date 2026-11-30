<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support\Models;

use Mnemic\Model\Field;
use Mnemic\MqlType;

/** A hand-written model of the kit's projection of `[Kit].[Grids]`: an array of arrays of polymorphic objects. */
final readonly class Grid
{
    /**
     * @param list<list<Cell>>|null $cells
     */
    public function __construct(
        #[Field('Id', MqlType::INT32)]
        public int $id,
        #[Field('Cells', of: Cell::class, array: 2)]
        public ?array $cells,
    ) {}
}
