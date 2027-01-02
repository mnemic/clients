<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol;

/**
 * The protocol's text rules, by the client's own tables rather than the runtime's: strict UTF-8, what a page calls
 * blank, and how names compare without regard to case.
 */
final class Text
{
    /**
     * Unicode's White_Space set, exactly, which differs from PCRE's `\s` and from `ctype_space`: U+0009 to U+000D,
     * U+0020, U+0085, U+00A0, U+1680, U+2000 to U+200A, U+2028, U+2029, U+202F, U+205F and U+3000, and nothing else.
     */
    private const string BLANK = '/\A[\x{09}-\x{0D}\x{20}\x{85}\x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}]*\z/u';

    /** A character of the same set, or a control character, U+0000 to U+001F and U+007F to U+009F. */
    private const string SPACE_OR_CONTROL = '/[\\x{00}-\\x{20}\\x{7F}-\\x{A0}\\x{1680}\\x{2000}-\\x{200A}\\x{2028}\\x{2029}\\x{202F}\\x{205F}\\x{3000}]/u';

    private function __construct() {}

    /**
     * Whether bytes are strict UTF-8: no invalid sequence, overlong form, encoded surrogate, code point above
     * U+10FFFF or sequence cut short. A leading U+FEFF is an ordinary character.
     */
    public static function isUtf8(string $text): bool
    {
        return preg_match('//u', $text) === 1;
    }

    /**
     * Whether strict UTF-8 text is empty or holds only white space, by Unicode's White_Space set and nothing else, as
     * the protocol pages mean by blank.
     */
    public static function isBlank(string $text): bool
    {
        return preg_match(self::BLANK, $text) === 1;
    }

    /** Whether strict UTF-8 text holds white space or a control character, which no host name does. */
    public static function holdsSpaceOrControl(string $text): bool
    {
        return preg_match(self::SPACE_OR_CONTROL, $text) === 1;
    }

    /**
     * Strict UTF-8 text with each code point replaced by its simple uppercase mapping of Unicode 16.0, kept where it
     * has none, U+0131 and U+017F always kept: the comparison of names "without regard to case". The mappings are the
     * repository's table, never PHP's, so the answer is the same on every runtime.
     */
    public static function foldName(string $name): string
    {
        if (preg_match('/[\x80-\xFF]/', $name) !== 1) {
            return strtoupper($name);
        }
        return strtr($name, NameCaseTable::UPPER);
    }

    /** Whether two names are the same without regard to case, as the result-schema page compares them. */
    public static function sameName(string $left, string $right): bool
    {
        return $left === $right || self::foldName($left) === self::foldName($right);
    }
}
