<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol;

/**
 * What an MqlOk reports.
 */
enum ResultKind: int
{
    /** An affected count, the outcome of a statement that counts the documents it changed; it may be zero. */
    case AffectedCount = 1;
    /** Done, with no count. */
    case Done = 2;
}
