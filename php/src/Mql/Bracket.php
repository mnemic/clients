<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Mql;

/**
 * What one `[` of a statement opens, and where: byte offsets of the statement's UTF-8 text.
 */
final readonly class Bracket
{
    public function __construct(
        /** The byte offset of the `[`. */
        public int $at,
        /** The byte offset just past the construct's closing `]`, or the text's end when it never closes. */
        public int $end,
        public BracketKind $kind,
    ) {}
}
