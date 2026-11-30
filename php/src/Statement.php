<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

/**
 * One MQL statement and its named parameters: the text names each value as `@name` and the parameters give them, so
 * a value reaches the server only as a parameter, never as text. `of` takes text written by hand, sent as written;
 * `builder` composes text, names and values.
 */
final readonly class Statement
{
    /**
     * @param array<array-key, mixed> $parameters each name without its `@`, and its value
     */
    public function __construct(
        public string $text,
        public array $parameters = [],
    ) {}

    /**
     * A statement sent as written, with its `@name` parameters.
     *
     * @param array<array-key, mixed> $parameters
     */
    public static function of(string $text, array $parameters = []): self
    {
        return new self($text, $parameters);
    }

    /** A builder of a statement from MQL text, bracketed names and values bound as parameters. */
    public static function builder(): StatementBuilder
    {
        return new StatementBuilder();
    }
}
