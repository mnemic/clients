<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal;

/**
 * How far a batch came on its connection, which decides whether a pool of several servers may send it again.
 *
 * @internal
 */
final class BatchProgress
{
    /** Whether its `BEGIN` was written, and with it perhaps statements of its own. */
    public bool $begun = false;
    /** Whether the `COMMIT` that ends it was written. */
    public bool $committed = false;
    /** Whether its `ROLLBACK` was answered with an error, so that the session may still hold the transaction. */
    public bool $mayHold = false;
}
