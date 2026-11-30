# SPDX-License-Identifier: Apache-2.0
"""The result-schema rules: what the page allows decodes, and every schema it calls malformed is refused."""

from __future__ import annotations

import pathlib
import struct

import pytest

from mnemic.errors import ProtocolError
from mnemic.protocol._name_case import NAME_CASE
from mnemic.protocol.rows import RowDecoder
from mnemic.protocol.schema import Field, FieldFlags, Reference, Subtype, decode_result_schema, fold_case, is_blank
from mnemic.types import MqlType, PinnedReference
from support.encode import encode_field, encode_schema

F = FieldFlags
NULLABLE = F.NULLABLE
POLY = F.POLYMORPHIC | F.DISCRIMINATOR | F.SUBTYPES


def _poly_object(name: str = "P") -> Field:
    base = (Field("_type", MqlType.STRING, F.NONE), Field("A", MqlType.INT32, F.NONE))
    return Field(
        name,
        MqlType.OBJECT,
        POLY,
        fields=base,
        discriminator="_type",
        subtypes=(Subtype("X", (Field("B", MqlType.INT32, F.NONE),)),),
    )


VALID = {
    "an array of polymorphic objects sets the flag": Field(
        "L", MqlType.ARRAY, F.POLYMORPHIC, element=_poly_object("Element")
    ),
    "an array of arrays of polymorphic objects sets it on the inner array only": Field(
        "M",
        MqlType.ARRAY,
        F.NONE,
        element=Field("Element", MqlType.ARRAY, F.POLYMORPHIC, element=_poly_object("Element")),
    ),
    "a polymorphic array may repeat its element's discriminator": Field(
        "L", MqlType.ARRAY, F.POLYMORPHIC | F.DISCRIMINATOR, element=_poly_object("Element"), discriminator="_type"
    ),
    "an auto-increment INT64 key": Field("Id", MqlType.INT64, F.PRIMARY_KEY | F.AUTO_INCREMENT),
    "a sequential GUID key": Field("Id", MqlType.GUID, F.PRIMARY_KEY | F.SEQUENTIAL),
    "a pinned reference": Field("R", MqlType.INT64, NULLABLE | F.PINNED | F.REFERENCE),
    "a pending reference": Field(
        "R", MqlType.STRING, NULLABLE | F.REFERENCE, reference=Reference(0, "[A].[B]", "SetNull")
    ),
    "an enum": Field("E", MqlType.INT16, F.ENUM),
    "a named type with checks": Field("O", MqlType.OBJECT, F.NAMED_TYPE | F.OBJECT_CHECKS),
    "a computed column": Field("C", MqlType.INT32, NULLABLE | F.COMPUTED),
    "a defaulted field": Field("D", MqlType.STRING, F.DEFAULT),
    "an array of arrays of pins sets the flag on the inner array": Field(
        "All",
        MqlType.ARRAY,
        NULLABLE,
        element=Field(
            "Element",
            MqlType.ARRAY,
            F.REFERENCE | F.PINNED,
            element=Field("Element", MqlType.INT32, F.NONE),
            reference=Reference(5, None, ""),
        ),
    ),
}


def _nullable_poly_object() -> Field:
    element = _poly_object("Element")
    return Field(
        element.name,
        element.type,
        element.flags | NULLABLE,
        fields=element.fields,
        discriminator=element.discriminator,
        subtypes=element.subtypes,
    )


# An element is never NULL, so no element field at any depth sets the nullable flag, whatever its shape.
NULLABLE_ELEMENTS = {
    "a nullable element of an array of scalars": Field(
        "L", MqlType.ARRAY, NULLABLE, element=Field("Element", MqlType.INT32, NULLABLE)
    ),
    "a nullable element of an array of objects": Field(
        "L",
        MqlType.ARRAY,
        NULLABLE,
        element=Field("Element", MqlType.OBJECT, NULLABLE, fields=(Field("Sku", MqlType.STRING, F.NONE),)),
    ),
    "a nullable element of an array of arrays": Field(
        "M",
        MqlType.ARRAY,
        NULLABLE,
        element=Field("Element", MqlType.ARRAY, NULLABLE, element=Field("Element", MqlType.INT32, F.NONE)),
    ),
    "a nullable element of an inner array": Field(
        "M",
        MqlType.ARRAY,
        NULLABLE,
        element=Field("Element", MqlType.ARRAY, F.NONE, element=Field("Element", MqlType.INT32, NULLABLE)),
    ),
    "a nullable element of an array of pins": Field(
        "P", MqlType.ARRAY, NULLABLE | F.PINNED, element=Field("Element", MqlType.INT64, NULLABLE)
    ),
    "a nullable inner array of an array of arrays of pins": Field(
        "All",
        MqlType.ARRAY,
        NULLABLE,
        element=Field(
            "Element",
            MqlType.ARRAY,
            NULLABLE | F.REFERENCE | F.PINNED,
            element=Field("Element", MqlType.INT32, F.NONE),
            reference=Reference(5, None, ""),
        ),
    ),
    "a nullable element of an inner array of pins": Field(
        "All",
        MqlType.ARRAY,
        NULLABLE,
        element=Field(
            "Element",
            MqlType.ARRAY,
            F.REFERENCE | F.PINNED,
            element=Field("Element", MqlType.INT32, NULLABLE),
            reference=Reference(5, None, ""),
        ),
    ),
    "a nullable polymorphic element of an array": Field(
        "L", MqlType.ARRAY, F.POLYMORPHIC, element=_nullable_poly_object()
    ),
    "a nullable polymorphic element of an inner array": Field(
        "M",
        MqlType.ARRAY,
        F.NONE,
        element=Field("Element", MqlType.ARRAY, F.POLYMORPHIC, element=_nullable_poly_object()),
    ),
    "a nullable element of an object's array": Field(
        "O",
        MqlType.OBJECT,
        NULLABLE,
        fields=(Field("L", MqlType.ARRAY, F.NONE, element=Field("Element", MqlType.STRING, NULLABLE)),),
    ),
    "a nullable element of a subtype's array": Field(
        "O",
        MqlType.OBJECT,
        POLY,
        fields=(Field("_type", MqlType.STRING, F.NONE),),
        discriminator="_type",
        subtypes=(
            Subtype("X", (Field("L", MqlType.ARRAY, F.NONE, element=Field("Element", MqlType.BYTES, NULLABLE)),)),
        ),
    ),
}

MALFORMED = {
    "a nullable primary key": Field("Id", MqlType.INT32, F.PRIMARY_KEY | NULLABLE),
    "a DECIMAL primary key": Field("Id", MqlType.DECIMAL, F.PRIMARY_KEY),
    "an engine-managed primary key": Field("Id", MqlType.INT32, F.PRIMARY_KEY | F.ENGINE_MANAGED),
    "a defaulted primary key": Field("Id", MqlType.INT32, F.PRIMARY_KEY | F.DEFAULT),
    "auto-increment off a key": Field("Id", MqlType.INT32, F.AUTO_INCREMENT),
    "auto-increment on a GUID key": Field("Id", MqlType.GUID, F.PRIMARY_KEY | F.AUTO_INCREMENT),
    "sequential on an INT64 key": Field("Id", MqlType.INT64, F.PRIMARY_KEY | F.SEQUENTIAL),
    "both auto-increment and sequential": Field("Id", MqlType.INT64, F.PRIMARY_KEY | F.AUTO_INCREMENT | F.SEQUENTIAL),
    "a computed field with a default": Field("C", MqlType.INT32, F.COMPUTED | F.DEFAULT),
    "a computed pinned field": Field("C", MqlType.INT32, F.COMPUTED | F.PINNED),
    "a pinned field with a default": Field("P", MqlType.INT32, F.PINNED | F.DEFAULT),
    "a pinned reference that cascades": Field(
        "R", MqlType.INT64, F.PINNED | F.REFERENCE, reference=Reference(1, None, "Cascade")
    ),
    "SetNull on a field that is not nullable": Field(
        "R", MqlType.INT64, F.REFERENCE, reference=Reference(1, None, "SetNull")
    ),
    "an unknown remove action": Field("R", MqlType.INT64, F.REFERENCE, reference=Reference(1, None, "Drop")),
    "a pending reference without a target": Field("R", MqlType.INT64, F.REFERENCE, reference=Reference(0, " ", "")),
    "match full without a reference": Field("R", MqlType.INT64, F.MATCH_FULL),
    "a pinned DECIMAL": Field("P", MqlType.DECIMAL, F.PINNED),
    "a pinned array of DATETIME": Field(
        "P", MqlType.ARRAY, F.PINNED, element=Field("Element", MqlType.DATETIME, F.NONE)
    ),
    "an enum on a STRING": Field("E", MqlType.STRING, F.ENUM),
    "an enum with a named type": Field("E", MqlType.INT32, F.ENUM | F.NAMED_TYPE),
    "a named type on an INT32": Field("N", MqlType.INT32, F.NAMED_TYPE),
    "object checks on an ARRAY": Field(
        "C", MqlType.ARRAY, F.OBJECT_CHECKS, element=Field("Element", MqlType.INT32, F.NONE)
    ),
    "a discriminator on an INT32": Field("D", MqlType.INT32, F.DISCRIMINATOR, discriminator="x"),
    "a discriminator without the polymorphic flag": Field(
        "O", MqlType.OBJECT, F.DISCRIMINATOR, fields=(Field("_type", MqlType.STRING, F.NONE),), discriminator="_type"
    ),
    "a polymorphic object without subtypes": Field(
        "O",
        MqlType.OBJECT,
        F.POLYMORPHIC | F.DISCRIMINATOR,
        fields=(Field("_type", MqlType.STRING, F.NONE),),
        discriminator="_type",
    ),
    "a discriminator naming no STRING field": Field(
        "O",
        MqlType.OBJECT,
        POLY,
        fields=(Field("_type", MqlType.INT32, F.NONE),),
        discriminator="_type",
        subtypes=(Subtype("X", ()),),
    ),
    "a computed discriminator": Field(
        "O",
        MqlType.OBJECT,
        POLY,
        fields=(Field("_type", MqlType.STRING, F.COMPUTED),),
        discriminator="_type",
        subtypes=(Subtype("X", ()),),
    ),
    "an extension field repeating a base field": Field(
        "O",
        MqlType.OBJECT,
        POLY,
        fields=(Field("_type", MqlType.STRING, F.NONE),),
        discriminator="_type",
        subtypes=(Subtype("X", (Field("_TYPE", MqlType.INT32, F.NONE),)),),
    ),
    "subtypes repeating a value without regard to case": Field(
        "O",
        MqlType.OBJECT,
        POLY,
        fields=(Field("_type", MqlType.STRING, F.NONE),),
        discriminator="_type",
        subtypes=(Subtype("Car", ()), Subtype("CAR", ())),
    ),
    "an array of polymorphic objects without the flag": Field(
        "L", MqlType.ARRAY, F.NONE, element=_poly_object("Element")
    ),
    "a polymorphic array of INT32": Field(
        "L", MqlType.ARRAY, F.POLYMORPHIC, element=Field("Element", MqlType.INT32, F.NONE)
    ),
    "a polymorphic array repeating subtypes without a discriminator": Field(
        "L",
        MqlType.ARRAY,
        F.POLYMORPHIC | F.SUBTYPES,
        element=_poly_object("Element"),
        subtypes=(Subtype("X", (Field("B", MqlType.INT32, F.NONE),)),),
    ),
    "a polymorphic array repeating another discriminator": Field(
        "L", MqlType.ARRAY, F.POLYMORPHIC | F.DISCRIMINATOR, element=_poly_object("Element"), discriminator="A"
    ),
    "a blank name": Field(" ", MqlType.INT32, F.NONE),
    "a dotted name": Field("a.b", MqlType.INT32, F.NONE),
    "a name ending in []": Field("a[]", MqlType.INT32, F.NONE),
    "a name holding [": Field("a[b", MqlType.INT32, F.NONE),
    "a name holding ]": Field("a]b", MqlType.INT32, F.NONE),
    "a pinned element of an array of pins": Field(
        "P", MqlType.ARRAY, F.PINNED, element=Field("Element", MqlType.INT64, F.PINNED)
    ),
    "a pinned element of an array that is not pinned": Field(
        "P", MqlType.ARRAY, F.NONE, element=Field("Element", MqlType.INT64, F.PINNED)
    ),
    "a pinned array of arrays": Field(
        "P",
        MqlType.ARRAY,
        F.PINNED,
        element=Field("Element", MqlType.ARRAY, F.PINNED, element=Field("Element", MqlType.INT64, F.NONE)),
    ),
    "a VECTOR of no dimensions": Field("V", MqlType.VECTOR, F.NONE, dimensions=0),
    "a VECTOR of 32,769 dimensions": Field("V", MqlType.VECTOR, F.NONE, dimensions=32_769),
}


@pytest.mark.parametrize("field", VALID.values(), ids=VALID.keys())
def test_schema_the_page_allows_decodes(field: Field) -> None:
    schema = decode_result_schema(encode_schema((field,)))
    assert schema.fields[0].name == field.name


@pytest.mark.parametrize("field", MALFORMED.values(), ids=MALFORMED.keys())
def test_malformed_schema_is_refused(field: Field) -> None:
    with pytest.raises(ProtocolError):
        decode_result_schema(encode_schema((field,)))


@pytest.mark.parametrize("field", NULLABLE_ELEMENTS.values(), ids=NULLABLE_ELEMENTS.keys())
def test_an_element_flagged_nullable_is_refused_at_every_depth(field: Field) -> None:
    with pytest.raises(ProtocolError, match=r"element .* nullable flag"):
        decode_result_schema(encode_schema((field,)))


@pytest.mark.parametrize(
    ("schema", "row", "expected"),
    [
        pytest.param(
            "ff0101000000000001000f01000300416c6c0f08020700456c656d656e740100000700456c656d656e74050000000000",
            "0005000000020000001c000000020000000100000001000000000000000200000001000000000000000400000000000000",
            [[PinnedReference(1, 1), PinnedReference(2, 1)], []],
            id="INT32 keys",
        ),
        pytest.param(
            "ff0101000000000001000f01000300416c6c0f08020700456c656d656e740c00000700456c656d656e74060000000000",
            "0005000000020000001100000001000000010000006101000000000000000400000000000000",
            [[PinnedReference("a", 1)], []],
            id="STRING keys",
        ),
    ],
)
def test_an_array_of_arrays_of_pins_decodes_as_the_server_writes_it(
    schema: str, row: str, expected: list[list[PinnedReference]]
) -> None:
    """`COLLECT_ARRAY` over a pinned array: the outer ARRAY frames arrays, and its element ARRAY carries the pins."""
    decoded = decode_result_schema(bytes.fromhex(schema))
    (field,) = decoded.fields
    assert field.element is not None
    assert (field.pinned, field.element.pinned) == (False, True)
    assert RowDecoder(decoded).decode(bytes.fromhex(row))["All"] == expected


def test_names_repeating_without_regard_to_case_are_refused() -> None:
    fields = (Field("Name", MqlType.INT32, F.NONE), Field("NAME", MqlType.INT32, F.NONE))
    with pytest.raises(ProtocolError, match="repeats"):
        decode_result_schema(encode_schema(fields))


def test_names_differing_by_a_full_case_mapping_only_are_distinct() -> None:
    # U+00DF uppercases to "SS" in full case mapping but to itself in the simple mapping the server compares with.
    fields = (Field(chr(0xDF), MqlType.INT32, F.NONE), Field("SS", MqlType.INT32, F.NONE))
    assert len(decode_result_schema(encode_schema(fields)).fields) == 2


def test_nesting_past_depth_32_is_refused() -> None:
    field = Field("Leaf", MqlType.INT32, F.NONE)
    for _ in range(32):
        field = Field("Nest", MqlType.OBJECT, F.NONE, fields=(field,))
    decode_result_schema(encode_schema((field,)))
    with pytest.raises(ProtocolError, match="depth 32"):
        decode_result_schema(encode_schema((Field("Top", MqlType.OBJECT, F.NONE, fields=(field,)),)))


def _header(flags: int, fields: bytes, count: int) -> bytes:
    return b"\xff\x01" + struct.pack("<iH", 1, flags) + struct.pack("<h", count) + fields


@pytest.mark.parametrize(
    ("payload", "message"),
    [
        (b"\xfe\x01" + bytes(8), "magic"),
        (b"\xff\x02" + bytes(8), "format version"),
        (b"\xff\x01" + struct.pack("<iH", -1, 0) + b"\x00\x00", "negative schema version"),
        (b"\xff\x01" + struct.pack("<iH", 1, 0x0002) + b"\x00\x00", "undefined collection flags"),
        (b"\xff\x01" + struct.pack("<iH", 1, 0x0010) + b"\x00\x00", "undefined collection flags"),
        (_header(0, b"", 0) + b"\x00", "after its last field"),
        (_header(0, b"", -1), "field count"),
        (_header(0x0008, b"", 0), "CreatedBy marker"),
    ],
)
def test_malformed_header_is_refused(payload: bytes, message: str) -> None:
    with pytest.raises(ProtocolError, match=message):
        decode_result_schema(payload)


def test_extended_flags_mark_the_created_by_field() -> None:
    field = b"\x0d" + struct.pack("<H", 1) + b"\x01" + b"\x09\x00CreatedBy"
    schema = decode_result_schema(_header(0x0008, field, 1))
    assert schema.fields[0].created_by
    on_string = b"\x0c" + struct.pack("<H", 1) + b"\x01" + b"\x01\x00S"
    with pytest.raises(ProtocolError, match="CreatedBy"):
        decode_result_schema(_header(0x0008, on_string, 1))


def _read_sources(reads: bytes, read_count: int, entries: bytes, entry_count: int) -> bytes:
    return struct.pack("<H", read_count) + reads + struct.pack("<H", entry_count) + entries


_FIELDS = encode_field(Field("Id", MqlType.INT32, F.NONE)) + encode_field(
    Field("Meta", MqlType.OBJECT, F.NONE, fields=(Field("ValidFrom", MqlType.DATETIME, NULLABLE),))
)
_CURRENT = b"\x00" + struct.pack("<i", 5) + b"\x00" + b"\x00"


def _path(*ordinals: int) -> bytes:
    return bytes((len(ordinals),)) + b"".join(struct.pack("<H", ordinal) for ordinal in ordinals)


def _row_entry(read: int, *ordinals: int) -> bytes:
    return _path(*ordinals) + b"\x00" + struct.pack("<H", read)


@pytest.mark.parametrize(
    ("sources", "valid"),
    [
        pytest.param(_read_sources(_CURRENT, 1, _row_entry(0, 0) + _row_entry(0, 1, 0), 2), True, id="canonical"),
        pytest.param(
            _read_sources(b"\x00" + struct.pack("<i", 5) + _path(1, 0) + b"\x00", 1, _row_entry(0, 0), 1),
            True,
            id="a ValidFrom path to a DATETIME",
        ),
        pytest.param(
            _read_sources(b"\x00" + struct.pack("<i", 5) + _path(0) + b"\x00", 1, _row_entry(0, 0), 1),
            False,
            id="a ValidFrom path to an INT32",
        ),
        pytest.param(
            _read_sources(_CURRENT, 1, _row_entry(0, 1, 0) + _row_entry(0, 0), 2), False, id="entries out of order"
        ),
        pytest.param(_read_sources(_CURRENT, 1, _row_entry(0, 1) + _row_entry(0, 1, 0), 2), False, id="nested paths"),
        pytest.param(_read_sources(_CURRENT * 2, 2, _row_entry(0, 0), 1), False, id="a read no entry names"),
        pytest.param(
            _read_sources(
                _CURRENT + b"\x00" + struct.pack("<i", 6) + b"\x00\x00", 2, _row_entry(1, 0) + _row_entry(0, 1), 2
            ),
            False,
            id="reads not numbered in first-use order",
        ),
        pytest.param(_read_sources(_CURRENT * 2, 2, _row_entry(0, 0) + _row_entry(1, 1), 2), False, id="equal reads"),
        pytest.param(_read_sources(_CURRENT, 1, _row_entry(0, 0, 0), 1), False, id="a path through an INT32"),
        pytest.param(_read_sources(_CURRENT, 1, _row_entry(0, 2), 1), False, id="an ordinal past its level"),
        pytest.param(_read_sources(_CURRENT, 1, _row_entry(1, 0), 1), False, id="a read index past the reads"),
        pytest.param(
            _read_sources(b"\x02" + struct.pack("<iqq", 5, 10, 10) + b"\x00\x00", 1, _row_entry(0, 0), 1),
            False,
            id="a range that does not start before it ends",
        ),
        pytest.param(
            _read_sources(_CURRENT, 1, _path(0) + b"\x01" + struct.pack("<HHH", 2, 0, 0), 1),
            False,
            id="computed reads not ascending",
        ),
    ],
)
def test_read_sources_must_be_canonical_and_fit_their_schema(sources: bytes, valid: bool) -> None:
    payload = _header(0x0004, _FIELDS, 2) + sources
    if valid:
        assert decode_result_schema(payload).read_sources is not None
    else:
        with pytest.raises(ProtocolError):
            decode_result_schema(payload)


@pytest.mark.parametrize(
    ("left", "right", "same"),
    [
        pytest.param("\u01c6", "\u01c4", True, id="dz digraphs"),
        pytest.param("\u01c5", "\u01c4", True, id="titlecase dz"),
        pytest.param("\u03c2", "\u03a3", True, id="final sigma"),
        pytest.param("\u03c3", "\u03a3", True, id="sigma"),
        pytest.param("\u1fb3", "\u1fbc", True, id="alpha with ypogegrammeni"),
        pytest.param("\u0131", "I", False, id="dotless i kept"),
        pytest.param("\u0131", "i", False, id="dotless i is not i"),
        pytest.param("\u017f", "S", False, id="long s kept"),
        pytest.param("\u212a", "k", False, id="kelvin sign"),
        pytest.param("\u00df", "SS", False, id="sharp s"),
        pytest.param("\u0130", "i", False, id="dotted capital i"),
        pytest.param("caf\u00e9", "CAF\u00c9", True, id="latin letters"),
    ],
)
def test_names_compare_by_simple_uppercase_mapping(left: str, right: str, same: bool) -> None:
    assert (fold_case(left) == fold_case(right)) is same


@pytest.mark.parametrize(
    "character",
    ["\u001c", "\u001d", "\u001e", "\u001f", "\u200b", "\ufeff"],
)
def test_only_unicode_white_space_is_blank(character: str) -> None:
    assert not is_blank(character)
    assert is_blank("\u0009\u000d \u0085\u00a0\u1680\u2000\u200a\u2028\u2029\u202f\u205f\u3000")


def test_the_embedded_name_case_table_is_the_repositorys() -> None:
    """The simple uppercase mappings names compare by are `unicode/name-case-16.0.0.txt`, mapping for mapping."""
    source = pathlib.Path(__file__).resolve().parents[3] / "unicode" / "name-case-16.0.0.txt"
    lines = [line for line in source.read_text(encoding="utf-8").splitlines() if line and not line.startswith("#")]
    expected = {int(code, 16): int(upper, 16) for code, upper in (line.split(";") for line in lines)}
    assert expected == NAME_CASE
    assert len(NAME_CASE) == 1475
    assert fold_case(chr(0x019B)) == chr(0xA7DC)
    assert fold_case(chr(0x10D70)) == chr(0x10D50)
