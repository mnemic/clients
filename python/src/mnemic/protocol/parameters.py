# SPDX-License-Identifier: Apache-2.0
"""Parameter tags: the type byte and value bytes of each parameter an `ExecuteMql` carries, and of change keys.

A Python value binds by its type: `None` as NULL, `bool` as `BOOL` (before `int`, which `bool` subclasses), `int` as
`INT64` (or, beyond the `INT64` range, as a `DECIMAL` of scale 0 when it fits one), `float` as `FLOAT64`, `str` as
`STRING`, a bytes-like value as `BYTES`, `decimal.Decimal` as `DECIMAL` with its scale, `uuid.UUID` as `GUID`,
`DateTime` or an aware `datetime.datetime` as `DATETIME` (a naive one is refused), `datetime.date` as `DATEONLY`
(after `datetime`, which subclasses it), `TimeOnly` or a naive `datetime.time` as `TIMEONLY`, and `array('f')` as
`VECTOR`. `Typed` names the type where the Python type does not.
"""

from __future__ import annotations

import array
import datetime as _dt
import decimal
import enum
import operator
import struct
import uuid
from collections.abc import Mapping
from typing import Final, SupportsIndex

from mnemic.protocol import _values
from mnemic.protocol._wire import Reader, encode_text, malformed
from mnemic.types import DateTime, MqlType, TimeOnly, Typed

__all__ = [
    "MAX_PARAMETERS",
    "TAG_TYPES",
    "ParameterTag",
    "decode_value",
    "encode_parameters",
    "encode_value",
]

MAX_PARAMETERS: Final = 0xFFFF
MAX_NAME_BYTES: Final = 0xFF


class ParameterTag(enum.IntEnum):
    """The type tag of a parameter, and of a change notification's typed key."""

    NULL = 0
    STRING = 1
    INT32 = 2
    INT64 = 3
    FLOAT64 = 4
    BOOL = 5
    GUID = 6
    DATETIME = 7
    BYTES = 8
    DATEONLY = 9
    TIMEONLY = 10
    DECIMAL = 11
    INT8 = 12
    INT16 = 13
    VECTOR = 14


TAG_TYPES: Final[dict[int, MqlType | None]] = {
    ParameterTag.NULL: None,
    ParameterTag.STRING: MqlType.STRING,
    ParameterTag.INT32: MqlType.INT32,
    ParameterTag.INT64: MqlType.INT64,
    ParameterTag.FLOAT64: MqlType.FLOAT64,
    ParameterTag.BOOL: MqlType.BOOL,
    ParameterTag.GUID: MqlType.GUID,
    ParameterTag.DATETIME: MqlType.DATETIME,
    ParameterTag.BYTES: MqlType.BYTES,
    ParameterTag.DATEONLY: MqlType.DATEONLY,
    ParameterTag.TIMEONLY: MqlType.TIMEONLY,
    ParameterTag.DECIMAL: MqlType.DECIMAL,
    ParameterTag.INT8: MqlType.INT8,
    ParameterTag.INT16: MqlType.INT16,
    ParameterTag.VECTOR: MqlType.VECTOR,
}
"""The MQL type each tag gives its parameter; NULL has none."""

_INT_RANGES: Final = {
    MqlType.INT8: (ParameterTag.INT8, -(1 << 7), (1 << 7) - 1, struct.Struct("<b")),
    MqlType.INT16: (ParameterTag.INT16, -(1 << 15), (1 << 15) - 1, struct.Struct("<h")),
    MqlType.INT32: (ParameterTag.INT32, -(1 << 31), (1 << 31) - 1, struct.Struct("<i")),
    MqlType.INT64: (ParameterTag.INT64, -(1 << 63), (1 << 63) - 1, struct.Struct("<q")),
}
_I64: Final = struct.Struct("<q")
_I32: Final = struct.Struct("<i")
_MAX_LENGTH: Final = 0x7FFFFFFF


def _length_prefixed(data: bytes, what: str) -> bytes:
    if len(data) > _MAX_LENGTH:
        raise ValueError(f"{what} is {len(data)} bytes, more than a 32-bit length holds.")
    return _I32.pack(len(data)) + data


def _encode_string(value: str) -> bytes:
    return _length_prefixed(encode_text(value, "A STRING parameter"), "A STRING parameter")


def _encode_int(value: int) -> tuple[int, bytes]:
    if -(1 << 63) <= value < (1 << 63):
        return ParameterTag.INT64, _I64.pack(value)
    if abs(value) <= _values.MAX_DECIMAL_MANTISSA:
        return ParameterTag.DECIMAL, _values.encode_decimal(decimal.Decimal(value))
    raise ValueError(f"{value} is outside both the INT64 and the DECIMAL range.")


def encode_value(value: object) -> tuple[int, bytes]:
    """The tag and value bytes a Python value binds as; a value no tag carries exactly is refused."""
    if value is None:
        return ParameterTag.NULL, b""
    if isinstance(value, Typed):
        return _encode_typed(value.type, value.value)
    if isinstance(value, bool):
        return ParameterTag.BOOL, b"\x01" if value else b"\x00"
    if isinstance(value, int):
        return _encode_int(value)
    if isinstance(value, float):
        return ParameterTag.FLOAT64, _values.encode_float64(value)
    if isinstance(value, str):
        return ParameterTag.STRING, _encode_string(value)
    if isinstance(value, (bytes, bytearray, memoryview)):
        return ParameterTag.BYTES, _length_prefixed(bytes(value), "A BYTES parameter")
    if isinstance(value, decimal.Decimal):
        return ParameterTag.DECIMAL, _values.encode_decimal(value)
    if isinstance(value, uuid.UUID):
        return ParameterTag.GUID, value.bytes
    if isinstance(value, DateTime):
        return ParameterTag.DATETIME, _values.encode_datetime(value)
    if isinstance(value, _dt.datetime):
        return ParameterTag.DATETIME, _values.encode_datetime(DateTime.from_datetime(value))
    if isinstance(value, _dt.date):
        return ParameterTag.DATEONLY, _values.encode_date(value)
    if isinstance(value, TimeOnly):
        return ParameterTag.TIMEONLY, _values.encode_time(value)
    if isinstance(value, _dt.time):
        return ParameterTag.TIMEONLY, _values.encode_time(TimeOnly.from_time(value))
    if isinstance(value, array.array):
        return ParameterTag.VECTOR, _I32.pack(len(value)) + _values.encode_vector(value)
    raise TypeError(
        f"A {type(value).__name__} has no MQL parameter encoding. Objects, arrays and pinned references are written "
        "in the statement's text, with parameters for their scalars; mnemic.Typed names a type explicitly."
    )


def _encode_typed(mql_type: MqlType, value: object) -> tuple[int, bytes]:
    if value is None:
        return ParameterTag.NULL, b""
    if not isinstance(mql_type, MqlType):
        raise TypeError(f"Typed needs an MqlType, not {mql_type!r}.")
    if mql_type in _INT_RANGES:
        if isinstance(value, SupportsIndex) and not isinstance(value, bool):
            number = operator.index(value)
            tag, low, high, packer = _INT_RANGES[mql_type]
            if not low <= number <= high:
                raise ValueError(f"{number} is outside the {mql_type.name} range {low} to {high}.")
            return tag, packer.pack(number)
    elif mql_type is MqlType.FLOAT64 or mql_type is MqlType.FLOAT32:
        if isinstance(value, (int, float)) and not isinstance(value, bool):
            real = float(value)
            if isinstance(value, int) and real != value:
                raise ValueError(f"{value} is not exactly a {mql_type.name}.")
            if mql_type is MqlType.FLOAT32:
                # No tag carries a FLOAT32: the FLOAT64 that holds the same value exactly stands for it.
                real = _values.float32_value(real)
            return ParameterTag.FLOAT64, _values.encode_float64(real)
    elif mql_type is MqlType.DECIMAL:
        if isinstance(value, decimal.Decimal):
            return ParameterTag.DECIMAL, _values.encode_decimal(value)
        if isinstance(value, int) and not isinstance(value, bool):
            return ParameterTag.DECIMAL, _values.encode_decimal(decimal.Decimal(value))
    elif mql_type is MqlType.BOOL:
        if isinstance(value, bool):
            return ParameterTag.BOOL, b"\x01" if value else b"\x00"
    elif mql_type is MqlType.STRING:
        if isinstance(value, str):
            return ParameterTag.STRING, _encode_string(value)
    elif mql_type is MqlType.BYTES:
        if isinstance(value, (bytes, bytearray, memoryview)):
            return ParameterTag.BYTES, _length_prefixed(bytes(value), "A BYTES parameter")
    elif mql_type is MqlType.GUID:
        if isinstance(value, uuid.UUID):
            return ParameterTag.GUID, value.bytes
    elif mql_type is MqlType.DATETIME:
        if isinstance(value, DateTime):
            return ParameterTag.DATETIME, _values.encode_datetime(value)
        if isinstance(value, _dt.datetime):
            return ParameterTag.DATETIME, _values.encode_datetime(DateTime.from_datetime(value))
    elif mql_type is MqlType.DATEONLY:
        if isinstance(value, _dt.date) and not isinstance(value, _dt.datetime):
            return ParameterTag.DATEONLY, _values.encode_date(value)
    elif mql_type is MqlType.TIMEONLY:
        if isinstance(value, TimeOnly):
            return ParameterTag.TIMEONLY, _values.encode_time(value)
        if isinstance(value, _dt.time):
            return ParameterTag.TIMEONLY, _values.encode_time(TimeOnly.from_time(value))
    elif mql_type is MqlType.VECTOR:
        if isinstance(value, array.array):
            return ParameterTag.VECTOR, _I32.pack(len(value)) + _values.encode_vector(value)
    else:
        raise TypeError(
            f"{mql_type.name} has no parameter encoding: write it as MQL text, with parameters for its scalars."
        )
    raise TypeError(f"A {type(value).__name__} cannot be bound as {mql_type.name} exactly.")


def encode_parameters(parameters: Mapping[str, object] | None) -> bytes:
    """The `paramCount` and parameter entries of an `ExecuteMql` body."""
    if not parameters:
        return b"\x00\x00"
    if len(parameters) > MAX_PARAMETERS:
        raise ValueError(f"A request carries at most 65,535 parameters, not {len(parameters)}.")
    parts = [struct.pack("<H", len(parameters))]
    for name, value in parameters.items():
        encoded_name = encode_text(name, "A parameter name")
        if len(encoded_name) > MAX_NAME_BYTES:
            raise ValueError(f"The parameter name {name!r} is {len(encoded_name)} bytes of UTF-8, above 255.")
        try:
            tag, data = encode_value(value)
        except (TypeError, ValueError) as error:
            raise type(error)(f"Parameter @{name}: {error}") from error
        parts.append(bytes((len(encoded_name),)))
        parts.append(encoded_name)
        parts.append(bytes((tag,)))
        parts.append(data)
    return b"".join(parts)


def decode_value(tag: int, reader: Reader) -> object:
    """Read the value bytes of `tag` from `reader`, with every range rule of the tag's type."""
    if tag == ParameterTag.NULL:
        return None
    if tag == ParameterTag.STRING:
        return reader.text_i32("a STRING value")
    if tag == ParameterTag.INT32:
        return reader.i32("an INT32 value")
    if tag == ParameterTag.INT64:
        return reader.i64("an INT64 value")
    if tag == ParameterTag.FLOAT64:
        return _values.decode_float64(reader.take(8, "a FLOAT64 value"), 0)
    if tag == ParameterTag.BOOL:
        return reader.marker("a BOOL value")
    if tag == ParameterTag.GUID:
        return reader.guid("a GUID value")
    if tag == ParameterTag.DATETIME:
        return _values.decode_datetime(reader.take(10, "a DATETIME value"), 0, "a DATETIME value")
    if tag == ParameterTag.BYTES:
        return reader.bytes_i32("a BYTES value")
    if tag == ParameterTag.DATEONLY:
        return _values.decode_date(reader.take(4, "a DATEONLY value"), 0, "a DATEONLY value")
    if tag == ParameterTag.TIMEONLY:
        return _values.decode_time(reader.take(8, "a TIMEONLY value"), 0, "a TIMEONLY value")
    if tag == ParameterTag.DECIMAL:
        return _values.decode_decimal(reader.take(16, "a DECIMAL value"), 0, "a DECIMAL value")
    if tag == ParameterTag.INT8:
        value = reader.u8("an INT8 value")
        return value - 256 if value > 127 else value
    if tag == ParameterTag.INT16:
        return reader.i16("an INT16 value")
    if tag == ParameterTag.VECTOR:
        count = reader.i32("a VECTOR dimension")
        if not 1 <= count <= _values.MAX_VECTOR_DIMENSIONS:
            malformed(f"A VECTOR value has {count} components, outside 1 to 32,768.")
        return _values.decode_vector(reader.take(4 * count, "a VECTOR value"), 0, count, "a VECTOR value")
    malformed(f"{tag} is no parameter tag.")
