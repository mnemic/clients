# SPDX-License-Identifier: Apache-2.0
"""Exact values and the binding rules: what each Python value binds as, and every conversion that would lose."""

from __future__ import annotations

import array
import datetime as dt
import decimal
import uuid

import pytest

from mnemic.protocol._values import decode_decimal, encode_decimal
from mnemic.protocol.parameters import ParameterTag, encode_parameters, encode_value
from mnemic.types import MAX_TICKS, DateTime, MqlType, TimeOnly, Typed

# DATETIME


def test_datetime_keeps_ticks_and_offset_and_compares_by_instant() -> None:
    value = DateTime.fromisoformat("2024-06-15T10:30:45.1234567+02:00")
    assert value.utc_ticks == 638540370451234567
    assert value.offset_minutes == 120
    assert value.isoformat() == "2024-06-15T10:30:45.1234567+02:00"
    same_instant = DateTime.fromisoformat("2024-06-15T08:30:45.1234567Z")
    assert value == same_instant
    assert hash(value) == hash(same_instant)
    assert not value.same_as(same_instant)


def test_datetime_refuses_a_conversion_that_would_lose_ticks_unless_asked_to_round() -> None:
    value = DateTime.fromisoformat("2024-06-15T10:30:45.1234567+02:00")
    with pytest.raises(ValueError, match="rounding"):
        value.to_datetime()
    rounded = value.to_datetime(rounding=decimal.ROUND_HALF_EVEN)
    assert rounded == dt.datetime(2024, 6, 15, 10, 30, 45, 123457, tzinfo=dt.timezone(dt.timedelta(hours=2)))
    assert value.to_datetime(rounding=decimal.ROUND_FLOOR).microsecond == 123456


def test_datetime_converts_exactly_when_it_can() -> None:
    aware = dt.datetime(2024, 1, 2, 3, 4, 5, 6, tzinfo=dt.timezone(-dt.timedelta(hours=8, minutes=30)))
    value = DateTime.from_datetime(aware)
    assert value.offset_minutes == -510
    assert value.to_datetime() == aware
    assert value.to_datetime().utcoffset() == aware.utcoffset()


def test_datetime_rounding_past_the_last_python_datetime_is_refused() -> None:
    with pytest.raises(ValueError, match="past"):
        DateTime(MAX_TICKS).to_datetime(rounding=decimal.ROUND_UP)


@pytest.mark.parametrize(
    ("ticks", "offset"),
    [(-1, 0), (MAX_TICKS + 1, 0), (0, 841), (0, -1), (MAX_TICKS, 1)],
)
def test_datetime_outside_its_range_is_refused(ticks: int, offset: int) -> None:
    with pytest.raises(ValueError, match="DATETIME"):
        DateTime(ticks, offset)


def test_naive_datetime_is_refused() -> None:
    with pytest.raises(ValueError, match="naive"):
        DateTime.from_datetime(dt.datetime(2024, 1, 1))
    with pytest.raises(ValueError, match="naive"):
        encode_value(dt.datetime(2024, 1, 1))


def test_offset_in_seconds_is_refused() -> None:
    zone = dt.timezone(dt.timedelta(minutes=5, seconds=30))
    with pytest.raises(ValueError, match="whole minutes"):
        DateTime.from_datetime(dt.datetime(2024, 1, 1, tzinfo=zone))


# TIMEONLY


def test_timeonly_keeps_ticks_and_converts_only_exactly() -> None:
    value = TimeOnly.fromisoformat("12:34:56.7890123")
    assert value.ticks == 452967890123
    with pytest.raises(ValueError, match="rounding"):
        value.to_time()
    assert value.to_time(rounding=decimal.ROUND_HALF_EVEN) == dt.time(12, 34, 56, 789012)
    assert TimeOnly.from_time(dt.time(1, 2, 3, 4)).to_time() == dt.time(1, 2, 3, 4)
    with pytest.raises(ValueError, match="midnight"):
        TimeOnly(TimeOnly.MAX_TICKS).to_time(rounding=decimal.ROUND_UP)
    with pytest.raises(ValueError, match="offset"):
        TimeOnly.from_time(dt.time(1, tzinfo=dt.UTC))


# DECIMAL


@pytest.mark.parametrize("text", ["1.00", "-0.00", "0", "79228162514264337593543950335", "1E-28", "-12.345"])
def test_decimal_round_trips_its_scale(text: str) -> None:
    value = decimal.Decimal(text)
    decoded = decode_decimal(encode_decimal(value), 0, "a test")
    assert decoded.as_tuple() == value.as_tuple()


def test_decimal_round_trips_regardless_of_the_context_precision() -> None:
    with decimal.localcontext() as context:
        context.prec = 3
        value = decimal.Decimal("79228162514264337593543950335")
        assert decode_decimal(encode_decimal(value), 0, "a test") == value


def test_decimal_with_a_positive_exponent_binds_at_scale_zero() -> None:
    assert encode_decimal(decimal.Decimal("1E+2")) == encode_decimal(decimal.Decimal(100))


@pytest.mark.parametrize(
    "text",
    ["NaN", "Infinity", "79228162514264337593543950336", "0.00000000000000000000000000001"],
)
def test_decimal_outside_the_type_is_refused_never_rounded(text: str) -> None:
    with pytest.raises(ValueError, match=r"DECIMAL|finite"):
        encode_decimal(decimal.Decimal(text))


# Binding rules


@pytest.mark.parametrize(
    ("value", "tag"),
    [
        (None, ParameterTag.NULL),
        (True, ParameterTag.BOOL),
        (False, ParameterTag.BOOL),
        (7, ParameterTag.INT64),
        (-(2**63), ParameterTag.INT64),
        (2**63, ParameterTag.DECIMAL),
        (-(2**96) + 1, ParameterTag.DECIMAL),
        (0.5, ParameterTag.FLOAT64),
        ("text", ParameterTag.STRING),
        (b"\x00", ParameterTag.BYTES),
        (bytearray(b"\x00"), ParameterTag.BYTES),
        (memoryview(b"\x00"), ParameterTag.BYTES),
        (decimal.Decimal("1.5"), ParameterTag.DECIMAL),
        (uuid.UUID(int=1), ParameterTag.GUID),
        (dt.datetime(2024, 1, 1, tzinfo=dt.UTC), ParameterTag.DATETIME),
        (DateTime(0), ParameterTag.DATETIME),
        (dt.date(2024, 1, 1), ParameterTag.DATEONLY),
        (dt.time(1, 2), ParameterTag.TIMEONLY),
        (TimeOnly(0), ParameterTag.TIMEONLY),
        (array.array("f", [1.0]), ParameterTag.VECTOR),
    ],
)
def test_python_value_binds_by_its_type(value: object, tag: ParameterTag) -> None:
    assert encode_value(value)[0] == tag


def test_bool_binds_before_int() -> None:
    assert encode_value(True) == (ParameterTag.BOOL, b"\x01")


def test_int_beyond_decimal_is_refused() -> None:
    with pytest.raises(ValueError, match="INT64 and the DECIMAL"):
        encode_value(2**96)


@pytest.mark.parametrize(
    "value",
    [{"a": 1}, [1, 2], (1, 2), object(), array.array("d", [1.0]), 1 + 2j],
)
def test_value_without_an_encoding_is_refused(value: object) -> None:
    with pytest.raises(TypeError):
        encode_value(value)


@pytest.mark.parametrize(
    "value",
    [array.array("f"), array.array("f", [float("nan")]), array.array("f", [float("inf")])],
)
def test_vector_must_be_finite_and_nonempty(value: array.array[float]) -> None:
    with pytest.raises(ValueError, match="VECTOR"):
        encode_value(value)


def test_string_with_a_lone_surrogate_is_refused() -> None:
    with pytest.raises(ValueError, match="surrogate"):
        encode_value(chr(0xD800))


@pytest.mark.parametrize(
    ("typed", "error"),
    [
        (Typed(MqlType.INT8, 128), ValueError),
        (Typed(MqlType.INT32, True), TypeError),
        (Typed(MqlType.INT16, 1.0), TypeError),
        (Typed(MqlType.FLOAT32, 0.1), ValueError),
        (Typed(MqlType.FLOAT64, 2**53 + 1), ValueError),
        (Typed(MqlType.DECIMAL, 0.1), TypeError),
        (Typed(MqlType.DATEONLY, dt.datetime(2024, 1, 1, tzinfo=dt.UTC)), TypeError),
        (Typed(MqlType.OBJECT, {}), TypeError),
        (Typed(MqlType.ARRAY, []), TypeError),
    ],
)
def test_typed_value_is_refused_when_it_is_not_exactly_its_type(typed: Typed, error: type[Exception]) -> None:
    with pytest.raises(error):
        encode_value(typed)


def test_typed_float32_sends_the_float64_of_the_same_value() -> None:
    value = 0.10000000149011612
    assert encode_value(Typed(MqlType.FLOAT32, value)) == (ParameterTag.FLOAT64, bytes.fromhex("000000a09999b93f"))


def test_typed_null_is_null_whatever_its_type() -> None:
    assert encode_value(Typed(MqlType.INT32, None)) == (ParameterTag.NULL, b"")


def test_parameter_names_are_bounded_and_named_in_errors() -> None:
    assert encode_parameters({"a": 1}) == b"\x01\x00\x01a\x03" + (1).to_bytes(8, "little")
    with pytest.raises(ValueError, match="above 255"):
        encode_parameters({"x" * 256: 1})
    with pytest.raises(TypeError, match="@bad"):
        encode_parameters({"bad": object()})
