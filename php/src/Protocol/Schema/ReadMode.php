<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol\Schema;

/**
 * How a read of a statement read its collection.
 */
enum ReadMode: int
{
    case Current = 0;
    case AsOf = 1;
    case Range = 2;
    case LastPer = 3;
    case PerRow = 4;
    case Unknown = 5;
}
