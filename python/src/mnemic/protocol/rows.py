# SPDX-License-Identifier: Apache-2.0
"""Row documents: decoding each row of a result by the layout its result schema gives it.

A `RowDecoder` compiles a schema once into a plan per level, then decodes each row document into a `Row`, refusing
every row the rows page calls malformed: values come out exactly, `DECIMAL` with its scale, `DATETIME` with its ticks
and offset, `FLOAT32` and `VECTOR` components with their 32-bit values.
"""

from __future__ import annotations

import struct
from collections.abc import Callable, Iterator
from typing import Any, Final, cast, overload

from mnemic.protocol import _values
from mnemic.protocol._wire import decode_text, malformed
from mnemic.protocol.schema import Field, ResultSchema, Subtype, fold_case
from mnemic.types import MqlType, PinnedKey, PinnedReference

__all__ = ["Row", "RowDecoder"]

_I8: Final = struct.Struct("<b")
_I16: Final = struct.Struct("<h")
_I32: Final = struct.Struct("<i")
_I64: Final = struct.Struct("<q")

_WHAT: Final = "A row"

FixedDecoder = Callable[[bytes, int], object]
"""Reads a fixed-width value at a position."""
SpanDecoder = Callable[[bytes, int, int], object]
"""Reads a value that fills the bytes from a start to an end."""


class Row:
    """One row of a result: its values in column order, by index or by column name.

    A row reads like a tuple (`row[0]`, iteration, `len`) and like a mapping (`row["Id"]`, `keys()`, `items()`,
    `get()`). `extension` holds the subtype's own fields of a polymorphic collection's row, read from its envelope.
    A value's type is the one its column's MQL type decodes to, which only the result's schema says, so the
    accessors are typed `Any`.
    """

    __slots__ = ("_index", "_values", "extension")

    _values: tuple[object, ...]
    _index: dict[str, int]
    extension: dict[str, object] | None

    def __init__(
        self,
        values: tuple[object, ...],
        index: dict[str, int],
        extension: dict[str, object] | None = None,
    ) -> None:
        self._values = values
        self._index = index
        self.extension = extension

    @overload
    def __getitem__(self, key: int | str) -> Any: ...

    @overload
    def __getitem__(self, key: slice) -> tuple[Any, ...]: ...

    def __getitem__(self, key: int | str | slice) -> Any:
        if isinstance(key, str):
            try:
                return self._values[self._index[key]]
            except KeyError:
                raise KeyError(key) from None
        return self._values[key]

    def __len__(self) -> int:
        return len(self._values)

    def __iter__(self) -> Iterator[Any]:
        return iter(self._values)

    def get(self, name: str, default: Any = None) -> Any:
        """The value of the column `name`, or `default` when the result has no such column."""
        index = self._index.get(name)
        return default if index is None else self._values[index]

    def keys(self) -> tuple[str, ...]:
        """The column names, in column order."""
        return tuple(self._index)

    def values(self) -> tuple[Any, ...]:
        """The values, in column order."""
        return self._values

    def items(self) -> tuple[tuple[str, Any], ...]:
        return tuple(zip(self._index, self._values, strict=True))

    def as_dict(self) -> dict[str, Any]:
        """The row as a dict of its columns, in column order."""
        return dict(zip(self._index, self._values, strict=True))

    def __eq__(self, other: object) -> bool:
        if isinstance(other, Row):
            return (
                self._values == other._values
                and list(self._index) == list(other._index)
                and self.extension == other.extension
            )
        return NotImplemented

    __hash__ = None  # type: ignore[assignment]

    def __repr__(self) -> str:
        columns = ", ".join(f"{name}={value!r}" for name, value in zip(self._index, self._values, strict=True))
        return f"Row({columns})"


class _Level:
    """The layout of one document: its null bitmap, offset table, fixed-width region and variable-width region."""

    __slots__ = ("count", "fixed", "fixed_base", "header", "names", "offsets", "variable", "variable_count")

    def __init__(self, fields: tuple[Field, ...]) -> None:
        self.names = tuple(field.name for field in fields)
        self.count = len(fields)
        bitmap = (len(fields) + 7) // 8
        fixed: list[tuple[int, int, int, FixedDecoder]] = []
        variable: list[tuple[int, int, SpanDecoder]] = []
        fixed_size = 0
        for index, field in enumerate(fields):
            width = _fixed_width(field)
            if width is None:
                variable.append((index, len(variable), _span_decoder(field)))
            else:
                fixed.append((index, fixed_size, width, _fixed_decoder(field)))
                fixed_size += width
        self.fixed = tuple(fixed)
        self.variable = tuple(variable)
        self.variable_count = len(variable)
        self.offsets = struct.Struct(f"<{len(variable)}i") if variable else None
        self.fixed_base = bitmap + 4 * len(variable)
        self.header = self.fixed_base + fixed_size

    def decode(self, data: bytes, start: int, end: int) -> list[object]:
        length = end - start
        header = self.header
        if length < header:
            malformed(f"{_WHAT}: a document is shorter than its bitmap, offset table and fixed-width region.")
        values: list[object] = [None] * self.count
        offset_table = self.offsets
        if offset_table is None:
            if length != header:
                malformed(f"{_WHAT}: a document without variable-width fields is longer than its fixed-width region.")
        else:
            offsets: tuple[int, ...] = offset_table.unpack_from(data, start + self.fixed_base - 4 * self.variable_count)
            if offsets[0] != header:
                malformed(f"{_WHAT}: the first offset is not the end of the fixed-width region.")
            previous = header
            for offset in offsets:
                if offset < previous or offset > length:
                    malformed(f"{_WHAT}: an offset entry is out of order or past the end of its document.")
                previous = offset
            last = self.variable_count - 1
            for index, position, decode_span in self.variable:
                field_start = start + offsets[position]
                field_end = start + offsets[position + 1] if position < last else end
                if data[start + (index >> 3)] >> (index & 7) & 1:
                    if field_end != field_start:
                        malformed(f"{_WHAT}: a NULL variable-width field holds {field_end - field_start} bytes.")
                    continue
                values[index] = decode_span(data, field_start, field_end)
        fixed_base = start + self.fixed_base
        for index, offset, width, decode_fixed in self.fixed:
            if data[start + (index >> 3)] >> (index & 7) & 1:
                slot = fixed_base + offset
                if any(data[slot : slot + width]):
                    malformed(f"{_WHAT}: a NULL fixed-width field's slot holds a byte other than zero.")
                continue
            values[index] = decode_fixed(data, fixed_base + offset)
        return values

    def raw(self, data: bytes, start: int, end: int) -> list[bytes | None]:
        """Each field's own bytes, or `None` for a NULL one, of a document `decode` accepted."""
        raw: list[bytes | None] = [None] * self.count
        offset_table = self.offsets
        if offset_table is not None:
            offsets: tuple[int, ...] = offset_table.unpack_from(data, start + self.fixed_base - 4 * self.variable_count)
            last = self.variable_count - 1
            for index, position, _ in self.variable:
                if not data[start + (index >> 3)] >> (index & 7) & 1:
                    field_end = start + offsets[position + 1] if position < last else end
                    raw[index] = data[start + offsets[position] : field_end]
        fixed_base = start + self.fixed_base
        for index, offset, width, _ in self.fixed:
            if not data[start + (index >> 3)] >> (index & 7) & 1:
                raw[index] = data[fixed_base + offset : fixed_base + offset + width]
        return raw

    def decode_dict(self, data: bytes, start: int, end: int) -> dict[str, object]:
        return dict(zip(self.names, self.decode(data, start, end), strict=True))


# Fixed-width values


def _bool_at(data: bytes, position: int) -> bool:
    value = data[position]
    if value > 1:
        malformed(f"{_WHAT}: a BOOL is {value}, not 0 or 1.")
    return value == 1


def _int8_at(data: bytes, position: int) -> int:
    value: int = _I8.unpack_from(data, position)[0]
    return value


def _int16_at(data: bytes, position: int) -> int:
    value: int = _I16.unpack_from(data, position)[0]
    return value


def _int32_at(data: bytes, position: int) -> int:
    value: int = _I32.unpack_from(data, position)[0]
    return value


def _int64_at(data: bytes, position: int) -> int:
    value: int = _I64.unpack_from(data, position)[0]
    return value


def _decimal_at(data: bytes, position: int) -> object:
    return _values.decode_decimal(data, position, _WHAT)


def _datetime_at(data: bytes, position: int) -> object:
    return _values.decode_datetime(data, position, _WHAT)


def _date_at(data: bytes, position: int) -> object:
    return _values.decode_date(data, position, _WHAT)


def _time_at(data: bytes, position: int) -> object:
    return _values.decode_time(data, position, _WHAT)


def _guid_at(data: bytes, position: int) -> object:
    return _values.decode_guid(data, position)


_FIXED: Final[dict[MqlType, FixedDecoder]] = {
    MqlType.BOOL: _bool_at,
    MqlType.INT8: _int8_at,
    MqlType.INT16: _int16_at,
    MqlType.INT32: _int32_at,
    MqlType.INT64: _int64_at,
    MqlType.FLOAT32: _values.decode_float32,
    MqlType.FLOAT64: _values.decode_float64,
    MqlType.DECIMAL: _decimal_at,
    MqlType.GUID: _guid_at,
    MqlType.DATETIME: _datetime_at,
    MqlType.DATEONLY: _date_at,
    MqlType.TIMEONLY: _time_at,
}


def _fixed_width(field: Field) -> int | None:
    width = field.type.width
    if width is None:
        return None
    return width + 8 if field.pinned else width


def _revision(data: bytes, position: int) -> int:
    revision: int = _I64.unpack_from(data, position)[0]
    if revision < 0:
        malformed(f"{_WHAT}: a pin has the negative revision {revision}.")
    return revision


def _fixed_decoder(field: Field) -> FixedDecoder:
    decode = _FIXED[field.type]
    if not field.pinned:
        return decode
    width = field.type.width
    assert width is not None

    def pin_at(data: bytes, position: int) -> object:
        key = decode(data, position)
        return PinnedReference(cast(PinnedKey, key), _revision(data, position + width))

    return pin_at


# Variable-width values


def _string_span(data: bytes, start: int, end: int) -> str:
    """A `STRING` field's payload: `[4 n][n bytes]`, where `n` is the field's length minus 4."""
    if end - start < 4:
        malformed(f"{_WHAT}: a STRING field is shorter than its 4-byte length.")
    count: int = _I32.unpack_from(data, start)[0]
    if count != end - start - 4:
        malformed(f"{_WHAT}: a STRING's length disagrees with its field's length.")
    return decode_text(data[start + 4 : end], f"{_WHAT}: a STRING")


def _text_content(data: bytes, start: int, end: int) -> str:
    return decode_text(data[start:end], f"{_WHAT}: a STRING")


def _bytes_span(data: bytes, start: int, end: int) -> bytes:
    return data[start:end]


def _vector_decoder(dimensions: int) -> SpanDecoder:
    width = 4 * dimensions

    def vector_span(data: bytes, start: int, end: int) -> object:
        if end - start != width:
            malformed(f"{_WHAT}: a VECTOR({dimensions}) is not {width} bytes long.")
        return _values.decode_vector(data, start, dimensions, _WHAT)

    return vector_span


def _pin_span(key_type: MqlType) -> SpanDecoder:
    """A pinned `STRING` or `BYTES` key: exactly `[4 n][n bytes key][8 revision]`."""

    def pin_span(data: bytes, start: int, end: int) -> object:
        if end - start < 12:
            malformed(f"{_WHAT}: a pinned key is shorter than its length and revision.")
        count: int = _I32.unpack_from(data, start)[0]
        if count < 0 or count != end - start - 12:
            malformed(f"{_WHAT}: a pinned key's length disagrees with its field's length.")
        raw = data[start + 4 : start + 4 + count]
        key: object = decode_text(raw, f"{_WHAT}: a pinned STRING key") if key_type is MqlType.STRING else raw
        return PinnedReference(cast(PinnedKey, key), _revision(data, end - 8))

    return pin_span


def _envelope_decoder(base_fields: tuple[Field, ...], discriminator: str, subtypes: tuple[Subtype, ...]) -> SpanDecoder:
    """A polymorphic value: `[4 baseLength][base document][extension document]`, read into one dict."""
    base = _Level(base_fields)
    discriminator_index = next(
        index for index, field in enumerate(base_fields) if fold_case(field.name) == fold_case(discriminator)
    )
    extensions = {fold_case(subtype.value): _Level(subtype.fields) for subtype in subtypes}

    def envelope_span(data: bytes, start: int, end: int) -> object:
        base_values, extension = _read_envelope(data, start, end, base, discriminator_index, extensions, None)
        value = dict(zip(base.names, base_values, strict=True))
        value.update(extension)
        return value

    return envelope_span


def _read_envelope(
    data: bytes,
    start: int,
    end: int,
    base: _Level,
    discriminator_index: int,
    extensions: dict[str, _Level],
    discriminator: object,
) -> tuple[list[object], dict[str, object]]:
    if end - start < 4:
        malformed(f"{_WHAT}: a polymorphic envelope is shorter than 4 bytes.")
    base_length: int = _I32.unpack_from(data, start)[0]
    if base_length < 1 or base_length > end - start - 4:
        malformed(f"{_WHAT}: an envelope's base length {base_length} does not fit it.")
    base_end = start + 4 + base_length
    base_values = base.decode(data, start + 4, base_end)
    if discriminator is None:
        discriminator = base_values[discriminator_index]
    if not isinstance(discriminator, str):
        malformed(f"{_WHAT}: a polymorphic value's discriminator is NULL.")
    level = extensions.get(fold_case(discriminator))
    if level is None:
        malformed(f"{_WHAT}: the discriminator {discriminator!r} names no subtype.")
    if base_end == end and level.count:
        malformed(f"{_WHAT}: the envelope of a {discriminator!r} has no extension document for its subtype's fields.")
    return base_values, level.decode_dict(data, base_end, end)


def _object_decoder(field: Field) -> SpanDecoder:
    if field.polymorphic:
        assert field.discriminator is not None
        return _envelope_decoder(field.fields, field.discriminator, field.subtypes)
    level = _Level(field.fields)

    def object_span(data: bytes, start: int, end: int) -> object:
        return level.decode_dict(data, start, end)

    return object_span


def _element_content(element: Field) -> SpanDecoder:
    """The decoder of what an array element's `[4 n]` frame holds."""
    if element.type is MqlType.STRING:
        return _text_content
    if element.type is MqlType.VECTOR:
        assert element.dimensions is not None
        return _vector_decoder(element.dimensions)
    return _span_decoder(element)


def _array_decoder(field: Field) -> SpanDecoder:
    element = field.element
    assert element is not None
    # The pinned flag sits on the ARRAY whose elements are pins; an array of arrays of pins frames its inner arrays as
    # any array of arrays does, and the inner ARRAY carries the flag.
    pinned = field.pinned
    width = element.type.width

    if pinned and width is not None:
        key_decode = _FIXED[element.type]
        pin_width = width + 8

        def fixed_pins(data: bytes, start: int, end: int) -> object:
            count = _array_count(data, start, end)
            if end - start != 4 + count * pin_width:
                malformed(f"{_WHAT}: a pinned array's length disagrees with its count.")
            base = start + 4
            return [
                PinnedReference(
                    cast(PinnedKey, key_decode(data, base + index * pin_width)),
                    _revision(data, base + index * pin_width + width),
                )
                for index in range(count)
            ]

        return fixed_pins

    if pinned:
        is_text = element.type is MqlType.STRING

        def framed_pins(data: bytes, start: int, end: int) -> object:
            count = _array_count(data, start, end)
            if count > (end - start - 4) // 12:
                malformed(f"{_WHAT}: a pinned array's count exceeds what its payload holds.")
            position = start + 4
            pins = []
            for _ in range(count):
                if end - position < 12:
                    malformed(f"{_WHAT}: a pin runs past its array.")
                length: int = _I32.unpack_from(data, position)[0]
                if length < 0 or length > end - position - 12:
                    malformed(f"{_WHAT}: a pin's key length runs past its array.")
                raw = data[position + 4 : position + 4 + length]
                key: object = decode_text(raw, f"{_WHAT}: a pinned STRING key") if is_text else raw
                pins.append(PinnedReference(cast(PinnedKey, key), _revision(data, position + 4 + length)))
                position += 12 + length
            if position != end:
                malformed(f"{_WHAT}: bytes follow the last pin of an array.")
            return pins

        return framed_pins

    if width is not None:
        decode = _FIXED[element.type]

        def fixed_elements(data: bytes, start: int, end: int) -> object:
            count = _array_count(data, start, end)
            if end - start != 4 + count * width:
                malformed(f"{_WHAT}: a fixed-width array's length is not 4 + count x width.")
            base = start + 4
            return [decode(data, base + index * width) for index in range(count)]

        return fixed_elements

    content = _element_content(element)

    def framed_elements(data: bytes, start: int, end: int) -> object:
        count = _array_count(data, start, end)
        if count > (end - start - 4) // 4:
            malformed(f"{_WHAT}: an array's count exceeds what its payload holds.")
        position = start + 4
        items = []
        for _ in range(count):
            if end - position < 4:
                malformed(f"{_WHAT}: an array element's frame runs past its array.")
            length: int = _I32.unpack_from(data, position)[0]
            if length < 0 or length > end - position - 4:
                malformed(f"{_WHAT}: an array element's length runs past its array.")
            items.append(content(data, position + 4, position + 4 + length))
            position += 4 + length
        if position != end:
            malformed(f"{_WHAT}: bytes follow the last element of an array.")
        return items

    return framed_elements


def _array_count(data: bytes, start: int, end: int) -> int:
    if end - start < 4:
        malformed(f"{_WHAT}: an array payload is shorter than its 4-byte count.")
    count: int = _I32.unpack_from(data, start)[0]
    if count < 0:
        malformed(f"{_WHAT}: an array has the negative count {count}.")
    return count


def _span_decoder(field: Field) -> SpanDecoder:
    mql_type = field.type
    if field.pinned and mql_type in (MqlType.STRING, MqlType.BYTES):
        return _pin_span(mql_type)
    if mql_type is MqlType.STRING:
        return _string_span
    if mql_type is MqlType.BYTES:
        return _bytes_span
    if mql_type is MqlType.VECTOR:
        assert field.dimensions is not None
        return _vector_decoder(field.dimensions)
    if mql_type is MqlType.OBJECT:
        return _object_decoder(field)
    if mql_type is MqlType.ARRAY:
        return _array_decoder(field)
    # A fixed-width type inside an element frame: its value fills the frame exactly.
    decode = _FIXED[mql_type]
    width = _fixed_width(field)

    def fixed_span(data: bytes, start: int, end: int) -> object:
        if end - start != width:
            malformed(f"{_WHAT}: a {mql_type.name} value is not {width} bytes long.")
        return decode(data, start)

    return fixed_span


class RowDecoder:
    """Decodes the row documents of one result by its schema."""

    __slots__ = ("_base_indices", "_envelope", "_index", "_level", "schema")

    def __init__(self, schema: ResultSchema) -> None:
        self.schema = schema
        self._level = _Level(schema.fields)
        self._index = {field.name: index for index, field in enumerate(schema.fields)}
        self._envelope: tuple[int, int, _Level, int, dict[str, _Level]] | None = None
        self._base_indices = tuple(index for index, field in enumerate(schema.fields) if not field.engine_managed)
        mapping = schema.polymorphic
        if mapping is not None:
            envelope_index = next(
                (
                    index
                    for index, field in enumerate(schema.fields)
                    if field.name == "Envelope" and field.engine_managed and field.type is MqlType.BYTES
                ),
                None,
            )
            if envelope_index is not None:
                base_fields = tuple(field for field in schema.fields if not field.engine_managed)
                folded = fold_case(mapping.discriminator)
                discriminator_index = next(
                    index for index, field in enumerate(schema.fields) if fold_case(field.name) == folded
                )
                base_discriminator = next(
                    index for index, field in enumerate(base_fields) if fold_case(field.name) == folded
                )
                extensions = {fold_case(subtype.value): _Level(subtype.fields) for subtype in mapping.subtypes}
                self._envelope = (
                    envelope_index,
                    discriminator_index,
                    _Level(base_fields),
                    base_discriminator,
                    extensions,
                )

    def decode(self, data: bytes, start: int = 0) -> Row:
        """Decode the row document from `start` to the end of `data`."""
        values = self._level.decode(data, start, len(data))
        extension = None
        envelope = self._envelope
        if envelope is not None:
            envelope_index, discriminator_index, base, base_discriminator, extensions = envelope
            stored = values[envelope_index]
            if stored is None:
                malformed(f"{_WHAT}: a polymorphic collection's row has a NULL Envelope.")
            assert isinstance(stored, bytes)
            discriminator = values[discriminator_index]
            if discriminator is None:
                malformed(f"{_WHAT}: a polymorphic collection's row has a NULL discriminator.")
            _, extension = _read_envelope(stored, 0, len(stored), base, base_discriminator, extensions, discriminator)
            columns = self._level.raw(data, start, len(data))
            stored_base = base.raw(stored, 4, 4 + _I32.unpack_from(stored, 0)[0])
            if [columns[index] for index in self._base_indices] != stored_base:
                malformed(f"{_WHAT}: a polymorphic row's envelope disagrees with its own columns.")
        return Row(tuple(values), self._index, extension)
