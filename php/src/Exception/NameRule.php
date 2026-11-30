<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Exception;

/**
 * Why a name cannot be written into MQL text, or why a text is not one bracketed name, by the names the conformance
 * kit's `names.json` gives the rules; `Utf8` and `Unopened` are rules the kit's JSON cannot hold.
 */
enum NameRule: string
{
    /** The empty name, which is no name; or brackets that hold nothing, `[]`, which MQL reads as an element marker. */
    case Empty = 'empty';
    /** A name of white space alone, by Unicode's White_Space set. */
    case WhiteSpace = 'white-space';
    /** A name holding NUL, which no statement text holds. */
    case Nul = 'nul';
    /** A name that is not strict UTF-8, which no statement text carries. */
    case Utf8 = 'utf-8';
    /** A text that does not begin with the `[` of a bracketed name. */
    case Unopened = 'unopened';
    /** A text that ends before the `]` that no other `]` follows. */
    case Unclosed = 'unclosed';
    /** A name that closes before its text ends. */
    case Trailing = 'trailing';
}
