# SPDX-License-Identifier: Apache-2.0
"""Reading the pinned conformance kit and comparing the client's values with the kit's canonical forms."""

from __future__ import annotations

import array
import datetime as dt
import decimal
import json
import math
import struct
import uuid
from functools import cache
from pathlib import Path
from typing import Any

from mnemic.protocol.connect import FEATURES_READ, Features
from mnemic.protocol.group import ServerGroup
from mnemic.protocol.rows import Row
from mnemic.protocol.schema import Field, Read, ReadMode, ResultSchema
from mnemic.types import DateTime, MqlType, PinnedReference, TimeOnly

KIT = Path(__file__).resolve().parents[3] / "spec" / "Protocol" / "Conformance"
"""The kit of the manual commit `spec/` pins."""

# The kit's field names, mapped to the client's own, which follow the protocol pages. A field the table does not name
# has the same name in snake case. A frame-specific entry wins over the shared one.
KIT_FIELD_NAMES: dict[str, str] = {"self": "self_index", "writable": "writable_index"}
KIT_FRAME_FIELD_NAMES: dict[str, dict[str, str]] = {}


def client_field(frame: str, kit_name: str) -> str:
    """The client's name for a kit field of a frame."""
    specific = KIT_FRAME_FIELD_NAMES.get(frame, {})
    if kit_name in specific:
        return specific[kit_name]
    if kit_name in KIT_FIELD_NAMES:
        return KIT_FIELD_NAMES[kit_name]
    return "".join(f"_{character.lower()}" if character.isupper() else character for character in kit_name)


ANSWERS_OUTCOME = "ExecuteMql with flag 0x08"
"""The `answers` of an Error entry whose request asked for its commit outcome."""


def asked_for(entry: dict[str, Any]) -> bool:
    """Whether the client asks for every feature an entry or a scenario needs, a name it does not know among those it
    does not ask for (the conformance page's features a client asks for)."""
    names = {feature.kit_name for feature in FEATURES_READ | Features.SERVED_HERE}
    return names.issuperset(entry.get("requires", ()))


def server_group_json(report: ServerGroup) -> dict[str, Any]:
    """A report in the shape of the kit's `ServerGroup` fields."""
    return {
        "groupId": str(report.group_id),
        "instance": report.instance.hex(),
        "number": str(report.number),
        "epoch": str(report.epoch),
        "revision": report.revision.hex(),
        "flags": int(report.flags),
        "stalenessMs": 0xFFFFFFFF if report.staleness_ms is None else report.staleness_ms,
        "reason": report.reason,
        "self": 0xFF if report.self_index is None else report.self_index,
        "writable": 0xFF if report.writable_index is None else report.writable_index,
        "servers": [
            {
                "id": server.id,
                "host": server.host,
                "port": server.port,
                "fingerprint": None if server.fingerprint is None else server.fingerprint.hex(),
            }
            for server in report.servers
        ],
    }


@cache
def load(name: str) -> Any:
    with (KIT / name).open(encoding="utf-8") as file:
        return json.load(file)


def float32(text: str) -> float:
    """The FLOAT32 a kit text names, held in a Python float."""
    value: float = struct.unpack("<f", struct.pack("<f", float(text)))[0]
    return value


def kit_value(mql_type: str, value: Any) -> Any:
    """The client's value of a kit value in canonical form, by its MQL type name."""
    if value is None or mql_type == "NULL":
        return None
    match mql_type:
        case "INT8" | "INT16" | "INT32":
            assert isinstance(value, int)
            return value
        case "INT64":
            return int(value)
        case "FLOAT64":
            return float(value)
        case "FLOAT32":
            return float32(value)
        case "DECIMAL":
            return decimal.Decimal(value)
        case "BOOL":
            assert isinstance(value, bool)
            return value
        case "GUID":
            return uuid.UUID(value)
        case "DATETIME":
            return DateTime.fromisoformat(value)
        case "DATEONLY":
            return dt.date.fromisoformat(value)
        case "TIMEONLY":
            return TimeOnly.fromisoformat(value)
        case "STRING":
            assert isinstance(value, str)
            return value
        case "BYTES":
            return bytes.fromhex(value)
        case "VECTOR":
            return array.array("f", [float32(component) for component in value])
    raise AssertionError(f"No kit type {mql_type}")


def kit_field_value(field: Field, value: Any) -> Any:
    """A kit value of a result column, read by the field the schema declares."""
    if value is None:
        return None
    if field.type is MqlType.ARRAY:
        assert field.element is not None
        element = field.element
        if field.pinned:
            return [kit_pin(element, item) for item in value]
        return [kit_field_value(element, item) for item in value]
    if field.pinned:
        return kit_pin(field, value)
    if field.type is MqlType.OBJECT:
        nested = {nested.name: nested for nested in field.fields}
        for subtype in field.subtypes:
            nested.update({extension.name: extension for extension in subtype.fields})
        return {name: kit_field_value(nested[name], item) for name, item in value.items()}
    return kit_value(field.type.name, value)


def kit_pin(field: Field, value: dict[str, Any]) -> PinnedReference:
    """A pinned reference's canonical form: an object of the key (the member that is not `Revision`) and revision."""
    keys = [name for name in value if name != "Revision"]
    assert len(keys) == 1, value
    return PinnedReference(kit_value(field.type.name, value[keys[0]]), int(value["Revision"]))


def same(left: Any, right: Any) -> bool:
    """The kit's value comparison: floats by their bits with every NaN alike, decimals by sign, unscaled integer and
    scale, datetimes by instant and offset."""
    if isinstance(left, float) and isinstance(right, float):
        if math.isnan(left) or math.isnan(right):
            return math.isnan(left) and math.isnan(right)
        return struct.pack("<d", left) == struct.pack("<d", right)
    if isinstance(left, bool) or isinstance(right, bool):
        return type(left) is type(right) and left == right
    if isinstance(left, decimal.Decimal) and isinstance(right, decimal.Decimal):
        return left.as_tuple() == right.as_tuple()
    if isinstance(left, DateTime) and isinstance(right, DateTime):
        return left.same_as(right)
    if isinstance(left, array.array) and isinstance(right, array.array):
        return left.typecode == right.typecode and left.tobytes() == right.tobytes()
    if isinstance(left, PinnedReference) and isinstance(right, PinnedReference):
        return same(left.key, right.key) and left.revision == right.revision
    if isinstance(left, dict) and isinstance(right, dict):
        return list(left) == list(right) and all(same(left[name], right[name]) for name in left)
    if isinstance(left, list) and isinstance(right, list):
        return len(left) == len(right) and all(same(a, b) for a, b in zip(left, right, strict=True))
    return type(left) is type(right) and bool(left == right)


def field_json(field: Field) -> dict[str, Any]:
    """A field in the shape of the kit's `expected.schema` fields: what applies to it, and nothing else."""
    shape: dict[str, Any] = {"name": field.name, "type": field.type.name, "nullable": field.nullable}
    if field.primary_key:
        shape["primaryKey"] = True
    if field.dimensions is not None:
        shape["dimensions"] = field.dimensions
    if field.type is MqlType.OBJECT:
        shape["fields"] = [field_json(nested) for nested in field.fields]
    if field.element is not None:
        shape["element"] = field_json(field.element)
    if field.pinned:
        shape["pinned"] = True
    if field.reference is not None:
        if field.reference.pending_target is not None:
            shape["targetName"] = field.reference.pending_target
        else:
            shape["targetId"] = field.reference.target_id
    if field.enum_id is not None:
        shape["enumId"] = str(field.enum_id)
    if field.type_id is not None:
        shape["typeId"] = str(field.type_id)
    if field.computed is not None:
        shape["computed"] = "stored" if field.computed.stored else "virtual"
    if field.discriminator is not None:
        shape["discriminator"] = field.discriminator
        shape["subtypes"] = [
            {"value": subtype.value, "fields": [field_json(extension) for extension in subtype.fields]}
            for subtype in field.subtypes
        ]
    return shape


_READ_MODES = {
    ReadMode.CURRENT: "Current",
    ReadMode.AS_OF: "AsOf",
    ReadMode.RANGE: "Range",
    ReadMode.LAST_PER: "LastPer",
    ReadMode.PER_ROW: "PerRow",
    ReadMode.UNKNOWN: "Unknown",
}


def _read_json(read: Read) -> dict[str, Any]:
    shape: dict[str, Any] = {"mode": _READ_MODES[read.mode], "collectionId": read.collection_id}
    for name, ticks in (("at", read.at_ticks), ("from", read.from_ticks), ("to", read.to_ticks)):
        if ticks is not None:
            shape[name] = DateTime(ticks).isoformat()
    shape["validFrom"] = list(read.valid_from) or None
    shape["validTo"] = list(read.valid_to) or None
    return shape


def schema_json(schema: ResultSchema) -> dict[str, Any]:
    """A result schema in the shape of the kit's `expected.schema`."""
    shape: dict[str, Any] = {"version": schema.version, "fields": [field_json(field) for field in schema.fields]}
    sources = schema.read_sources
    if sources is not None:
        shape["readSources"] = {
            "reads": [_read_json(read) for read in sources.reads],
            "entries": [
                {"path": list(entry.path), "kind": entry.kind.name.title(), "reads": list(entry.reads)}
                for entry in sources.entries
            ],
        }
    if schema.polymorphic is not None:
        shape["discriminator"] = schema.polymorphic.discriminator
        shape["subtypes"] = [
            {"value": subtype.value, "fields": [field_json(extension) for extension in subtype.fields]}
            for subtype in schema.polymorphic.subtypes
        ]
    return shape


def expected_rows(schema: ResultSchema, rows: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """The kit's expected rows as the client's values."""
    fields = {field.name: field for field in schema.fields}
    return [{name: kit_field_value(fields[name], value) for name, value in row.items()} for row in rows]


def expected_extensions(schema: ResultSchema, extensions: list[dict[str, Any] | None]) -> list[dict[str, Any] | None]:
    """The kit's expected extension fields of a polymorphic result's rows, as the client's values."""
    assert schema.polymorphic is not None
    fields = {extension.name: extension for subtype in schema.polymorphic.subtypes for extension in subtype.fields}
    return [
        None if extension is None else {name: kit_field_value(fields[name], value) for name, value in extension.items()}
        for extension in extensions
    ]


def row_matches(row: Row, expected: dict[str, Any], skip: frozenset[str] = frozenset()) -> bool:
    """Whether a decoded row holds the expected columns, leaving out the dotted paths in `skip`."""
    actual = row.as_dict()
    return same(_without(actual, skip), _without(expected, skip))


def _without(value: dict[str, Any], skip: frozenset[str], prefix: str = "") -> dict[str, Any]:
    kept: dict[str, Any] = {}
    for name, item in value.items():
        path = f"{prefix}{name}"
        if path in skip:
            continue
        kept[name] = _without(item, skip, f"{path}.") if isinstance(item, dict) else item
    return kept
