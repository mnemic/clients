# SPDX-License-Identifier: Apache-2.0
"""Drawn names: every identifier the code generator makes from any text is one Python reads as written, and every
literal and comment text it writes reads back as the text it came from."""

from __future__ import annotations

import keyword
import unicodedata
from collections.abc import Callable

import pytest
from hypothesis import given, settings
from hypothesis import strategies as st

from mnemic._lexer import NameRefusedError
from mnemic.codegen import _names

NAMES = settings(max_examples=2_000, deadline=None)

_TEXT = st.text(st.characters(codec="utf-8"), max_size=12)
"""Any well-formed text, a catalog's name or label."""


def _class_name(name: str) -> str:
    """The class of a top-level name, for every name MQL can write."""
    try:
        written = _names.bracketed(name)
    except NameRefusedError:
        return "Refused"
    return _names.class_name(written)


_MAKERS: tuple[tuple[str, Callable[[str], str]], ...] = (
    ("attribute", _names.attribute_name),
    ("member", _names.member_name),
    ("constant", _names.constant_name),
    ("nested class", lambda name: _names.nested_class_name("Owner", name)),
    ("class", _class_name),
)


@pytest.mark.parametrize(("kind", "make"), _MAKERS, ids=[kind for kind, _ in _MAKERS])
@NAMES
@given(name=_TEXT)
def test_every_identifier_is_one_python_reads_as_written(kind: str, make: Callable[[str], str], name: str) -> None:
    identifier = make(name)
    assert identifier.isidentifier(), (kind, name, identifier)
    assert not keyword.iskeyword(identifier), (kind, name, identifier)
    assert unicodedata.normalize("NFKC", identifier) == identifier, (kind, name, identifier)


@NAMES
@given(text=st.text(st.characters(codec="utf-8")))
def test_every_literal_reads_back_as_its_text_on_one_line(text: str) -> None:
    literal = _names.literal(text)
    assert len(literal.splitlines()) == 1
    assert eval(literal) == text
