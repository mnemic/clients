<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol\Schema;

use Mnemic\Uuid;

/**
 * Which catalog object a name at `$path` inside an expression's text refers to.
 */
final readonly class ReferenceBinding
{
    public function __construct(
        public string $path,
        public ReferenceBindingKind $kind,
        /** Above 0 for a collection, 0 for every other kind. */
        public int $collectionId,
        /** All zeros for a collection, never all zeros for every other kind. */
        public Uuid $definitionId,
        /** An enum member's canonical value, for an enum member only. */
        public ?string $member,
    ) {}
}
