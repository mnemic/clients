<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

/**
 * What the client does after it asked what became of a transaction.
 *
 * @internal
 */
enum Settled: string
{
    /** The transaction function returns what its work returned. */
    case Return = 'return';
    /** The work runs again, as after any other attempt whose server changed or went away. */
    case Changed = 'changed';
    /** The client asks again after a pause, until its time for that ends. */
    case Ask = 'ask';
    /** The function fails with the error that says its outcome is unknown. */
    case Unknown = 'unknown';
}
