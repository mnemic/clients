<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

/**
 * What a pool runs for its application, as far as sending it again is concerned.
 *
 * @internal
 */
enum Work: string
{
    /** A statement by itself that is not declared a read, or a batch: one request that commits by itself. */
    case Statement = 'statement';
    case DeclaredRead = 'declaredRead';
    /** A transaction the client begins and commits around the application's function. */
    case Transaction = 'transaction';
    /** What runs where the application holds on to it: on a lease, in a transaction begun by hand, on a single connection. */
    case Pinned = 'pinned';
}
