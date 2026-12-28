<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

use Mnemic\ErrorClass;

/**
 * How one attempt ended, with what decides whether its work is sent again.
 *
 * @internal
 */
final readonly class AttemptEnd
{
    public function __construct(
        public EndKind $kind,
        /** The class of the error that answered, or null for one this client does not know. */
        public ?ErrorClass $class = null,
        /** Whether that error said that the commit may have taken effect, or null when it did not say. */
        public ?bool $outcome = null,
        /** Whether the application was handed a row. */
        public bool $rows = false,
        /** Whether the `COMMIT` of the transaction was written. */
        public bool $commitWritten = false,
        /** Whether a server that only reads refused the user. */
        public bool $refusedUser = false,
    ) {}
}
