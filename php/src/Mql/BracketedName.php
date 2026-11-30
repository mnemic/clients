<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Mql;

use Mnemic\Exception\NameException;
use Mnemic\Exception\NameRule;
use Mnemic\Protocol\Text;

/**
 * Names as MQL text writes them: `[`, the name with each `]` doubled, and `]`, as SQL Server writes a bracketed name.
 *
 * Inside the brackets every character stands for itself, `[` and `'` included, except `]`: two in a row stand for one
 * `]` of the name, and the first `]` that no other `]` follows closes it. A name is never empty, never white space
 * alone by Unicode's White_Space set, never holds NUL, and is strict UTF-8.
 */
final class BracketedName
{
    private function __construct() {}

    /**
     * The name as MQL text writes it: `O'Brien` as `[O'Brien]`, `a]b` as `[a]]b]` and `]` as `[]]]`. Only a name MQL
     * reads as no name is refused.
     */
    public static function write(string $name): string
    {
        self::check($name);
        return '[' . str_replace(']', ']]', $name) . ']';
    }

    /** The name a text reads as, when it is exactly one bracketed name; refused otherwise. */
    public static function read(string $text): string
    {
        if (!str_starts_with($text, '[')) {
            throw new NameException(NameRule::Unopened, \sprintf('"%s" does not begin with the [ of a bracketed name.', $text));
        }
        [$name, $end] = self::readAt($text, 0);
        if ($end !== \strlen($text)) {
            throw new NameException(NameRule::Trailing, \sprintf('The name of "%s" closes before the text ends.', $text));
        }
        self::check($name);
        return $name;
    }

    /**
     * A catalog name, `[Namespace].[Name]` or `[Name]`, read into its namespace, empty at the top level, and its name.
     *
     * @return array{string, string}
     */
    public static function readQualified(string $text): array
    {
        if (!str_starts_with($text, '[')) {
            throw new NameException(NameRule::Unopened, \sprintf('"%s" does not begin with the [ of a bracketed name.', $text));
        }
        [$first, $end] = self::readAt($text, 0);
        self::check($first);
        if ($end === \strlen($text)) {
            return ['', $first];
        }
        if (substr($text, $end, 2) !== '.[') {
            throw new NameException(NameRule::Trailing, \sprintf('"%s" is no name of the form [Namespace].[Name] or [Name].', $text));
        }
        [$second, $end] = self::readAt($text, $end + 1);
        self::check($second);
        if ($end !== \strlen($text)) {
            throw new NameException(NameRule::Trailing, \sprintf('"%s" is no name of the form [Namespace].[Name] or [Name].', $text));
        }
        return [$first, $second];
    }

    /** Whether a field, or a result's field, may take the name: one MQL writes that holds none of `.`, `[` and `]`. */
    public static function isFieldName(string $name): bool
    {
        return self::refusal($name) === null && strpbrk($name, '.[]') === false;
    }

    /**
     * Whether a subtype may take the name, as may a relation alias, a common table expression's name and an array
     * element's alias: one MQL writes that holds neither `[` nor `]`.
     */
    public static function isSubtypeName(string $name): bool
    {
        return self::refusal($name) === null && strpbrk($name, '[]') === false;
    }

    /**
     * The name of the bracketed name whose `[` is at byte `$start`, and the byte offset just past its closing `]`.
     *
     * @return array{string, int}
     *
     * @internal
     */
    public static function readAt(string $text, int $start): array
    {
        $name = '';
        $position = $start + 1;
        while (true) {
            $close = strpos($text, ']', $position);
            if ($close === false) {
                throw new NameException(NameRule::Unclosed, \sprintf('The text ends before the ] that closes the name at %d.', $start));
            }
            $name .= substr($text, $position, $close - $position);
            if (($text[$close + 1] ?? '') === ']') {
                $name .= ']';
                $position = $close + 2;
                continue;
            }
            return [$name, $close + 1];
        }
    }

    private static function check(string $name): void
    {
        $refusal = self::refusal($name);
        if ($refusal !== null) {
            throw $refusal;
        }
    }

    /** Why MQL reads `$name` as no name, or null: empty, white space alone, holding NUL, or not strict UTF-8. */
    private static function refusal(string $name): ?NameException
    {
        if ($name === '') {
            return new NameException(NameRule::Empty, 'A name is never empty.');
        }
        if (!Text::isUtf8($name)) {
            return new NameException(NameRule::Utf8, 'A name is strict UTF-8, and this one is not.');
        }
        if (Text::isBlank($name)) {
            return new NameException(NameRule::WhiteSpace, 'A name of white space alone is no name to MQL.');
        }
        if (str_contains($name, "\0")) {
            return new NameException(NameRule::Nul, 'A name never holds NUL, which no statement text holds.');
        }
        return null;
    }
}
