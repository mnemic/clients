# SPDX-License-Identifier: Apache-2.0
"""MQL's lexical rules beyond the kit's vectors: what a `[` opens by each of the syntax page's five rules, in any
case and around comments, the places a scan reports for strings, names and comments, the word a statement begins
with, and that the lexer is the client's one reader of MQL text."""

from __future__ import annotations

import ast
import pathlib
import re

import pytest

import mnemic
from mnemic._lexer import COMMENT, NAME, STRING, brackets, leading_word, scan


def _kinds(text: str) -> list[str]:
    return [opened.kind for opened in brackets(text)]


@pytest.mark.parametrize(
    ("text", "kinds"),
    [
        pytest.param("([F]: [[1], [2]])", ["name", "array", "array", "array"], id="rule 1: nested arrays"),
        pytest.param("([F]: [1, /* c */ [2]])", ["name", "array", "array"], id="rule 1: a comment is no token"),
        pytest.param("[T] ARRAY STRING default []", ["name", "array"], id="rule 2: DEFAULT in any case"),
        pytest.param("VALUES (vector[1, 0])", ["array"], id="rule 2: VECTOR in any case"),
        pytest.param("(append ['a'], Insert ['b'] AT 0)", ["array", "array"], id="rule 3: edits in any case"),
        pytest.param("INSERT [x] AT 0", ["name"], id="rule 3: an edit verb that follows no ( or comma"),
        pytest.param("(X APPEND [x])", ["name"], id="rule 3: an edit verb after another token"),
        pytest.param("([F]: [true])", ["name", "array"], id="rule 4: a value word in any case"),
        pytest.param("([F]: [TRUEx])", ["name", "name"], id="rule 4: a value word a letter follows"),
        pytest.param("([F]: [NOW_])", ["name", "name"], id="rule 4: a value word an underscore follows"),
        pytest.param("([F]: [NULL1])", ["name", "name"], id="rule 4: a value word a digit follows"),
        pytest.param("([F]: [-1])", ["name", "array"], id="rule 4: a minus before a digit"),
        pytest.param("([F]: [-a])", ["name", "name"], id="rule 4: a minus before a letter"),
        pytest.param("([F]: [--c\n1])", ["name", "array"], id="rule 4: a line comment"),
        pytest.param("([F]: [/* c */ 1])", ["name", "array"], id="rule 4: a block comment"),
        pytest.param("([F]: [/x])", ["name", "name"], id="rule 4: a slash alone"),
        pytest.param("([F]: \t\r\n[1])", ["name", "array"], id="rule 4: white space before the bracket"),
        pytest.param("([F]: /* c */ [1])", ["name", "array"], id="rule 4: a comment before the bracket"),
        pytest.param("([F]: [\u2003'x'])", ["name", "name"], id="rule 4: an em space MQL does not skip"),
        pytest.param("([F]: [])", ["name", "array"], id="rule 4: an empty array"),
        pytest.param("[Tags][] = 1", ["name", "element"], id="rule 5: an element marker"),
        pytest.param("[Tags] [] = 1", ["name", "element"], id="rule 5: an element marker after a space"),
        pytest.param("[]]x] = 1", ["name"], id="rule 5: a name beginning with ]"),
        pytest.param("'[a' + [b] -- [c\n/* [d */", ["name"], id="no bracket of a string or a comment"),
    ],
)
def test_each_rule_decides_what_a_bracket_opens(text: str, kinds: list[str]) -> None:
    assert _kinds(text) == kinds


def test_an_array_the_text_never_closes_ends_with_the_text() -> None:
    (name, array) = brackets("([F]: [1, 2")
    assert (name.kind, array.kind, array.end) == ("name", "array", len("([F]: [1, 2"))


def test_a_scan_reports_the_place_of_each_offset() -> None:
    text = "FROM [a'b] WHERE [X] = 'it''s' -- note\n/* /* x */ */ AND [Y] = @v"
    scanned = scan(text)
    assert scanned.place_at(text.index("a'b")) == NAME
    assert scanned.place_at(text.index("it''s")) == STRING
    assert scanned.place_at(text.index("note")) == COMMENT
    assert scanned.place_at(text.index("x */")) == COMMENT
    assert scanned.place_at(text.index("@v")) is None
    assert scanned.place_at(text.index("[X]")) is None
    assert scanned.unclosed is None


@pytest.mark.parametrize(
    ("text", "place"),
    [("WHERE [X] = 'open", STRING), ("FROM [A].[B]]", NAME), ("/* /* */", COMMENT), ("-- open", None)],
)
def test_a_scan_reports_where_the_text_ends_unclosed(text: str, place: str | None) -> None:
    assert scan(text).unclosed == place


def test_a_scan_reports_each_parameter_outside_strings_comments_and_names() -> None:
    """A parameter's name is the ASCII letters, digits and `_` after its `@`, as the lexer reads it; a bare `@` is
    none, and `@` inside a string, a comment or a name stands for itself."""
    text = "'@a' -- @b\r/* @c /* @d */ */ [@e] @f, @g_1x @h" + chr(0xE9) + " @ @P"
    assert scan(text).parameters == (
        (text.index("@f"), "f"),
        (text.index("@g_1x"), "g_1x"),
        (text.index("@h"), "h"),
        (text.index("@P"), "P"),
    )


@pytest.mark.parametrize(
    ("text", "place"),
    [
        pytest.param("-- [a\r[b]", NAME, id="a CR ends a line comment"),
        pytest.param("-- [a\n[b]", NAME, id="an LF ends a line comment"),
        pytest.param("-- [a\u2028[b]", COMMENT, id="U+2028 does not end a line comment"),
        pytest.param("/* /* [a */ [b */ [c]", NAME, id="a block comment nests"),
    ],
)
def test_the_last_bracket_stands_where_the_comment_before_it_puts_it(text: str, place: str) -> None:
    assert scan(text).place_at(len(text) - 2) == place


@pytest.mark.parametrize(
    ("text", "word"),
    [
        ("FROM [A].[B]", "FROM"),
        ("  insert x", "insert"),
        ("SUBSCRIBE1 TO x", "SUBSCRIBE1"),
        ("subscribe_x", "subscribe_x"),
        pytest.param("FROM\u00e9", "FROM", id="a letter beyond ASCII ends the word"),
        pytest.param("SUBSCRIBE\u200b TO", "SUBSCRIBE", id="a zero-width space ends the word"),
        pytest.param("\u00e9FROM", None, id="a letter beyond ASCII begins no word"),
        pytest.param("\u0661 FROM", None, id="a digit beyond ASCII begins no word"),
        ("-- a\rBEGIN", "BEGIN"),
        ("-- a\nBEGIN", "BEGIN"),
        ("-- a\u2028BEGIN", None),
        ("/* a /* b */ c */ UPDATE", "UPDATE"),
        ("/* a /* b */ UPDATE", None),
        ("/**/--\r\n/* */DELETE", "DELETE"),
        pytest.param(" \t\n\v\f\rSET x", "SET", id="the six characters MQL skips"),
        pytest.param("\u00a0SET x", None, id="a no-break space MQL does not skip begins no word"),
        pytest.param("\u0085SET x", None, id="a next line MQL does not skip begins no word"),
        pytest.param("\u2028SET x", None, id="a line separator MQL does not skip begins no word"),
        pytest.param("\u3000SET x", None, id="an ideographic space MQL does not skip begins no word"),
        pytest.param(" \u00a0SET x", None, id="a no-break space after a space begins no word"),
        pytest.param("/* a */\u2003SET x", None, id="an em space after a comment begins no word"),
        pytest.param("\u001cSET x", None, id="an information separator begins no word"),
        pytest.param("\ufeffSET x", None, id="a byte order mark begins no word"),
        pytest.param("1FROM", None, id="a digit begins no word"),
        pytest.param("_x1 y", "_x1", id="an underscore begins a word"),
        pytest.param("FROM\u00a0x", "FROM", id="a no-break space ends the word"),
        ("FROM(x)", "FROM"),
        ("[FROM] x", None),
        ("'FROM'", None),
        ("@FROM", None),
        ("(1)", None),
        ("", None),
        ("   ", None),
    ],
)
def test_the_leading_word_is_read_past_white_space_and_comments(text: str, word: str | None) -> None:
    assert leading_word(text) == word


_DELIMITER = re.compile(r"/\*|\*/|--(?![a-z])")
"""A comment's delimiter in a string the client's code spells; `--` before a lower-case letter is a command-line
option, such as the code generator's `--url`."""


def _spelled_delimiters(path: pathlib.Path) -> list[str]:
    tree = ast.parse(path.read_text(encoding="utf-8"))
    documentation = {
        id(node.value)
        for node in ast.walk(tree)
        if isinstance(node, ast.Expr) and isinstance(node.value, ast.Constant) and isinstance(node.value.value, str)
    }
    return [
        f"{path.name}:{node.lineno}: {node.value!r}"
        for node in ast.walk(tree)
        if isinstance(node, ast.Constant)
        and isinstance(node.value, str)
        and id(node) not in documentation
        and _DELIMITER.search(node.value)
    ]


def test_only_the_lexer_spells_a_comments_delimiters() -> None:
    """The client reads MQL text through one scanner: a module that spelt `--`, `/*` or `*/` would read comments by
    rules of its own, which drift from the lexer's, where a comment's CR or a nested comment would be read otherwise.
    The tests' own support, the fake engine whose commands are a statement's first word among it, reads MQL text
    through the same scanner."""
    package = pathlib.Path(mnemic.__file__).parent
    support = pathlib.Path(__file__).parents[1] / "support"
    lexer = package / "_lexer.py"
    modules = [*sorted(package.rglob("*.py")), *sorted(support.rglob("*.py"))]
    found = [place for path in modules if path != lexer for place in _spelled_delimiters(path)]
    assert found == []
    assert _spelled_delimiters(lexer)
