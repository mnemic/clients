<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol\Schema;

/**
 * A foreign key: the target collection's identity, or the name of a pending target, and the remove action.
 */
final readonly class Reference
{
    public function __construct(
        /** The target's `CollectionId` in `[Mnemic].[Collections]`, or 0 for a pending reference. */
        public int $targetId,
        /** The target a pending reference names, or null. */
        public ?string $pendingTarget,
        /** `''` for the default action, `Restrict`, `Cascade` or `SetNull`. */
        public string $removeAction,
    ) {}
}
