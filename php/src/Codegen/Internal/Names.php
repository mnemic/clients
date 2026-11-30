<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Codegen\Internal;

use Mnemic\Protocol\NameCaseTable;

/**
 * How a catalog's names become PHP names, and how text is written into a string literal, a doc comment and the header.
 *
 * PHP reads every byte from 0x80 as a letter of an identifier, so every character beyond ASCII is one, as it is
 * written: the generator splits a name into words at the ASCII characters that are no letter or digit and at the
 * characters beyond ASCII that would hide or turn the text an editor shows, and keeps every other character, which no
 * Unicode table of the runtime decides. Case follows Unicode 16.0's simple mappings, the repository's shared tables.
 *
 * @internal
 */
final class Names
{
    /**
     * The characters beyond ASCII that separate words rather than stand in one: the C1 controls, Unicode's White_Space
     * set and its Default_Ignorable_Code_Point set, which hold every character that turns the text's direction or
     * takes no room, the interlinear annotation characters and the noncharacters of the BMP.
     */
    private const string HIDDEN = '/[\x{80}-\x{A0}\x{AD}\x{34F}\x{61C}\x{115F}\x{1160}\x{1680}\x{17B4}\x{17B5}\x{180B}-\x{180F}'
        . '\x{2000}-\x{200F}\x{2028}-\x{202F}\x{205F}-\x{206F}\x{3000}\x{3164}\x{FDD0}-\x{FDEF}\x{FE00}-\x{FE0F}\x{FEFF}'
        . '\x{FFA0}\x{FFF0}-\x{FFFB}\x{FFFE}\x{FFFF}\x{1BCA0}-\x{1BCA3}\x{1D173}-\x{1D17A}\x{E0000}-\x{E0FFF}]/u';

    /**
     * The characters a line of a comment or a string literal cannot hold as themselves and still read as PHP reads
     * it: the controls, U+2028 and U+2029, which editors break lines at, and the characters that turn the text's
     * direction (Bidi_Control).
     */
    private const string UNSAFE = '/[\x{0}-\x{1F}\x{7F}-\x{9F}\x{61C}\x{200E}\x{200F}\x{2028}-\x{202E}\x{2066}-\x{2069}]/u';

    private function __construct() {}

    /**
     * The words of a name: runs of ASCII letters and digits and of the characters beyond ASCII that neither hide nor
     * turn the text, apostrophes dropped, and with `$humps` also split where an upper-case letter follows a
     * lower-case one or a digit, or ends a run of upper-case letters before a lower-case one.
     *
     * @return list<string>
     */
    public static function words(string $name, bool $humps): array
    {
        $characters = self::characters(str_replace(["'", "\u{2019}"], '', $name));
        $words = [];
        $word = [];
        foreach ($characters as $index => $character) {
            if (!self::isWordCharacter($character)) {
                if ($word !== []) {
                    $words[] = implode('', $word);
                    $word = [];
                }
                continue;
            }
            if ($humps && $word !== [] && self::isUpper($character)) {
                $previous = $characters[$index - 1];
                $next = $characters[$index + 1] ?? '';
                if (self::isLower($previous) || self::isDigit($previous) || (self::isUpper($previous) && self::isLower($next))) {
                    $words[] = implode('', $word);
                    $word = [];
                }
            }
            $word[] = $character;
        }
        if ($word !== []) {
            $words[] = implode('', $word);
        }
        return $words;
    }

    /** A class's name: the namespace's words and the name's, each word's first letter upper-cased, `X` before a digit. */
    public static function className(string $namespace, string $name): string
    {
        $joined = '';
        foreach ([$namespace, $name] as $part) {
            foreach (self::words($part, false) as $word) {
                $joined .= self::capitalized($word);
            }
        }
        return self::identifier($joined, 'X', 'Unnamed');
    }

    /** The class of a field's object, or of an array's object elements, of the class `$owner`. */
    public static function nestedClassName(string $owner, string $field): string
    {
        $joined = '';
        foreach (self::words($field, false) as $word) {
            $joined .= self::capitalized($word);
        }
        return $owner . ($joined === '' ? 'Field' : $joined);
    }

    /**
     * A property's name in camel case: the first word lower-cased and each word after it lower-cased and then
     * capitalized, `unit price` becoming `unitPrice` and `_type` becoming `type`, `field` before a digit.
     */
    public static function propertyName(string $name): string
    {
        $words = self::words($name, true);
        $joined = '';
        foreach ($words as $index => $word) {
            $lower = self::lowered($word);
            $joined .= $index === 0 ? $lower : self::capitalized($lower);
        }
        return self::identifier($joined, 'field', 'field');
    }

    /** An enum case's name in Pascal case, as PER Coding Style names cases: `It's refunded` becoming `ItsRefunded`. */
    public static function caseName(string $label): string
    {
        $joined = '';
        foreach (self::words($label, true) as $word) {
            $joined .= self::capitalized($word);
        }
        return self::identifier($joined, 'X', 'Member');
    }

    /** A constant's name: the words of a property's name upper-cased and joined by `_`, `unitPrice` becoming `UNIT_PRICE`. */
    public static function constantName(string $property): string
    {
        $words = array_map(self::uppered(...), self::words($property, true));
        return self::identifier(implode('_', $words), 'FIELD_', 'FIELD');
    }

    /**
     * A PHP string literal of text, which holds no line break, control character or character that turns the text's
     * direction as itself: single-quoted when the text holds none of them, double-quoted with their escapes otherwise.
     */
    public static function literal(string $text): string
    {
        if (preg_match(self::UNSAFE, $text) !== 1) {
            return "'" . strtr($text, ['\\' => '\\\\', "'" => "\\'"]) . "'";
        }
        return '"' . self::escaped($text, ['\\' => '\\\\', '"' => '\\"', '$' => '\\$']) . '"';
    }

    /**
     * Text for a doc comment, as a Markdown code span: as it is when a comment's line can hold it, and as its
     * double-quoted literal otherwise, a `/` after a `*` escaped too, so the span neither ends the comment nor the line.
     */
    public static function doc(string $text): string
    {
        if (preg_match(self::UNSAFE, $text) === 1 || str_contains($text, '*/')) {
            $text = '"' . str_replace('*/', '*\\u{2f}', self::escaped($text, ['\\' => '\\\\', '"' => '\\"', '$' => '\\$'])) . '"';
        }
        $longest = 0;
        preg_match_all('/`+/', $text, $runs);
        foreach ($runs[0] as $run) {
            $longest = max($longest, \strlen($run));
        }
        $fence = str_repeat('`', $longest + 1);
        $padded = $text !== '' && ($text[0] === '`' || str_ends_with($text, '`')
            || ($text[0] === ' ' && str_ends_with($text, ' ') && trim($text, ' ') !== ''));
        return $padded ? $fence . ' ' . $text . ' ' . $fence : $fence . $text . $fence;
    }

    /**
     * Text between the header's single quotes: each `'` and `\` escaped by a `\`, as every client's generator writes
     * the database there, a character a line comment cannot hold as its escape, and the `>` of a `?>`, which would
     * end the PHP code, as `\u{3e}`, so the header stays one comment line.
     */
    public static function quoted(string $text): string
    {
        $escaped = self::escaped($text, ['\\' => '\\\\', "'" => "\\'"]);
        return "'" . str_replace('?>', '?\\u{3e}', $escaped) . "'";
    }

    /** Text for a line comment: a character a line cannot hold as its escape, and the `>` of a `?>` as `\u{3e}`. */
    public static function line(string $text): string
    {
        return str_replace('?>', '?\\u{3e}', self::escaped($text, ['\\' => '\\\\']));
    }

    /** Whether `$name` is a PHP name: a label of ASCII letters, digits, `_` and bytes from 0x80, not begun by a digit. */
    public static function isLabel(string $name): bool
    {
        return preg_match('/\A[A-Za-z_\x80-\xff][A-Za-z0-9_\x80-\xff]*\z/', $name) === 1;
    }

    /**
     * @param array<string, string> $replacements
     */
    private static function escaped(string $text, array $replacements): string
    {
        $replacements += ["\n" => '\\n', "\r" => '\\r', "\t" => '\\t'];
        $out = '';
        foreach (self::characters($text) as $character) {
            if (isset($replacements[$character])) {
                $out .= $replacements[$character];
            } elseif (preg_match(self::UNSAFE, $character) === 1) {
                $out .= '\\u{' . dechex(self::codePoint($character)) . '}';
            } else {
                $out .= $character;
            }
        }
        return $out;
    }

    /**
     * The characters of strict UTF-8 text, each as its bytes.
     *
     * @return list<string>
     */
    private static function characters(string $text): array
    {
        $characters = preg_split('//u', $text, -1, \PREG_SPLIT_NO_EMPTY);
        return $characters === false ? [] : $characters;
    }

    /** The code point of one character's UTF-8 bytes. */
    private static function codePoint(string $character): int
    {
        $first = \ord($character[0]);
        $length = \strlen($character);
        if ($length === 1) {
            return $first;
        }
        $point = $first & (0xFF >> ($length + 1));
        for ($index = 1; $index < $length; $index++) {
            $point = ($point << 6) | (\ord($character[$index]) & 0x3F);
        }
        return $point;
    }

    private static function isWordCharacter(string $character): bool
    {
        if (\strlen($character) === 1) {
            return self::isUpper($character) || self::isLower($character) || self::isDigit($character);
        }
        return preg_match(self::HIDDEN, $character) !== 1;
    }

    private static function isDigit(string $character): bool
    {
        return $character >= '0' && $character <= '9' && \strlen($character) === 1;
    }

    private static function isUpper(string $character): bool
    {
        return \strlen($character) === 1 ? $character >= 'A' && $character <= 'Z' : isset(LowerCaseTable::LOWER[$character]);
    }

    private static function isLower(string $character): bool
    {
        return \strlen($character) === 1 ? $character >= 'a' && $character <= 'z' : isset(NameCaseTable::UPPER[$character]);
    }

    private static function capitalized(string $word): string
    {
        $first = preg_match('/\A./su', $word, $match) === 1 ? $match[0] : '';
        return (NameCaseTable::UPPER[$first] ?? $first) . substr($word, \strlen($first));
    }

    private static function lowered(string $word): string
    {
        return strtr($word, LowerCaseTable::LOWER);
    }

    private static function uppered(string $word): string
    {
        return strtr($word, NameCaseTable::UPPER);
    }

    private static function identifier(string $joined, string $prefix, string $empty): string
    {
        if ($joined === '') {
            return $empty;
        }
        return self::isDigit($joined[0]) ? $prefix . $joined : $joined;
    }
}
