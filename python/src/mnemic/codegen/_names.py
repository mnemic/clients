# SPDX-License-Identifier: Apache-2.0
"""Names: MQL's bracketed names written and read, and the Python identifiers and string literals made from them."""

from __future__ import annotations

import keyword
import re
import unicodedata
from collections.abc import Iterable
from collections.abc import Set as AbstractSet
from typing import Final

from mnemic._lexer import read_qualified_name, write_name

__all__ = [
    "IdentifierTable",
    "attribute_name",
    "bracketed",
    "class_name",
    "constant_name",
    "literal",
    "member_name",
    "nested_class_name",
    "parse_name",
    "text",
]

_CAMEL: Final = re.compile(r"(?<=[^\W_])(?=[A-Z][a-z])|(?<=[a-z0-9])(?=[A-Z])")
_APOSTROPHES: Final = str.maketrans("", "", "'" + chr(0x2019))
_DIRECTION: Final = frozenset({0x061C, 0x200E, 0x200F, *range(0x202A, 0x202F), *range(0x2066, 0x206A)})
"""The characters that turn the direction text is shown in (Unicode's Bidi_Control), which would make a generated line
read otherwise than Python reads it."""

RESERVED_ATTRIBUTES: Final = frozenset({"from_row", "from_dict", "bool", "bytes", "float", "int", "str", "tuple"})
"""Methods every model has, which an attribute must not hide, and the builtins its annotations name, which an
attribute declared before them would hide from a type checker."""


def parse_name(name: str) -> tuple[str, str]:
    """A catalog's name, `[Ns].[Name]` or `[Name]`, read into its namespace (empty at the top level) and name, each
    `]]` inside the brackets one `]` of the name."""
    return read_qualified_name(name)


def _word_character(character: str) -> bool:
    """Whether a character may stand inside a Python identifier and is no underscore: a letter, a digit or a mark that
    the language's identifiers hold (XID_Continue), and not one that only `str.isalnum` calls a letter or a digit."""
    return character != "_" and ("a" + character).isidentifier()


def _split(text: str) -> list[str]:
    """The runs of identifier characters in `text`; every other character separates two words."""
    words: list[str] = []
    start = None
    for index, character in enumerate(text):
        if _word_character(character):
            if start is None:
                start = index
        elif start is not None:
            words.append(text[start:index])
            start = None
    if start is not None:
        words.append(text[start:])
    return words


def _words(name: str) -> list[str]:
    normal = unicodedata.normalize("NFKC", name).translate(_APOSTROPHES)
    return _split(_CAMEL.sub("_", normal))


def _pascal(name: str) -> str:
    return "".join(word[0].upper() + word[1:] for word in _split(unicodedata.normalize("NFKC", name)))


def _identifier(joined: str, *, prefix: str, empty: str, reserved: frozenset[str] = frozenset()) -> str:
    """`joined` as an identifier the module reads as written: in NFKC, the form the parser reads every identifier in,
    so the name `__all__` and the literals hold is the name the module defines; `prefix` before one that cannot begin
    an identifier, `empty` for none, and a trailing underscore after a keyword or a reserved name."""
    joined = unicodedata.normalize("NFKC", joined)
    joined = "".join(character for character in joined if character == "_" or _word_character(character))
    if not joined.strip("_"):
        return empty
    if not joined.isidentifier():
        joined = prefix + joined
    if keyword.iskeyword(joined) or joined in reserved:
        joined = f"{joined}_"
    return joined


def class_name(name: str) -> str:
    """The class of a bracketed MQL name: its namespace's words and then its own in PascalCase."""
    namespace, own = parse_name(name)
    return _identifier(_pascal(namespace) + _pascal(own), prefix="_", empty="Unnamed")


def nested_class_name(owner: str, field: str) -> str:
    """The class of a field's object, or of an array's object elements, of the class `owner`."""
    return _identifier(owner + (_pascal(field) or "Field"), prefix="_", empty="Unnamed")


def attribute_name(name: str) -> str:
    """The attribute of a field in snake_case: `CustomerId` becomes `customer_id`, `unit price` becomes `unit_price`."""
    joined = "_".join(word.lower() for word in _words(name))
    return _identifier(joined, prefix="field_", empty="field", reserved=RESERVED_ATTRIBUTES)


def member_name(label: str) -> str:
    """The enum member of a label in UPPER_SNAKE_CASE: `It's refunded` becomes `ITS_REFUNDED`."""
    return _identifier("_".join(word.upper() for word in _words(label)), prefix="V_", empty="MEMBER")


def constant_name(class_: str) -> str:
    """The constant of a class's collection descriptor: `KitOrders` becomes `KIT_ORDERS`."""
    return _identifier("_".join(word.upper() for word in _words(class_)), prefix="_", empty="COLLECTION")


class IdentifierTable:
    """Hands out identifiers, each once: a name already taken, or one the table must avoid, gets the lowest free number
    appended.

    `avoid` is consulted on every take, so two tables can stay apart from each other while both hand out names: each
    `records` what it takes into the set the other avoids.
    """

    __slots__ = ("_avoid", "_records", "_separator", "_taken")

    def __init__(
        self,
        reserved: Iterable[str],
        *,
        separator: str,
        avoid: AbstractSet[str] = frozenset(),
        records: set[str] | None = None,
    ) -> None:
        self._taken = set(reserved)
        self._separator = separator
        self._avoid = avoid
        self._records = records

    def copy(self) -> IdentifierTable:
        """A table that has taken what this one has, and takes from then on apart from it."""
        return IdentifierTable(self._taken, separator=self._separator, avoid=self._avoid, records=self._records)

    def take(self, wanted: str) -> str:
        candidate = wanted
        number = 1
        while candidate in self._taken or candidate in self._avoid:
            number += 1
            candidate = f"{wanted}{self._separator}{number}"
        self._taken.add(candidate)
        if self._records is not None:
            self._records.add(candidate)
        return candidate


def bracketed(name: str) -> str:
    """A name as MQL text writes it: `[`, the name with each `]` doubled, and `]`.

    Every other character stands for itself, `'` and `[` included; only a name MQL reads as no name, one that is empty,
    white space alone, holds NUL or is not well-formed UTF-16, raises `ValueError` (the syntax page's characters in a
    bracketed name).
    """
    return write_name(name)


def text(value: str) -> str:
    """Text as it can stand inside a double-quoted Python string, a docstring or a comment, on one line.

    Backslashes and double quotes are escaped, and so is every character that would end a line, a control character,
    a character that turns the text's direction or a surrogate, so the result does not depend on the Unicode tables of
    the Python that writes it and reads in an editor as Python reads it.
    """
    out: list[str] = []
    for char in value:
        code = ord(char)
        if char in {"\\", '"'}:
            out.append("\\" + char)
        elif char == "\n":
            out.append("\\n")
        elif char == "\r":
            out.append("\\r")
        elif char == "\t":
            out.append("\\t")
        elif (
            code < 0x20
            or code == 0x7F
            or 0x80 <= code < 0xA0
            or code in {0x2028, 0x2029}
            or code in _DIRECTION
            or 0xD800 <= code < 0xE000
        ):
            out.append(f"\\u{code:04x}" if code > 0xFF else f"\\x{code:02x}")
        else:
            out.append(char)
    return "".join(out)


def literal(value: str) -> str:
    """A double-quoted Python string literal of `value`."""
    return f'"{text(value)}"'
