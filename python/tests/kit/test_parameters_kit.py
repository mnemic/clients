# SPDX-License-Identifier: Apache-2.0
"""Every vector of the kit's `parameters.json`: encoding gives its tag and bytes, decoding its bytes its value."""

from __future__ import annotations

from typing import Any

import pytest

from mnemic.protocol._wire import Reader
from mnemic.protocol.parameters import decode_value, encode_value
from mnemic.types import MqlType, Typed
from support.kit import kit_value, load, same

VECTORS: list[dict[str, Any]] = load("parameters.json")["parameters"]

# The vectors whose value a plain Python value binds as: every type but the narrow integers, whose Python value is an
# int that binds as INT64, and FLOAT32, which no tag carries.
_NATURAL = {
    "NULL",
    "STRING",
    "INT64",
    "FLOAT64",
    "BOOL",
    "GUID",
    "DATETIME",
    "BYTES",
    "DATEONLY",
    "TIMEONLY",
    "DECIMAL",
    "VECTOR",
}


def _ids(vector: dict[str, Any]) -> str:
    return str(vector["name"])


@pytest.mark.parametrize("vector", VECTORS, ids=_ids)
def test_typed_encoding_gives_the_tag_and_bytes(vector: dict[str, Any]) -> None:
    value = kit_value(vector["type"], vector["value"])
    typed = value if vector["type"] == "NULL" else Typed(MqlType[vector["type"]], value)
    tag, data = encode_value(typed)
    assert tag == vector["tag"]
    if vector.get("encodeExact", True):
        assert data.hex() == vector["bytes"]


@pytest.mark.parametrize("vector", [v for v in VECTORS if v["type"] in _NATURAL], ids=_ids)
def test_python_value_binds_as_its_type(vector: dict[str, Any]) -> None:
    tag, data = encode_value(kit_value(vector["type"], vector["value"]))
    assert tag == vector["tag"]
    if vector.get("encodeExact", True):
        assert data.hex() == vector["bytes"]


@pytest.mark.parametrize("vector", VECTORS, ids=_ids)
def test_decoding_gives_the_value(vector: dict[str, Any]) -> None:
    data = bytes.fromhex(vector["bytes"])
    reader = Reader(data, "A parameter")
    decoded = decode_value(vector["tag"], reader)
    reader.finish()
    assert same(decoded, kit_value(vector["type"], vector["value"]))


def test_the_kit_has_a_vector_for_every_tag() -> None:
    assert {vector["tag"] for vector in VECTORS} == set(range(15))
