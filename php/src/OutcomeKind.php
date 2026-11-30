<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

/**
 * What a statement's answer was: a count of the documents it affected, done without a count, or rows.
 */
enum OutcomeKind
{
    /** An affected count, the outcome of a statement that counts the documents it changed; it may be zero. */
    case Affected;
    /** Done, with no count. */
    case Done;
    /** Rows: a query's, or a statement's whose outcome is rows, such as a write's `RETURNING` or a `LIST`. */
    case Rows;
}
