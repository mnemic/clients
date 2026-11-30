<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support\Models;

use Mnemic\Model\Field;
use Mnemic\Model\Subtype;

/** A tree whose subtype is `branch`: its children are trees, and its `first` a branch, so it nests itself twice over. */
#[Subtype('branch')]
final readonly class Branch implements Tree
{
    /**
     * @param list<Tree> $children
     */
    public function __construct(
        #[Field('_type')]
        public string $type,
        #[Field(of: Tree::class, array: 1)]
        public array $children,
        public ?Branch $first,
    ) {}
}
