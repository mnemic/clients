<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

use Mnemic\Exception\ValueException;

/**
 * A pinned reference: the key of a document and the revision it was written against. The key is an int for an integer
 * key, a string for a `STRING` key, a `Uuid` for a `GUID` key and `Bytes` for a `BYTES` key.
 *
 * No parameter tag carries one; a statement writes `PIN(id, revision)`, whose id and revision may each be a parameter.
 */
final readonly class PinnedReference
{
    public function __construct(
        public int|string|Uuid|Bytes $key,
        /** The revision, 0 or more. */
        public int $revision,
    ) {
        if ($revision < 0) {
            throw new ValueException(\sprintf('A pinned reference has a revision of 0 or more, not %d.', $revision));
        }
    }

    public function equals(self $other): bool
    {
        if ($this->revision !== $other->revision) {
            return false;
        }
        $key = $this->key;
        $otherKey = $other->key;
        if ($key instanceof Uuid) {
            return $otherKey instanceof Uuid && $key->equals($otherKey);
        }
        if ($key instanceof Bytes) {
            return $otherKey instanceof Bytes && $key->equals($otherKey);
        }
        return $key === $otherKey;
    }
}
