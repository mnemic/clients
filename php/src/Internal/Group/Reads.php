<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

use Mnemic\Exception\ValueException;

/**
 * Which server a read goes to, by the word the URL and the options use for it.
 *
 * @internal
 */
enum Reads: string
{
    /** To the server that takes writes, undeclared, as a write. */
    case Writable = 'writable';
    /** To the server that takes writes, or one that only reads while there is none. */
    case PreferWritable = 'prefer-writable';
    /** To a server that only reads. */
    case ReadOnly = 'read-only';
    /** To a server that only reads, or the one that takes writes while there is none. */
    case PreferReadOnly = 'prefer-read-only';
    /** To any, the fastest to answer. */
    case Nearest = 'nearest';

    /** The value of an option or a call's own `reads`, refused when it is none of the five. */
    public static function of(string $text): self
    {
        return self::tryFrom($text)
            ?? throw new ValueException('The reads of a client are writable, prefer-writable, read-only, prefer-read-only or nearest.');
    }
}
