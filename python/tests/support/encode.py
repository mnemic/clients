# SPDX-License-Identifier: Apache-2.0
"""A test-side encoder of result schemas and row documents, from the rows and result-schema pages.

It writes what a server writes for a schema Hypothesis draws, so the decoders can be checked against every layout the
pages allow, not only the ones the kit happens to hold.
"""

from __future__ import annotations

import array
import datetime as dt
import decimal
import struct
import uuid
from typing import Any

from mnemic.protocol._values import encode_decimal
from mnemic.protocol.schema import Computed, Field, FieldFlags, ObjectCheck, Reference
from mnemic.types import DateTime, MqlType, PinnedReference, TimeOnly


def _short(text: str) -> bytes:
    data = text.encode()
    return struct.pack("<h", len(data)) + data


def encode_field(field: Field) -> bytes:
    """A field of a result schema, without extended flags."""
    out = bytes((field.type,)) + struct.pack("<H", field.flags) + _short(field.name)
    if field.type is MqlType.VECTOR:
        assert field.dimensions is not None
        out += struct.pack("<i", field.dimensions)
    elif field.type is MqlType.OBJECT:
        out += struct.pack("<h", len(field.fields)) + b"".join(encode_field(nested) for nested in field.fields)
    elif field.type is MqlType.ARRAY:
        assert field.element is not None
        out += encode_field(field.element)
    if field.flags & FieldFlags.REFERENCE:
        reference = field.reference or Reference(1, None, "")
        out += struct.pack("<i", reference.target_id)
        if reference.target_id == 0:
            out += _short(reference.pending_target or "")
        out += _short(reference.remove_action)
    if field.flags & FieldFlags.ENUM:
        out += (field.enum_id or uuid.UUID(int=1)).bytes
    if field.flags & FieldFlags.NAMED_TYPE:
        out += (field.type_id or uuid.UUID(int=2)).bytes
    if field.flags & FieldFlags.DISCRIMINATOR:
        assert field.discriminator is not None
        out += _short(field.discriminator)
    if field.flags & FieldFlags.SUBTYPES:
        out += struct.pack("<h", len(field.subtypes))
        for subtype in field.subtypes:
            out += _short(subtype.value) + struct.pack("<h", len(subtype.fields))
            out += b"".join(encode_field(extension) for extension in subtype.fields)
    if field.flags & FieldFlags.DEFAULT:
        out += _short(field.default or "0")
    if field.flags & FieldFlags.COMPUTED:
        computed = field.computed or Computed("1", False, ())
        out += _short(computed.expression) + bytes((int(computed.stored),)) + EMPTY_BINDINGS
    if field.flags & FieldFlags.OBJECT_CHECKS:
        checks = field.checks or (ObjectCheck("", "TRUE", ()),)
        out += struct.pack("<h", len(checks))
        out += b"".join(_short(check.name) + _short(check.expression) + EMPTY_BINDINGS for check in checks)
    return out


EMPTY_BINDINGS = struct.pack("<iBi", 5, 1, 0)
"""A reference-binding set that binds nothing."""


def encode_schema(fields: tuple[Field, ...], version: int = 1) -> bytes:
    return (
        b"\xff\x01"
        + struct.pack("<iH", version, 0)
        + struct.pack("<h", len(fields))
        + b"".join(encode_field(field) for field in fields)
    )


def _fixed(mql_type: MqlType, value: Any) -> bytes:
    match mql_type:
        case MqlType.BOOL:
            return b"\x01" if value else b"\x00"
        case MqlType.INT8:
            return struct.pack("<b", value)
        case MqlType.INT16:
            return struct.pack("<h", value)
        case MqlType.INT32:
            return struct.pack("<i", value)
        case MqlType.INT64:
            return struct.pack("<q", value)
        case MqlType.FLOAT32:
            return struct.pack("<f", value)
        case MqlType.FLOAT64:
            return struct.pack("<d", value)
        case MqlType.DECIMAL:
            assert isinstance(value, decimal.Decimal)
            return encode_decimal(value)
        case MqlType.GUID:
            assert isinstance(value, uuid.UUID)
            return value.bytes
        case MqlType.DATETIME:
            assert isinstance(value, DateTime)
            return struct.pack("<qh", value.utc_ticks, value.offset_minutes)
        case MqlType.DATEONLY:
            assert isinstance(value, dt.date)
            return struct.pack("<i", value.toordinal() - 1)
        case MqlType.TIMEONLY:
            assert isinstance(value, TimeOnly)
            return struct.pack("<q", value.ticks)
    raise AssertionError(mql_type)


def _key(mql_type: MqlType, key: Any) -> bytes:
    if mql_type is MqlType.STRING:
        return key.encode()  # type: ignore[no-any-return]
    assert isinstance(key, bytes)
    return key


def _pin(field_type: MqlType, value: PinnedReference) -> bytes:
    if field_type.width is not None:
        return _fixed(field_type, value.key) + struct.pack("<q", value.revision)
    raw = _key(field_type, value.key)
    return struct.pack("<i", len(raw)) + raw + struct.pack("<q", value.revision)


def _frame(data: bytes) -> bytes:
    return struct.pack("<i", len(data)) + data


def _variable(field: Field, value: Any) -> bytes:
    if field.pinned and field.type is not MqlType.ARRAY:
        return _pin(field.type, value)
    match field.type:
        case MqlType.STRING:
            return _frame(value.encode())
        case MqlType.BYTES:
            assert isinstance(value, bytes)
            return value
        case MqlType.VECTOR:
            assert isinstance(value, array.array)
            return value.tobytes()
        case MqlType.OBJECT:
            return _object(field, value)
        case MqlType.ARRAY:
            return _array(field, value)
    raise AssertionError(field.type)


def _object(field: Field, value: dict[str, Any]) -> bytes:
    if not field.polymorphic:
        return encode_document(field.fields, [value[nested.name] for nested in field.fields])
    base = encode_document(field.fields, [value[nested.name] for nested in field.fields])
    discriminator = value[field.discriminator or ""]
    subtype = next(subtype for subtype in field.subtypes if subtype.value == discriminator)
    extension = encode_document(subtype.fields, [value[extension.name] for extension in subtype.fields])
    return struct.pack("<i", len(base)) + base + extension


def _array(field: Field, values: list[Any]) -> bytes:
    element = field.element
    assert element is not None
    out = struct.pack("<i", len(values))
    for value in values:
        if field.pinned:
            out += _pin(element.type, value)
        elif element.type.width is not None:
            out += _fixed(element.type, value)
        elif element.type is MqlType.STRING:
            out += _frame(value.encode())
        else:
            out += _frame(_variable(element, value))
    return out


def _width(field: Field) -> int | None:
    width = field.type.width
    if width is None:
        return None
    return width + 8 if field.pinned else width


def encode_document(fields: tuple[Field, ...], values: list[Any]) -> bytes:
    """A document over a level of fields: null bitmap, offset table, fixed-width region, variable-width region."""
    bitmap = bytearray((len(fields) + 7) // 8)
    fixed = b""
    payloads: list[bytes] = []
    for index, (field, value) in enumerate(zip(fields, values, strict=True)):
        if value is None:
            bitmap[index >> 3] |= 1 << (index & 7)
        width = _width(field)
        if width is None:
            payloads.append(b"" if value is None else _variable(field, value))
        elif value is None:
            fixed += bytes(width)
        else:
            fixed += _pin(field.type, value) if field.pinned else _fixed(field.type, value)
    header = len(bitmap) + 4 * len(payloads) + len(fixed)
    offsets = b""
    position = header
    for payload in payloads:
        offsets += struct.pack("<i", position)
        position += len(payload)
    return bytes(bitmap) + offsets + fixed + b"".join(payloads)
