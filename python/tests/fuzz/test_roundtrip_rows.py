# SPDX-License-Identifier: Apache-2.0
"""Drawn schemas and rows: every row a server could write for a schema decodes back to exactly its values.

Hypothesis draws a level of fields (scalars, vectors, nested objects, arrays of every element kind, pinned keys and
pinned arrays, polymorphic objects) and a row of values for it; the test-side encoder writes them as the pages lay
them out, and the decoders must return the same schema and the same values, bit for bit.
"""

from __future__ import annotations

import array
import datetime as dt
import decimal
from typing import Any

from hypothesis import HealthCheck, given, settings
from hypothesis import strategies as st

from mnemic.protocol.rows import RowDecoder
from mnemic.protocol.schema import Field, FieldFlags, Subtype, decode_result_schema
from mnemic.types import MAX_TICKS, TICKS_PER_DAY, DateTime, MqlType, PinnedReference, TimeOnly
from support.encode import encode_document, encode_schema
from support.kit import same

ROUNDTRIP = settings(
    max_examples=300,
    deadline=dt.timedelta(seconds=2),
    suppress_health_check=[HealthCheck.too_slow, HealthCheck.data_too_large],
)

_SCALARS = [
    MqlType.BOOL,
    MqlType.INT8,
    MqlType.INT16,
    MqlType.INT32,
    MqlType.INT64,
    MqlType.FLOAT32,
    MqlType.FLOAT64,
    MqlType.DECIMAL,
    MqlType.GUID,
    MqlType.DATETIME,
    MqlType.DATEONLY,
    MqlType.TIMEONLY,
    MqlType.STRING,
    MqlType.BYTES,
]
_KEYS = [MqlType.INT8, MqlType.INT16, MqlType.INT32, MqlType.INT64, MqlType.GUID, MqlType.STRING, MqlType.BYTES]


def _int(bits: int) -> st.SearchStrategy[int]:
    return st.integers(-(1 << (bits - 1)), (1 << (bits - 1)) - 1)


@st.composite
def _decimal(draw: st.DrawFn) -> decimal.Decimal:
    mantissa = draw(st.integers(0, (1 << 96) - 1))
    scale = draw(st.integers(0, 28))
    sign = "-" if draw(st.booleans()) else ""
    return decimal.Decimal(f"{sign}{mantissa}E-{scale}")


@st.composite
def _datetime(draw: st.DrawFn) -> DateTime:
    offset = draw(st.integers(-840, 840))
    low = max(0, -offset * 600_000_000)
    high = min(MAX_TICKS, MAX_TICKS - offset * 600_000_000)
    return DateTime(draw(st.integers(low, high)), offset)


def _scalar_values(mql_type: MqlType) -> st.SearchStrategy[Any]:
    match mql_type:
        case MqlType.BOOL:
            return st.booleans()
        case MqlType.INT8:
            return _int(8)
        case MqlType.INT16:
            return _int(16)
        case MqlType.INT32:
            return _int(32)
        case MqlType.INT64:
            return _int(64)
        case MqlType.FLOAT32:
            return st.floats(width=32, allow_nan=True, allow_infinity=True)
        case MqlType.FLOAT64:
            return st.floats(allow_nan=True, allow_infinity=True)
        case MqlType.DECIMAL:
            return _decimal()
        case MqlType.GUID:
            return st.uuids()
        case MqlType.DATETIME:
            return _datetime()
        case MqlType.DATEONLY:
            return st.dates(dt.date(1, 1, 1), dt.date(9999, 12, 31))
        case MqlType.TIMEONLY:
            return st.integers(0, TICKS_PER_DAY - 1).map(TimeOnly)
        case MqlType.STRING:
            return st.text(max_size=12)
        case MqlType.BYTES:
            return st.binary(max_size=12)
    raise AssertionError(mql_type)


def _named(index: int) -> str:
    return f"F{index}"


@st.composite
def _field(draw: st.DrawFn, name: str, depth: int, *, element: bool = False) -> Field:
    # An array's element field is never nullable, since no element is ever NULL.
    nullable = FieldFlags.NULLABLE if not element and draw(st.booleans()) else FieldFlags.NONE
    choices = ["scalar", "vector", "pinned"]
    if depth < 3:
        choices += ["object", "array", "pinned array", "polymorphic"]
    kind = draw(st.sampled_from(choices))
    if kind == "scalar":
        return Field(name, draw(st.sampled_from(_SCALARS)), nullable)
    if kind == "vector":
        return Field(name, MqlType.VECTOR, nullable, dimensions=draw(st.integers(1, 4)))
    if kind == "pinned":
        return Field(name, draw(st.sampled_from(_KEYS)), nullable | FieldFlags.PINNED)
    if kind == "object":
        return Field(name, MqlType.OBJECT, nullable, fields=draw(_level(depth + 1, max_size=3)))
    if kind == "array":
        # An element field is pinned only where it is itself an ARRAY, the inner array of an array of arrays of pins.
        item = draw(
            _field("Element", depth + 1, element=True).filter(
                lambda field: not field.pinned or field.type is MqlType.ARRAY
            )
        )
        # An ARRAY sets the polymorphic flag exactly when its element is a polymorphic OBJECT.
        polymorphic = FieldFlags.POLYMORPHIC if item.type is MqlType.OBJECT and item.polymorphic else FieldFlags.NONE
        return Field(name, MqlType.ARRAY, nullable | polymorphic, element=item)
    if kind == "pinned array":
        return Field(
            name,
            MqlType.ARRAY,
            nullable | FieldFlags.PINNED,
            element=Field("Element", draw(st.sampled_from(_KEYS)), FieldFlags.NONE),
        )
    base = (Field("_type", MqlType.STRING, FieldFlags.NONE), *draw(_level(depth + 1, max_size=2, start=1)))
    count = draw(st.integers(1, 3))
    subtypes = tuple(
        Subtype(f"Sub{index}", draw(_level(depth + 1, max_size=2, start=10 + 10 * index))) for index in range(count)
    )
    flags = nullable | FieldFlags.POLYMORPHIC | FieldFlags.DISCRIMINATOR | FieldFlags.SUBTYPES
    return Field(name, MqlType.OBJECT, flags, fields=base, discriminator="_type", subtypes=subtypes)


def _level(depth: int, max_size: int, start: int = 0) -> st.SearchStrategy[tuple[Field, ...]]:
    return st.integers(0, max_size).flatmap(
        lambda count: st.tuples(*(_field(_named(start + index), depth) for index in range(count)))
    )


@st.composite
def _value(draw: st.DrawFn, field: Field) -> Any:
    if field.nullable and draw(st.booleans()):
        return None
    if field.type is MqlType.ARRAY:
        assert field.element is not None
        element = field.element
        if field.pinned:
            return draw(st.lists(_pin(element.type), max_size=3))
        return draw(st.lists(_value(element), max_size=3))
    if field.pinned:
        return draw(_pin(field.type))
    if field.type is MqlType.VECTOR:
        assert field.dimensions is not None
        components = st.floats(width=32, allow_nan=False, allow_infinity=False)
        return array.array("f", draw(st.lists(components, min_size=field.dimensions, max_size=field.dimensions)))
    if field.type is MqlType.OBJECT:
        value = {nested.name: draw(_value(nested)) for nested in field.fields}
        if field.polymorphic:
            subtype = draw(st.sampled_from(field.subtypes))
            value["_type"] = subtype.value
            value.update({extension.name: draw(_value(extension)) for extension in subtype.fields})
        return value
    return draw(_scalar_values(field.type))


def _pin(key_type: MqlType) -> st.SearchStrategy[PinnedReference]:
    return st.builds(PinnedReference, _scalar_values(key_type), st.integers(0, (1 << 63) - 1))


@ROUNDTRIP
@given(data=st.data())
def test_drawn_rows_decode_to_their_values(data: st.DataObject) -> None:
    fields = data.draw(_level(0, max_size=5))
    schema = decode_result_schema(encode_schema(fields))
    assert schema.fields == fields
    values = [data.draw(_value(field)) for field in fields]
    row = RowDecoder(schema).decode(encode_document(fields, values))
    assert len(row) == len(values)
    for field, decoded, value in zip(fields, row, values, strict=True):
        assert same(decoded, value), (field, decoded, value)
