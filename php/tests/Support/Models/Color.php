<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support\Models;

/** A hand-written enum of INT32 values, as `[Kit].[Color]` holds them. */
enum Color: int
{
    case Red = 1;
    case Green = 2;
}
