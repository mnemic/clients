# SPDX-License-Identifier: Apache-2.0
"""The bytes of each scalar MQL type, in both directions, with every range rule the values page sets."""

from __future__ import annotations

import array
import datetime as _dt
import decimal
import math
import struct
import sys
import uuid
from typing import Final

from mnemic.protocol._wire import malformed
from mnemic.types import MAX_TICKS, TICKS_PER_DAY, DateTime, TimeOnly

_F32: Final = struct.Struct("<f")
_F64: Final = struct.Struct("<d")
_DECIMAL: Final = struct.Struct("<IIII")
_DATETIME: Final = struct.Struct("<qh")
_I32: Final = struct.Struct("<i")
_I64: Final = struct.Struct("<q")

MAX_DECIMAL_MANTISSA: Final = (1 << 96) - 1
MAX_DECIMAL_SCALE: Final = 28
MAX_DAY: Final = 3_652_058
"""9999-12-31 as days since 0001-01-01."""
MAX_VECTOR_DIMENSIONS: Final = 32_768

_DECIMAL_RESERVED: Final = 0x7F00FFFF
_LITTLE_ENDIAN: Final = sys.byteorder == "little"

if array.array("f").itemsize != 4:  # pragma: no cover - every CPython platform has a 32-bit C float
    raise ImportError("mnemic needs array.array('f') to hold IEEE 754 binary32 values.")


# DECIMAL


def decode_decimal(data: bytes, start: int, what: str) -> decimal.Decimal:
    lo, mid, hi, flags = _DECIMAL.unpack_from(data, start)
    if flags & _DECIMAL_RESERVED:
        malformed(f"{what}: a DECIMAL sets a reserved flag bit.")
    scale = (flags >> 16) & 0xFF
    if scale > MAX_DECIMAL_SCALE:
        malformed(f"{what}: a DECIMAL has the scale {scale}, above 28.")
    mantissa = (hi << 64) | (mid << 32) | lo
    # Text is read exactly, whatever the context's precision; the exponent keeps the scale, trailing zeros included.
    return decimal.Decimal(f"{'-' if flags >> 31 else ''}{mantissa}E-{scale}")


def encode_decimal(value: decimal.Decimal) -> bytes:
    """The 16 bytes of a `DECIMAL`, keeping the scale; a value outside the type's range is refused, never rounded."""
    sign, digits, exponent = value.as_tuple()
    if not isinstance(exponent, int):
        raise ValueError(f"A DECIMAL is finite; {value} is not.")
    mantissa = int("".join(map(str, digits))) if digits else 0
    if exponent > 0:
        mantissa *= 10**exponent
        scale = 0
    else:
        scale = -exponent
    if scale > MAX_DECIMAL_SCALE:
        raise ValueError(f"A DECIMAL has at most 28 digits after the point; {value} has {scale}. Quantize it first.")
    if mantissa > MAX_DECIMAL_MANTISSA:
        raise ValueError(f"{value} does not fit a DECIMAL, whose unscaled value is below 2**96.")
    flags = (scale << 16) | (sign << 31)
    return _DECIMAL.pack(mantissa & 0xFFFFFFFF, (mantissa >> 32) & 0xFFFFFFFF, mantissa >> 64, flags)


# Floating point


def float32_value(value: float) -> float:
    """The `FLOAT32` value a float holds exactly; a float that is not one is refused."""
    if math.isnan(value):
        return value
    try:
        rounded: float = _F32.unpack(_F32.pack(value))[0]
    except OverflowError as error:
        raise ValueError(f"{value!r} is outside the FLOAT32 range.") from error
    if rounded != value:
        raise ValueError(f"{value!r} is not exactly a FLOAT32; round it with struct or array('f') first.")
    return value


# DATETIME, DATEONLY, TIMEONLY


def decode_datetime(data: bytes, start: int, what: str) -> DateTime:
    ticks, offset = _DATETIME.unpack_from(data, start)
    try:
        return DateTime(ticks, offset)
    except ValueError:
        malformed(f"{what}: a DATETIME is outside its range.")


def encode_datetime(value: DateTime) -> bytes:
    return _DATETIME.pack(value.utc_ticks, value.offset_minutes)


def decode_date(data: bytes, start: int, what: str) -> _dt.date:
    day: int = _I32.unpack_from(data, start)[0]
    if not 0 <= day <= MAX_DAY:
        malformed(f"{what}: a DATEONLY day number {day} is outside 0 to {MAX_DAY}.")
    return _dt.date.fromordinal(day + 1)


def encode_date(value: _dt.date) -> bytes:
    return _I32.pack(value.toordinal() - 1)


def decode_time(data: bytes, start: int, what: str) -> TimeOnly:
    ticks: int = _I64.unpack_from(data, start)[0]
    if not 0 <= ticks < TICKS_PER_DAY:
        malformed(f"{what}: a TIMEONLY of {ticks} ticks is outside 0 to {TICKS_PER_DAY - 1}.")
    return TimeOnly(ticks)


def encode_time(value: TimeOnly) -> bytes:
    return _I64.pack(value.ticks)


def check_ticks(ticks: int, what: str) -> int:
    if not 0 <= ticks <= MAX_TICKS:
        malformed(f"{what}: the instant {ticks} is outside 0 to {MAX_TICKS} ticks.")
    return ticks


# GUID


def decode_guid(data: bytes, start: int) -> uuid.UUID:
    return uuid.UUID(bytes=data[start : start + 16])


# VECTOR


def decode_vector(data: bytes, start: int, count: int, what: str) -> array.array[float]:
    """`count` finite binary32 components, little-endian."""
    vector = array.array("f")
    vector.frombytes(data[start : start + 4 * count])
    if not _LITTLE_ENDIAN:  # pragma: no cover - big-endian hosts
        vector.byteswap()
    for component in vector:
        if not math.isfinite(component):
            malformed(f"{what}: a VECTOR component is NaN or infinite.")
    return vector


def encode_vector(value: array.array[float]) -> bytes:
    """The components of an `array('f')`, which must be 1 to 32,768 finite values."""
    if value.typecode != "f":
        raise TypeError(f"A VECTOR binds an array('f') of binary32 components, not array({value.typecode!r}).")
    if not 1 <= len(value) <= MAX_VECTOR_DIMENSIONS:
        raise ValueError(f"A VECTOR has 1 to 32,768 components, not {len(value)}.")
    for component in value:
        if not math.isfinite(component):
            raise ValueError("A VECTOR component is finite; NaN and the infinities are refused.")
    if _LITTLE_ENDIAN:
        return value.tobytes()
    swapped = array.array("f", value)  # pragma: no cover - big-endian hosts
    swapped.byteswap()  # pragma: no cover
    return swapped.tobytes()  # pragma: no cover


def decode_float32(data: bytes, start: int) -> float:
    value: float = _F32.unpack_from(data, start)[0]
    return value


def decode_float64(data: bytes, start: int) -> float:
    value: float = _F64.unpack_from(data, start)[0]
    return value


def encode_float64(value: float) -> bytes:
    return _F64.pack(value)
