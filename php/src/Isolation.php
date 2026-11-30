<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

/**
 * A transaction's isolation, as `BEGIN TRANSACTION ISOLATION …` names it; a transaction given none runs under the
 * server's default, snapshot.
 */
enum Isolation: string
{
    case Snapshot = 'SNAPSHOT';
    /** Serializable, whose `COMMIT` can also fail with a `Conflict` that a retry cures. */
    case Serializable = 'SERIALIZABLE';

    /** The statement that begins a transaction in an isolation, or in the server's default without one. */
    public static function beginText(?self $isolation): string
    {
        return $isolation === null ? 'BEGIN TRANSACTION' : 'BEGIN TRANSACTION ISOLATION ' . $isolation->value;
    }
}
