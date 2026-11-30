<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol\Schema;

/**
 * What catalog object a name inside a computed expression or a check refers to.
 */
enum ReferenceBindingKind: int
{
    case Collection = 1;
    case Enum = 2;
    case NamedType = 3;
    case View = 4;
    case MaterializedView = 5;
    case EnumMember = 6;
}
