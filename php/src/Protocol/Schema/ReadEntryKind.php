<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol\Schema;

/**
 * Whether an entry's values passed unchanged from one row of one read, or were computed from rows of several.
 */
enum ReadEntryKind: int
{
    case Row = 0;
    case Computed = 1;
}
