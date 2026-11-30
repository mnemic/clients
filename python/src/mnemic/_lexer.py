# SPDX-License-Identifier: Apache-2.0
"""MQL's lexical rules that a client follows without parsing a statement: bracketed names written and read, what
each `[` of a statement opens, and the word a statement begins with. This module is the client's one reader of MQL
text: what ends a string, a name and a comment (a `--` comment at CR or LF, a `/* */` comment at the `*/` that closes
its outermost level) is decided here alone, for the t-strings, the code generator, the subscribe check and telemetry.

A bracketed name is `[`, its characters and `]`, as SQL Server writes one: every character stands for itself, `[` and
`'` included, except `]`, two of which in a row stand for one `]` of the name, the first `]` that no other `]` follows
closing it (the syntax page's characters in a bracketed name). A `[` outside a string, a comment and a name opens a
name, the element marker `[]` of a field path or an array literal, and the tokens before it decide which, after `:`
together with the start of the text after it, by the five rules of the syntax page's square brackets.
"""

from __future__ import annotations

import bisect
from dataclasses import dataclass
from typing import Final, Literal, TypeAlias

from mnemic.protocol.schema import WHITE_SPACE

__all__ = [
    "Bracket",
    "BracketKind",
    "NameRefusedError",
    "NameRule",
    "Scan",
    "brackets",
    "first_token",
    "leading_word",
    "read_name",
    "read_qualified_name",
    "scan",
    "write_name",
]

NameRule: TypeAlias = Literal["empty", "white-space", "nul", "utf-16", "unopened", "unclosed", "trailing"]
"""The rule a refused name or text breaks, by the names `names.json` gives them; `utf-16` is a lone surrogate, which
the kit's JSON cannot hold, and `unopened` a text that does not begin with `[`."""

BracketKind: TypeAlias = Literal["name", "element", "array"]

STRING: Final = "quoted string"
NAME: Final = "bracketed name"
COMMENT: Final = "comment"

_SKIPPED: Final = frozenset(" \t\n\v\f\r")
"""The white space MQL skips between tokens, U+0020 and U+0009 to U+000D; no other white space separates tokens."""

_VALUE_WORDS: Final = frozenset({"TRUE", "FALSE", "NULL", "DEFAULT", "NOW", "PIN", "VECTOR", "SUBTYPE"})
"""The words a value begins with, which after `:` make a `[` an array."""

_ARRAY_AFTER: Final = frozenset({"DEFAULT", "VECTOR"})
_ARRAY_EDITS: Final = frozenset({"APPEND", "INSERT", "REPLACE"})


class NameRefusedError(ValueError):
    """A name that MQL text cannot hold, or a text that is not one bracketed name; `rule` names the rule it breaks."""

    def __init__(self, rule: NameRule, message: str) -> None:
        super().__init__(message)
        self.rule: NameRule = rule


def _refusal(name: str) -> NameRefusedError | None:
    """Why MQL reads `name` as no name, or `None`: empty, white space alone, holding NUL or a lone surrogate."""
    if not name:
        return NameRefusedError("empty", "A name is never empty.")
    if all(character in WHITE_SPACE for character in name):
        return NameRefusedError("white-space", f"The name {name!r} is white space alone, which MQL reads as no name.")
    if "\x00" in name:
        return NameRefusedError("nul", f"The name {name!r} holds NUL, which no statement text holds.")
    if any(0xD800 <= ord(character) <= 0xDFFF for character in name):
        return NameRefusedError("utf-16", f"The name {name!r} holds a lone surrogate, which no UTF-8 text carries.")
    return None


def write_name(name: str) -> str:
    """`name` as MQL text writes it: `[`, the name with each `]` doubled, and `]`.

    Every other character stands for itself, so `O'Brien` is `[O'Brien]`, `a]b` is `[a]]b]` and `]` is `[]]]`. Only a
    name MQL reads as no name is refused, with `NameRefusedError`: one that is empty, white space alone, holds NUL or
    is not well-formed UTF-16.
    """
    refusal = _refusal(name)
    if refusal is not None:
        raise refusal
    return "[" + name.replace("]", "]]") + "]"


def _read_at(text: str, start: int) -> tuple[str, int]:
    """The name of the bracketed name whose `[` is at `start`, and the offset just past its closing `]`."""
    parts: list[str] = []
    position = start + 1
    while True:
        close = text.find("]", position)
        if close < 0:
            raise NameRefusedError("unclosed", f"The text ends before the ']' that closes the name at {start}.")
        parts.append(text[position:close])
        if text.startswith("]]", close):
            parts.append("]")
            position = close + 2
            continue
        return "".join(parts), close + 1


def _name_at(text: str, start: int) -> tuple[str, int]:
    name, end = _read_at(text, start)
    refusal = _refusal(name)
    if refusal is not None:
        raise refusal
    return name, end


def read_name(text: str) -> str:
    """The name `text` reads as, when it is exactly one bracketed name; `NameRefusedError` otherwise."""
    if not text.startswith("["):
        raise NameRefusedError("unopened", f"{text!r} does not begin with the '[' of a bracketed name.")
    name, end = _read_at(text, 0)
    if end != len(text):
        raise NameRefusedError("trailing", f"The name of {text!r} closes at {end}, before the text ends.")
    refusal = _refusal(name)
    if refusal is not None:
        raise refusal
    return name


def read_qualified_name(text: str) -> tuple[str, str]:
    """A catalog's name, `[Namespace].[Name]` or `[Name]`, read into its namespace (empty at the top level) and name."""
    if not text.startswith("["):
        raise NameRefusedError("unopened", f"{text!r} does not begin with the '[' of a bracketed name.")
    first, end = _name_at(text, 0)
    if end == len(text):
        return "", first
    if not text.startswith(".[", end):
        raise NameRefusedError("trailing", f"{text!r} is no name in the form [Namespace].[Name] or [Name].")
    second, end = _name_at(text, end + 1)
    if end != len(text):
        raise NameRefusedError("trailing", f"{text!r} is no name in the form [Namespace].[Name] or [Name].")
    return first, second


@dataclass(frozen=True, slots=True)
class Bracket:
    """What a `[` opens: `at` its offset and `end` the offset just past the construct's closing `]`, both counted in
    code points; an array or a name the text never closes ends with the text."""

    at: int
    end: int
    kind: BracketKind


@dataclass(frozen=True, slots=True)
class Scan:
    """A statement's text read by MQL's lexical rules."""

    brackets: tuple[Bracket, ...]
    """What each `[` outside a string, a comment and a name opens, in order."""
    regions: tuple[tuple[int, int, str], ...]
    """Each quoted string, bracketed name and comment: its start, the offset just past it, and the place it is."""
    parameters: tuple[tuple[int, str], ...]
    """Each parameter outside a string, a comment and a name: the offset of its `@` and its name, the ASCII letters,
    digits and `_` after it, in order."""
    unclosed: str | None
    """The place the text ends inside, a quoted string, a bracketed name or a block comment, or `None`."""

    def place_at(self, offset: int) -> str | None:
        """The place, a quoted string, a bracketed name or a comment, that `offset` stands inside, past the place's
        opening delimiter, or `None` where a token may begin."""
        index = bisect.bisect_left(self.regions, offset + 1, key=lambda region: region[0]) - 1
        if index < 0:
            return None
        start, end, place = self.regions[index]
        return place if start < offset < end else None


def _word_character(character: str) -> bool:
    """Whether a character continues a word, a keyword, an identifier or a parameter's name: an ASCII letter, an ASCII
    digit or `_`, as the lexer reads them, so every other character, a letter beyond ASCII included, ends the word."""
    return character.isascii() and (character.isalnum() or character == "_")


def _word_start(character: str) -> bool:
    """Whether a character begins a word, a keyword or an identifier: an ASCII letter or `_`."""
    return character.isascii() and (character.isalpha() or character == "_")


def _word_end(text: str, position: int) -> int:
    """The offset just past the word characters from `position` on."""
    length = len(text)
    while position < length and _word_character(text[position]):
        position += 1
    return position


def _ascii_digit(character: str) -> bool:
    return len(character) == 1 and "0" <= character <= "9"


def _begins_a_value(text: str, start: int) -> bool:
    """Whether the text from `start`, past the white space MQL skips, begins as a value does (rule 4)."""
    length = len(text)
    position = start
    while position < length and text[position] in _SKIPPED:
        position += 1
    if position == length:
        return False
    character = text[position]
    following = text[position + 1 : position + 2]
    if character in "][('@" or _ascii_digit(character):
        return True
    if character == "-":
        return following == "-" or _ascii_digit(following)
    if character == "/":
        return following == "*"
    end = position
    while end < length and text[end].isascii() and text[end].isalpha():
        end += 1
    if text[position:end].upper() not in _VALUE_WORDS:
        return False
    return end == length or not _word_character(text[end])


def _string_end(text: str, start: int) -> int:
    position = start + 1
    while True:
        quote = text.find("'", position)
        if quote < 0:
            return -1
        if text.startswith("''", quote):
            position = quote + 2
            continue
        return quote + 1


def _block_comment_end(text: str, start: int) -> int:
    """The offset just past the `*/` that closes the block comment at `start`, each `/*` inside it opening one more
    level, or -1 when the text ends first."""
    depth = 1
    position = start + 2
    length = len(text)
    while position < length:
        if text.startswith("/*", position):
            depth += 1
            position += 2
        elif text.startswith("*/", position):
            depth -= 1
            position += 2
            if depth == 0:
                return position
        else:
            position += 1
    return -1


def _line_end(text: str, start: int) -> int:
    """The offset of the CR or LF that ends the `--` line comment at `start`, or the text's end."""
    ends = [index for index in (text.find("\n", start), text.find("\r", start)) if index >= 0]
    return min(ends) if ends else len(text)


def first_token(text: str) -> int | None:
    """Where a statement's first token starts, past what the lexer passes over before it and nothing else: the white
    space MQL skips, U+0020 and U+0009 to U+000D alone, `--` line comments, each ending at a CR or an LF, and nested
    `/* */` block comments; `None` when no token follows them, or a block comment never closes.

    Any other character is a token of its own, any other white space, such as U+00A0, U+2028 or U+3000, included, as
    the conventions page's statement text rule says: the server refuses a statement that begins with one there.
    """
    position, length = 0, len(text)
    while position < length:
        if text[position] in _SKIPPED:
            position += 1
        elif text.startswith("--", position):
            position = _line_end(text, position)
        elif text.startswith("/*", position):
            position = _block_comment_end(text, position)
            if position < 0:
                return None
        else:
            return position
    return None


def leading_word(text: str) -> str | None:
    """The word a statement begins with, as written, past the white space MQL skips and comments (`first_token`): an
    ASCII letter or `_` and the ASCII letters, digits and `_` after it, as the lexer reads a keyword, such as `FROM`,
    `insert` or `SUBSCRIBE1`, so any other character ends it, a letter with an accent or a zero-width space after
    `SUBSCRIBE` included; `None` when the first token is no word (a digit, a name, a string, a parameter or any other
    character, any white space MQL does not skip included) or the statement holds no token."""
    start = first_token(text)
    if start is None or not _word_start(text[start]):
        return None
    return text[start : _word_end(text, start + 1)]


def scan(text: str) -> Scan:
    """Read `text` by MQL's lexical rules: its strings, comments, names and parameters, and what each `[` opens.

    At each `[` the first of the syntax page's rules that holds decides, white space and comments being no tokens:
    inside an array right after its `[` or one of its commas, an array; after `DEFAULT` or `VECTOR`, an array; after
    `APPEND`, `INSERT` or `REPLACE` that follows `(` or a comma, an array; after `:`, an array when the text after the
    `[` begins as a value does, otherwise a name; anywhere else `[]` that no other `]` follows is an element marker and
    every other `[` opens a name. An array's elements are ordinary tokens, read by the same rules, and a `]` outside a
    name closes the innermost array. Text MQL refuses, such as a `)` closing a construct an array holds, is read on as
    far as it goes; the server refuses the statement.
    """
    starts: list[int] = []
    ends: list[int] = []
    kinds: list[BracketKind] = []
    regions: list[tuple[int, int, str]] = []
    parameters: list[tuple[int, str]] = []
    open_constructs: list[int] = []
    """The constructs open at a point: the index of an array's bracket, or -1 for a parenthesis."""
    previous = ""
    """The previous token: `(`, `,`, `:` or the `[` of an array, an ASCII word in capitals, or "" for any other."""
    before = ""
    """The token before `previous`."""
    length = len(text)
    position = 0
    unclosed: str | None = None

    def token(kind: str) -> None:
        nonlocal previous, before
        before, previous = previous, kind

    def bracket(at: int, end: int, kind: BracketKind) -> None:
        starts.append(at)
        ends.append(end)
        kinds.append(kind)

    while position < length:
        character = text[position]
        if character in _SKIPPED:
            position += 1
            continue
        if character == "'":
            end = _string_end(text, position)
            if end < 0:
                regions.append((position, length, STRING))
                unclosed = STRING
                break
            regions.append((position, end, STRING))
            token("")
            position = end
            continue
        if text.startswith("--", position):
            end = _line_end(text, position)
            regions.append((position, end, COMMENT))
            position = end
            continue
        if text.startswith("/*", position):
            end = _block_comment_end(text, position)
            if end < 0:
                regions.append((position, length, COMMENT))
                unclosed = COMMENT
                break
            regions.append((position, end, COMMENT))
            position = end
            continue
        if character == "[":
            in_array = bool(open_constructs) and open_constructs[-1] >= 0
            if (
                (in_array and previous in {"[", ","})
                or previous in _ARRAY_AFTER
                or (previous in _ARRAY_EDITS and before in {"(", ","})
                or (previous == ":" and _begins_a_value(text, position + 1))
            ):
                open_constructs.append(len(starts))
                bracket(position, length, "array")
                token("[")
                position += 1
                continue
            if text.startswith("[]", position) and not text.startswith("]", position + 2):
                bracket(position, position + 2, "element")
                token("")
                position += 2
                continue
            try:
                _, end = _read_at(text, position)
            except NameRefusedError:
                bracket(position, length, "name")
                regions.append((position, length, NAME))
                unclosed = NAME
                break
            bracket(position, end, "name")
            regions.append((position, end, NAME))
            token("")
            position = end
            continue
        if character == "]":
            if open_constructs and open_constructs[-1] >= 0:
                ends[open_constructs.pop()] = position + 1
            token("")
            position += 1
            continue
        if character == "(":
            open_constructs.append(-1)
            token("(")
            position += 1
            continue
        if character == ")":
            if open_constructs and open_constructs[-1] < 0:
                open_constructs.pop()
            token("")
            position += 1
            continue
        if character in ",:":
            token(character)
            position += 1
            continue
        if character == "@" or _word_character(character):
            end = _word_end(text, position + 1)
            word = text[position:end]
            if character == "@" and len(word) > 1:
                parameters.append((position, word[1:]))
            token("" if character == "@" else word.upper())
            position = end
            continue
        token("")
        position += 1
    found = tuple(Bracket(at, end, kind) for at, end, kind in zip(starts, ends, kinds, strict=True))
    return Scan(found, tuple(regions), tuple(parameters), unclosed)


def brackets(text: str) -> tuple[Bracket, ...]:
    """What each `[` of a statement outside its strings, comments and names opens, in order; see `scan`."""
    return scan(text).brackets
