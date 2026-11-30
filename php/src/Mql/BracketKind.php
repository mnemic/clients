<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Mql;

/**
 * What a `[` of a statement opens, by the names the conformance kit's `names.json` gives them.
 */
enum BracketKind: string
{
    /** A bracketed name. */
    case Name = 'name';
    /** The element marker `[]` of a field path. */
    case Element = 'element';
    /** An array literal. */
    case Array = 'array';
}
