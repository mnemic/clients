<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Mql;

/**
 * A statement's text read by MQL's lexical rules: what each `[` opens, the places no token begins inside, the
 * parameters it names, and the place it ends inside, if any.
 */
final readonly class Scan
{
    /**
     * @param list<Bracket>          $brackets   what each `[` outside a string, a comment and a name opens, in order
     * @param list<Region>           $regions    each quoted string, bracketed name and comment, in order
     * @param list<array{int, string}> $parameters each parameter outside a string, a comment and a name: the byte offset
     *                                         of its `@` and its name, the ASCII letters, digits and `_` after it
     * @param ?string                $unclosed   the place the text ends inside, a quoted string, a bracketed name or
     *                                         a block comment, or null
     */
    public function __construct(
        public array $brackets,
        public array $regions,
        public array $parameters,
        public ?string $unclosed,
    ) {}

    /**
     * The place, a quoted string, a bracketed name or a comment, that byte `$offset` stands inside, past its opening
     * delimiter; null where a token may begin.
     */
    public function placeAt(int $offset): ?string
    {
        foreach ($this->regions as $region) {
            if ($region->start >= $offset) {
                return null;
            }
            if ($offset < $region->end) {
                return $region->place;
            }
        }
        return null;
    }
}
