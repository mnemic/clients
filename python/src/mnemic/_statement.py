# SPDX-License-Identifier: Apache-2.0
"""Statements: MQL text with a mapping of named parameters, or, on Python 3.14 and later, a t-string.

A t-string's interpolations become parameters, never text: `t"FROM [Shop].[Orders] WHERE [Id] = {order_id}"` sends
`FROM [Shop].[Orders] WHERE [Id] = @p1` with `p1` bound to `order_id`, so a value can never change what the
statement means. The parameters are `@p1`, `@p2` and so on, numbered from 1 in the order the values appear, skipping
every `@pN` the t-string's own text uses as a parameter, read by the lexer outside its strings, comments and names,
and every name of a mapping given beside it, as the conventions page's statements from templates section says, so a
t-string combines with named parameters of the application's own, and a `'@p1'` in a string takes no number. Names
and other identifiers cannot be interpolated; MQL takes parameters only where it takes values, so an interpolation
inside a quoted string, a bracketed name or a comment, or touching a name, is refused, and so is a t-string that ends
inside a string, a name or a block comment. The joined text is read by MQL's lexical rules (`mnemic._lexer.scan`),
each interpolation standing in it as the parameter it becomes: a `[` opens a name, an element marker or an array as
the syntax page's square brackets decide, so a value may stand inside an array literal, and a name holding `'` or a
doubled `]` hides no parameter after it. A t-string interpolated into another is joined to it, its values still
parameters.
"""

from __future__ import annotations

import sys
from collections.abc import Mapping
from typing import TypeAlias

from mnemic._lexer import leading_word, scan

__all__ = ["Parameters", "Statement", "compile_statement", "require_subscribe", "statement_text"]

if sys.version_info >= (3, 14):
    from string.templatelib import Template

    Statement: TypeAlias = str | Template
    """MQL text, or a t-string whose interpolations bind as parameters."""
else:
    Statement: TypeAlias = str
    """MQL text."""

Parameters: TypeAlias = Mapping[str, object]
"""Named parameters: each `@name` of the statement's text and its value."""


def compile_statement(statement: object, parameters: Parameters | None) -> tuple[str, Mapping[str, object] | None]:
    """The text to send and the parameters to bind with it."""
    if parameters is not None and not isinstance(parameters, Mapping):
        raise TypeError(f"Parameters are a mapping of names to values, not {type(parameters).__name__}.")
    if isinstance(statement, str):
        return statement, parameters
    if sys.version_info >= (3, 14) and isinstance(statement, Template):
        return _compile_template(statement, parameters)
    raise TypeError(f"A statement is MQL text or a t-string, not {type(statement).__name__}.")


def require_subscribe(mql: str) -> None:
    """Refuse, with `ValueError`, a statement `subscribe()` must not send: one whose first word, past comments and the
    white space MQL skips (`mnemic._lexer.leading_word`), is not `SUBSCRIBE` in some case, one that begins with any
    other white space, such as U+00A0, beginning with no word. `SUBSCRIBED`, `SUBSCRIBE1` and `UNSUBSCRIBE` are other
    words, and so is a word that only a case mapping beyond ASCII makes `SUBSCRIBE`, such as one spelt with a long s."""
    word = leading_word(mql)
    if word is not None and word.isascii() and word.upper() == "SUBSCRIBE":
        return
    begins = "no word" if word is None else repr(word)
    raise ValueError(
        f"subscribe() runs a SUBSCRIBE statement, and this one begins with {begins}; run it with execute() instead."
    )


def statement_text(statement: object) -> str | None:
    """The text a statement sends, for the telemetry of one that failed before it was sent; `None` when the client
    refuses to build it."""
    try:
        return compile_statement(statement, None)[0]
    except (TypeError, ValueError):
        return None


if sys.version_info >= (3, 14):

    class _Compiler:
        """Joins a t-string, and the t-strings interpolated into it, into text with `@` parameters where values go,
        recording where each interpolation stands so the joined text can be checked once it is whole."""

        def __init__(self, taken: set[str]) -> None:
            self.parts: list[str] = []
            self.bound: dict[str, object] = {}
            self.slots: list[tuple[int, int | None, str]] = []
            """Each interpolation's start in the text, the end of a value's parameter (`None` for a joined
            t-string), and how a refusal names it."""
            self._length = 0
            self._taken = taken
            self._counter = 0

        def _text(self, text: str) -> None:
            self.parts.append(text)
            self._length += len(text)

        def _name(self) -> str:
            self._counter += 1
            while f"p{self._counter}" in self._taken:
                self._counter += 1
            return f"p{self._counter}"

        def template(self, template: Template) -> None:
            strings, interpolations = template.strings, template.interpolations
            for index, interpolation in enumerate(interpolations):
                self._text(strings[index])
                where = f"The interpolation {{{interpolation.expression}}}"
                if interpolation.conversion is not None or interpolation.format_spec:
                    raise ValueError(f"{where} binds a value; it takes no conversion or format spec.")
                value = interpolation.value
                start = self._length
                if isinstance(value, Template):
                    self.slots.append((start, None, where))
                    self.template(value)
                    continue
                name = self._name()
                self._text(f"@{name}")
                self.slots.append((start, self._length, where))
                self.bound[name] = value
            self._text(strings[-1])

    def _taken(template: Template, own: Mapping[str, object]) -> set[str]:
        """Every parameter the t-string's own text uses, its nested t-strings' included, as the lexer reads the text
        joined with a parameter where each value stands, those parameters left out, and every name of `own`."""
        draft = _Compiler(set())
        draft.template(template)
        values = {start for start, end, _ in draft.slots if end is not None}
        used = {name for at, name in scan("".join(draft.parts)).parameters if at not in values}
        return used | set(own)

    def _compile_template(template: Template, parameters: Mapping[str, object] | None) -> tuple[str, dict[str, object]]:
        own = dict(parameters or {})
        compiler = _Compiler(_taken(template, own))
        compiler.template(template)
        text = "".join(compiler.parts)
        scanned = scan(text)
        for start, end, where in compiler.slots:
            place = scanned.place_at(start)
            if place is not None:
                raise ValueError(f"{where} stands inside a {place}, where no parameter can stand.")
            if end is not None and (_touches_name(text[start - 1 : start]) or _touches_name(text[end : end + 1])):
                raise ValueError(f"{where} is touching a name; separate it with a space or punctuation.")
        if scanned.unclosed is not None:
            raise ValueError(f"The t-string ends inside a {scanned.unclosed}.")
        return text, {**own, **compiler.bound}


def _touches_name(char: str) -> bool:
    return bool(char) and (char.isalnum() or char in "_@")
