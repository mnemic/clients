<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Mql;

use Mnemic\Exception\NameException;

/**
 * MQL's lexical rules that a client follows without parsing a statement: what each `[` opens, the places no token
 * begins inside, the parameters a text names, and the word a statement begins with. It is the client's one reader of
 * MQL text: what ends a string, a name and a comment, a `--` comment at CR or LF and a `/* *\/` comment at the `*\/`
 * that closes its outermost level, is decided here alone.
 *
 * Every rule is of ASCII characters, so the scanner reads UTF-8 text byte by byte and reports byte offsets; any other
 * character, any other white space included, is a token of its own.
 */
final class Scanner
{
    /** The white space MQL skips between tokens, U+0020 and U+0009 to U+000D; no other white space separates tokens. */
    public const string SKIPPED = " \t\n\x0B\x0C\r";

    private const string LETTERS = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz';
    private const string WORD = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_';

    /** The words a value begins with, which after `:` make a `[` an array. */
    private const array VALUE_WORDS = ['TRUE', 'FALSE', 'NULL', 'DEFAULT', 'NOW', 'PIN', 'VECTOR', 'SUBTYPE'];
    private const array ARRAY_AFTER = ['DEFAULT', 'VECTOR'];
    private const array ARRAY_EDITS = ['APPEND', 'INSERT', 'REPLACE'];

    /** @var list<array{int, int, BracketKind}> each `[`'s offset, the offset past its construct, and what it opens */
    private array $brackets = [];
    /** @var list<Region> */
    private array $regions = [];
    /** @var list<array{int, string}> */
    private array $parameters = [];
    /** @var list<int> the constructs open at a point: the index of an array's bracket, or -1 for a parenthesis */
    private array $open = [];
    /** The previous token: `(`, `,`, `:`, the `[` of an array, an ASCII word in capitals, or '' for any other. */
    private string $previous = '';
    /** The token before the previous one. */
    private string $before = '';
    private ?string $unclosed = null;
    private int $position = 0;
    private readonly int $length;

    private function __construct(
        private readonly string $text,
    ) {
        $this->length = \strlen($text);
    }

    /**
     * What each `[` of a statement outside its strings, comments and names opens, in order; see `scan`.
     *
     * @return list<Bracket>
     */
    public static function brackets(string $text): array
    {
        return self::scan($text)->brackets;
    }

    /**
     * Read `$text` by MQL's lexical rules: its strings, comments, names and parameters, and what each `[` opens.
     *
     * At each `[` the first of the syntax page's rules that holds decides, white space and comments being no tokens:
     * inside an array right after its `[` or one of its commas, an array; after `DEFAULT` or `VECTOR`, an array; after
     * `APPEND`, `INSERT` or `REPLACE` that follows `(` or a comma, an array; after `:`, an array when the text after the
     * `[` begins as a value does, otherwise a name; anywhere else `[]` that no other `]` follows is an element marker,
     * and every other `[` opens a name. An array's elements are ordinary tokens, read by the same rules, and a `]`
     * outside a name closes the innermost array. Text MQL refuses is read on as far as it goes; the server refuses it.
     */
    public static function scan(string $text): Scan
    {
        $scanner = new self($text);
        while ($scanner->position < $scanner->length && $scanner->unclosed === null) {
            $scanner->step();
        }
        $found = [];
        foreach ($scanner->brackets as [$at, $end, $kind]) {
            $found[] = new Bracket($at, $end, $kind);
        }
        return new Scan($found, $scanner->regions, $scanner->parameters, $scanner->unclosed);
    }

    /** Read the token, the white space or the place that begins at the current position. */
    private function step(): void
    {
        $character = $this->text[$this->position];
        $next = $this->text[$this->position + 1] ?? '';
        if (str_contains(self::SKIPPED, $character)) {
            $this->position++;
        } elseif ($character === "'") {
            $this->place(self::stringEnd($this->text, $this->position), Region::STRING, true);
        } elseif ($character === '-' && $next === '-') {
            $this->place(self::lineEnd($this->text, $this->position), Region::COMMENT, false);
        } elseif ($character === '/' && $next === '*') {
            $this->place(self::blockCommentEnd($this->text, $this->position), Region::COMMENT, false);
        } elseif ($character === '[') {
            $this->bracket();
        } elseif ($character === ']') {
            $this->close();
        } elseif ($character === '(') {
            $this->open[] = -1;
            $this->advance('(', 1);
        } elseif ($character === ')') {
            if ($this->open !== [] && $this->open[\count($this->open) - 1] < 0) {
                array_pop($this->open);
            }
            $this->advance('', 1);
        } elseif ($character === ',' || $character === ':') {
            $this->advance($character, 1);
        } elseif ($character === '@' || self::isWord($character)) {
            $this->word($character === '@');
        } else {
            $this->advance('', 1);
        }
    }

    /** Move past `$width` bytes of a token of the kind `$kind`, which becomes the previous token. */
    private function advance(string $kind, int $width): void
    {
        $this->before = $this->previous;
        $this->previous = $kind;
        $this->position += $width;
    }

    /**
     * Record a quoted string or a comment that ends at `$end`, or runs to the text's end when `$end` is -1; a string is
     * a token, a comment is not.
     */
    private function place(int $end, string $place, bool $isToken): void
    {
        if ($end < 0) {
            $this->regions[] = new Region($this->position, $this->length, $place);
            $this->unclosed = $place;
            return;
        }
        $this->regions[] = new Region($this->position, $end, $place);
        if ($isToken) {
            $this->before = $this->previous;
            $this->previous = '';
        }
        $this->position = $end;
    }

    /** Decide what the `[` at the current position opens, by the rules of the syntax page's square brackets. */
    private function bracket(): void
    {
        $position = $this->position;
        $inArray = $this->open !== [] && $this->open[\count($this->open) - 1] >= 0;
        if (($inArray && ($this->previous === '[' || $this->previous === ','))
            || \in_array($this->previous, self::ARRAY_AFTER, true)
            || (\in_array($this->previous, self::ARRAY_EDITS, true) && ($this->before === '(' || $this->before === ','))
            || ($this->previous === ':' && self::beginsAValue($this->text, $position + 1))) {
            $this->open[] = \count($this->brackets);
            $this->brackets[] = [$position, $this->length, BracketKind::Array];
            $this->advance('[', 1);
            return;
        }
        if (($this->text[$position + 1] ?? '') === ']' && ($this->text[$position + 2] ?? '') !== ']') {
            $this->brackets[] = [$position, $position + 2, BracketKind::Element];
            $this->advance('', 2);
            return;
        }
        try {
            $end = BracketedName::readAt($this->text, $position)[1];
        } catch (NameException) {
            $this->brackets[] = [$position, $this->length, BracketKind::Name];
            $this->regions[] = new Region($position, $this->length, Region::NAME);
            $this->unclosed = Region::NAME;
            return;
        }
        $this->brackets[] = [$position, $end, BracketKind::Name];
        $this->regions[] = new Region($position, $end, Region::NAME);
        $this->advance('', $end - $position);
    }

    /** A `]` outside a name closes the innermost array, when an array is the innermost open construct. */
    private function close(): void
    {
        if ($this->open !== [] && $this->open[\count($this->open) - 1] >= 0) {
            $index = array_pop($this->open);
            $this->brackets[$index][1] = $this->position + 1;
        }
        $this->advance('', 1);
    }

    /** A word, a keyword or an identifier, or a parameter: an `@` and the ASCII letters, digits and `_` after it. */
    private function word(bool $parameter): void
    {
        $width = 1 + strspn($this->text, self::WORD, $this->position + 1);
        $word = substr($this->text, $this->position, $width);
        if ($parameter && $width > 1) {
            $this->parameters[] = [$this->position, substr($word, 1)];
        }
        $this->advance($parameter ? '' : strtoupper($word), $width);
    }

    /**
     * The byte offset where a statement's first token starts, past what the lexer passes over before it and nothing
     * else: the white space MQL skips, U+0020 and U+0009 to U+000D alone, `--` line comments, each ending at a CR or
     * an LF, and nested block comments; null when no token follows them, or a block comment never closes. Any other
     * character, any other white space such as U+00A0 included, is a token of its own.
     */
    public static function firstToken(string $text): ?int
    {
        $length = \strlen($text);
        $position = 0;
        while ($position < $length) {
            $position += strspn($text, self::SKIPPED, $position);
            if ($position >= $length) {
                return null;
            }
            $pair = substr($text, $position, 2);
            if ($pair === '--') {
                $position = self::lineEnd($text, $position);
            } elseif ($pair === '/*') {
                $position = self::blockCommentEnd($text, $position);
                if ($position < 0) {
                    return null;
                }
            } else {
                return $position;
            }
        }
        return null;
    }

    /**
     * The word a statement begins with, as written, past the white space MQL skips and comments: an ASCII letter or
     * `_` and the ASCII letters, digits and `_` after it, as the lexer reads a keyword, so `SUBSCRIBED` and
     * `SUBSCRIBE1` are words of their own; null when the first token is no word or the statement holds no token.
     */
    public static function leadingWord(string $text): ?string
    {
        $start = self::firstToken($text);
        if ($start === null || !self::isWordStart($text[$start])) {
            return null;
        }
        return substr($text, $start, 1 + strspn($text, self::WORD, $start + 1));
    }

    /** Whether a byte begins a word: an ASCII letter or `_`. */
    private static function isWordStart(string $character): bool
    {
        return $character === '_' || str_contains(self::LETTERS, $character);
    }

    /** Whether a byte continues a word: an ASCII letter, an ASCII digit or `_`; any other character ends it. */
    private static function isWord(string $character): bool
    {
        return str_contains(self::WORD, $character);
    }

    private static function isDigit(string $character): bool
    {
        return $character !== '' && $character >= '0' && $character <= '9' && \strlen($character) === 1;
    }

    /** Whether the text from `$start`, past the white space MQL skips but no comment, begins as a value does. */
    private static function beginsAValue(string $text, int $start): bool
    {
        $length = \strlen($text);
        $position = $start + strspn($text, self::SKIPPED, $start);
        if ($position >= $length) {
            return false;
        }
        $character = $text[$position];
        $following = $text[$position + 1] ?? '';
        if (str_contains("][('@", $character) || self::isDigit($character)) {
            return true;
        }
        if ($character === '-') {
            return $following === '-' || self::isDigit($following);
        }
        if ($character === '/') {
            return $following === '*';
        }
        $end = $position + strspn($text, self::LETTERS, $position);
        if (!\in_array(strtoupper(substr($text, $position, $end - $position)), self::VALUE_WORDS, true)) {
            return false;
        }
        return $end >= $length || !self::isWord($text[$end]);
    }

    /** The offset just past the `'` that closes the string at `$start`, a doubled `''` standing for one; -1 at none. */
    private static function stringEnd(string $text, int $start): int
    {
        $position = $start + 1;
        while (true) {
            $quote = strpos($text, "'", $position);
            if ($quote === false) {
                return -1;
            }
            if (($text[$quote + 1] ?? '') === "'") {
                $position = $quote + 2;
                continue;
            }
            return $quote + 1;
        }
    }

    /**
     * The offset just past the `*\/` that closes the block comment at `$start`, each `/*` inside it opening one more
     * level, or -1 when the text ends first.
     */
    private static function blockCommentEnd(string $text, int $start): int
    {
        $depth = 1;
        $position = $start + 2;
        $length = \strlen($text);
        while ($position < $length) {
            $pair = substr($text, $position, 2);
            if ($pair === '/*') {
                $depth++;
                $position += 2;
            } elseif ($pair === '*/') {
                $depth--;
                $position += 2;
                if ($depth === 0) {
                    return $position;
                }
            } else {
                $position++;
            }
        }
        return -1;
    }

    /** The offset of the CR or LF that ends the `--` line comment at `$start`, or the text's end. */
    private static function lineEnd(string $text, int $start): int
    {
        return $start + strcspn($text, "\r\n", $start);
    }
}
