<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

use Mnemic\Exception\ValueException;
use Mnemic\Mql\BracketedName;
use Mnemic\Mql\BracketKind;
use Mnemic\Mql\Region;
use Mnemic\Mql\Scanner;

/**
 * Writes a statement whose values travel only as parameters, PHP's stand-in for a tagged template: `text` appends MQL
 * as written, `name` a bracketed name, `value` a parameter bound to a value, never its text, and `parameter` a named
 * parameter the text refers to. `build` numbers the values `@p1`, `@p2` and on in the order they were appended,
 * skipping every `@pN` the text itself uses and every parameter bound by name.
 *
 * The builder reads the statement as MQL's lexer does, with each value standing where its parameter will and each
 * `[` opening a name, an element marker or an array by the syntax page's rules: a value may stand wherever MQL takes
 * a parameter, inside an array literal included, never inside a string literal, a bracketed name or a comment, nor
 * touching a name or another value; a name stands only where MQL reads a name, written in parentheses after a `:`
 * where its `[` would open an array; and a statement may not end inside a string, a name or a block comment.
 *
 *     $statement = Statement::builder()
 *         ->text('FROM ')->name('Shop', 'Orders')
 *         ->text(' WHERE [Total] > ')->value($minimum)
 *         ->build();
 */
final class StatementBuilder
{
    /** What a value stands for while the statement is read: a parameter, as the lexer reads every one. */
    private const string PLACEHOLDER = '@p';
    private const int TEXT = 0;
    private const int NAME = 1;
    private const int VALUE = 2;

    /** @var list<array{int, string, mixed}> each part's kind, its text and a value's value */
    private array $parts = [];
    /** @var array<array-key, mixed> */
    private array $named = [];

    /** Append MQL text as written; it is code the application wrote, never a value. */
    public function text(string $mql): self
    {
        $this->parts[] = [self::TEXT, $mql, null];
        return $this;
    }

    /**
     * Append a name, each part written in brackets with each `]` doubled and the parts joined by `.`, such as
     * `[Shop].[Orders]`; a part that is empty, white space alone, holds NUL or is not strict UTF-8 is refused.
     */
    public function name(string ...$parts): self
    {
        if ($parts === []) {
            throw new ValueException('A name has at least one part.');
        }
        $this->parts[] = [self::NAME, implode('.', array_map(BracketedName::write(...), $parts)), null];
        return $this;
    }

    /** Append a value, bound as the next numbered parameter. */
    public function value(mixed $value): self
    {
        $this->parts[] = [self::VALUE, '', $value];
        return $this;
    }

    /** Bind a named parameter the text refers to as `@name`. */
    public function parameter(string $name, mixed $value): self
    {
        if ($name === '' || str_starts_with($name, '@')) {
            throw new ValueException("A parameter's name is not empty and goes without its @.");
        }
        if (\array_key_exists($name, $this->named)) {
            throw new ValueException(\sprintf('The parameter @%s is bound already.', $name));
        }
        $this->named[$name] = $value;
        return $this;
    }

    /** Append another builder's statement, its values still parameters. */
    public function append(self $other): self
    {
        array_push($this->parts, ...$other->parts);
        foreach ($other->named as $name => $value) {
            $this->parameter((string) $name, $value);
        }
        return $this;
    }

    /** The statement, its values numbered and bound. */
    public function build(): Statement
    {
        $wrapped = array_fill(0, \count($this->parts), false);
        while (true) {
            [$text, $spans] = $this->layout(null, $wrapped);
            [$wrap, $used] = $this->check($text, $spans);
            if ($wrap === null) {
                break;
            }
            if ($wrapped[$wrap]) {
                throw new ValueException(\sprintf('A statement places the name %s where MQL reads an array.', $this->parts[$wrap][1]));
            }
            $wrapped[$wrap] = true;
        }
        foreach (array_keys($this->named) as $name) {
            $used[(string) $name] = true;
        }
        $names = [];
        $parameters = $this->named;
        $next = 1;
        foreach ($this->parts as [$kind, , $value]) {
            if ($kind !== self::VALUE) {
                continue;
            }
            while (isset($used['p' . $next])) {
                $next++;
            }
            $name = 'p' . $next;
            $used[$name] = true;
            $names[] = $name;
            $parameters[$name] = $value;
        }
        return new Statement($this->layout($names, $wrapped)[0], $parameters);
    }

    /**
     * The statement's text, each value as its name, or as the placeholder while `$names` is null, and each name in
     * parentheses where `$wrapped` says so; with where each part's own text lies.
     *
     * @param list<string>|null $names
     * @param array<int, bool>  $wrapped
     *
     * @return array{string, list<array{int, int}>}
     */
    private function layout(?array $names, array $wrapped): array
    {
        $text = '';
        $spans = [];
        $value = 0;
        foreach ($this->parts as $index => [$kind, $written]) {
            if ($kind === self::VALUE) {
                $written = $names === null ? self::PLACEHOLDER : '@' . $names[$value];
                $value++;
            }
            if ($wrapped[$index]) {
                $text .= '(';
            }
            $start = \strlen($text);
            $text .= $written;
            $spans[] = [$start, \strlen($text)];
            if ($wrapped[$index]) {
                $text .= ')';
            }
        }
        return [$text, $spans];
    }

    /**
     * Read a laid-out statement as the lexer does; the index of the first name that must be written in parentheses
     * to stay a name, or null and the parameter names the text itself uses.
     *
     * @param list<array{int, int}> $spans
     *
     * @return array{?int, array<string, true>}
     */
    private function check(string $text, array $spans): array
    {
        $scan = Scanner::scan($text);
        $values = [];
        $previous = self::TEXT;
        foreach ($this->parts as $index => [$kind, $written]) {
            [$start, $end] = $spans[$index];
            if ($kind === self::VALUE) {
                $values[$start] = true;
                if ($previous === self::VALUE) {
                    throw new ValueException('A statement places two values side by side.');
                }
                $place = $scan->placeAt($start);
                if ($place !== null) {
                    throw new ValueException(\sprintf('A statement places a value inside a %s, where no parameter can stand.', $place));
                }
                if (self::touchesBefore($text, $start) || self::touchesAfter($text, $end)) {
                    throw new ValueException('A statement places a value touching a name; separate it with a space or punctuation.');
                }
            } elseif ($kind === self::NAME) {
                $place = $scan->placeAt($start);
                if ($place !== null) {
                    throw new ValueException(\sprintf('A statement places the name %s inside a %s.', $written, $place));
                }
                $wrap = $this->checkName($text, $scan->brackets, $start, $end, $written, $scan);
                if ($wrap) {
                    return [$index, []];
                }
            }
            if ($kind !== self::TEXT || $written !== '') {
                $previous = $kind;
            }
        }
        if ($scan->unclosed !== null) {
            throw new ValueException(\sprintf('A statement ends inside a %s.', $scan->unclosed));
        }
        $used = [];
        foreach ($scan->parameters as [$offset, $name]) {
            if (!isset($values[$offset])) {
                $used[$name] = true;
            }
        }
        return [null, $used];
    }

    /**
     * Whether a name's text reads as exactly that name, or must be written in parentheses after a `:`, where its `[`
     * would open an array; a name MQL reads otherwise is refused.
     *
     * @param list<\Mnemic\Mql\Bracket> $brackets
     */
    private function checkName(string $text, array $brackets, int $start, int $end, string $written, \Mnemic\Mql\Scan $scan): bool
    {
        $last = null;
        foreach ($brackets as $bracket) {
            if ($bracket->at < $start || $bracket->at >= $end) {
                continue;
            }
            if ($bracket->kind === BracketKind::Array && $bracket->at === $start) {
                if (self::previousToken($text, $start, $scan) === ':') {
                    return true;
                }
                throw new ValueException(\sprintf('A statement places the name %s where MQL reads an array.', $written));
            }
            if ($bracket->kind !== BracketKind::Name) {
                throw new ValueException(\sprintf('A statement places the name %s where MQL reads no name.', $written));
            }
            $last = $bracket;
        }
        if ($last === null || $last->end !== $end) {
            throw new ValueException(\sprintf('The text after the name %s continues it.', $written));
        }
        return false;
    }

    /** The last character of the token before `$offset`, past the white space MQL skips and comments, or ''. */
    private static function previousToken(string $text, int $offset, \Mnemic\Mql\Scan $scan): string
    {
        $position = $offset - 1;
        while ($position >= 0) {
            $inComment = null;
            foreach ($scan->regions as $region) {
                if ($region->place === Region::COMMENT && $position >= $region->start && $position < $region->end) {
                    $inComment = $region;
                }
            }
            if ($inComment !== null) {
                $position = $inComment->start - 1;
                continue;
            }
            if (str_contains(Scanner::SKIPPED, $text[$position])) {
                $position--;
                continue;
            }
            return $text[$position];
        }
        return '';
    }

    /** Whether the character before `$offset` would join a parameter or a name placed there. */
    private static function touchesBefore(string $text, int $offset): bool
    {
        return $offset > 0 && preg_match('/[\p{L}\p{N}_@]\z/u', substr($text, 0, $offset)) === 1;
    }

    /** Whether the character at `$offset` would join the parameter or the name before it. */
    private static function touchesAfter(string $text, int $offset): bool
    {
        return $offset < \strlen($text) && preg_match('/\A[\p{L}\p{N}_@]/u', substr($text, $offset)) === 1;
    }
}
