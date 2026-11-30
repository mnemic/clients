# SPDX-License-Identifier: Apache-2.0
"""Every vector of the kit's `names.json`: each name written as its bracketed text, each refused name refused by its
rule, each bracketed text read as its name or refused by its rule, and each statement scanned to what every `[` in it
opens and where that ends."""

from __future__ import annotations

from typing import Any

import pytest

from mnemic._lexer import NameRefusedError, brackets, read_name, write_name
from mnemic.codegen._names import bracketed
from support.kit import load

KIT = load("names.json")


def _ids(entry: dict[str, Any]) -> str:
    return str(entry["case"])


def _utf16(text: str, index: int) -> int:
    """The offset in UTF-16 code units of the code point at `index`, as the kit counts offsets."""
    return len(text[:index].encode("utf-16-le")) // 2


@pytest.mark.parametrize("entry", KIT["written"], ids=_ids)
def test_a_name_is_written_as_its_text(entry: dict[str, Any]) -> None:
    assert write_name(entry["name"]) == entry["text"]
    assert bracketed(entry["name"]) == entry["text"]
    assert read_name(entry["text"]) == entry["name"]


@pytest.mark.parametrize("entry", KIT["refused"], ids=_ids)
def test_a_refused_name_is_refused_by_its_rule(entry: dict[str, Any]) -> None:
    with pytest.raises(NameRefusedError) as refused:
        write_name(entry["name"])
    assert refused.value.rule == entry["rule"]


@pytest.mark.parametrize("entry", KIT["read"], ids=_ids)
def test_a_bracketed_text_reads_as_its_name(entry: dict[str, Any]) -> None:
    assert read_name(entry["text"]) == entry["name"]


@pytest.mark.parametrize("entry", KIT["unread"], ids=_ids)
def test_an_unread_text_is_refused_by_its_rule(entry: dict[str, Any]) -> None:
    with pytest.raises(NameRefusedError) as refused:
        read_name(entry["text"])
    assert refused.value.rule == entry["rule"]


@pytest.mark.parametrize("entry", KIT["brackets"], ids=_ids)
def test_each_bracket_of_a_statement_opens_what_the_kit_says(entry: dict[str, Any]) -> None:
    text = entry["text"]
    found = [
        {"at": _utf16(text, opened.at), "end": _utf16(text, opened.end), "kind": opened.kind}
        for opened in brackets(text)
    ]
    assert found == entry["opens"]


@pytest.mark.parametrize(
    "name", [chr(0xD83D), "a" + chr(0xDE00), chr(0xDE00) + chr(0xD83D)], ids=["high", "low", "reversed pair"]
)
def test_a_name_that_is_not_well_formed_utf16_is_refused(name: str) -> None:
    """The case the kit's JSON cannot hold: a Python string can hold a lone surrogate, which no UTF-8 text carries."""
    with pytest.raises(NameRefusedError) as refused:
        write_name(name)
    assert refused.value.rule == "utf-16"
    with pytest.raises(NameRefusedError) as unread:
        read_name(f"[{name}]")
    assert unread.value.rule == "utf-16"


def test_every_section_of_the_kit_is_read() -> None:
    assert set(KIT) == {"written", "refused", "read", "unread", "brackets"}
