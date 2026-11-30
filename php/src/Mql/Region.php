<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Mql;

/**
 * A place of a statement no token begins inside: a quoted string, a bracketed name or a comment, by byte offsets.
 */
final readonly class Region
{
    public const string STRING = 'quoted string';
    public const string NAME = 'bracketed name';
    public const string COMMENT = 'comment';

    public function __construct(
        /** The byte offset of the place's opening delimiter. */
        public int $start,
        /** The byte offset just past its closing delimiter, or the text's end when it never closes. */
        public int $end,
        /** `Region::STRING`, `Region::NAME` or `Region::COMMENT`. */
        public string $place,
    ) {}
}
