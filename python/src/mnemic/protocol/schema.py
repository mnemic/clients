# SPDX-License-Identifier: Apache-2.0
"""The result schema: the description of a result's columns that comes before its rows.

`decode_result_schema` parses the payload of a ResultSchema frame and refuses every payload the result-schema page
calls malformed, so a schema it returns lays out rows exactly as the server wrote them.
"""

from __future__ import annotations

import enum
import itertools
import uuid
from dataclasses import dataclass
from typing import Final

from mnemic.protocol._name_case import NAME_CASE
from mnemic.protocol._wire import Reader, malformed
from mnemic.types import MAX_TICKS, MqlType

__all__ = [
    "Computed",
    "Field",
    "FieldFlags",
    "ObjectCheck",
    "PolymorphicMapping",
    "Read",
    "ReadEntry",
    "ReadEntryKind",
    "ReadMode",
    "ReadSources",
    "Reference",
    "ReferenceBinding",
    "ReferenceBindingKind",
    "ResultSchema",
    "Subtype",
    "decode_result_schema",
    "fold_case",
    "is_blank",
]

MAX_FIELDS: Final = 1028
MAX_DEPTH: Final = 32
MAX_SUBTYPES: Final = 1024
MAX_CHECKS: Final = 256
MAX_BINDINGS: Final = 4096
MAX_BINDING_PATH: Final = 4096
MAX_BINDING_MEMBER: Final = 1024
MAX_PATH_DEPTH: Final = 33
MAX_ORDINAL: Final = 1027

COLLECTION_POLYMORPHIC: Final = 0x0001
COLLECTION_RESERVED: Final = 0x0002
COLLECTION_READ_SOURCES: Final = 0x0004
COLLECTION_EXTENDED_FLAGS: Final = 0x0008
_COLLECTION_DEFINED: Final = 0x000F

REMOVE_ACTIONS: Final = frozenset({"", "Restrict", "Cascade", "SetNull"})

# White space as the framing page defines it: exactly Unicode White_Space, which differs from str.isspace() on U+001C
# to U+001F.
WHITE_SPACE: Final = frozenset(
    map(
        chr,
        (
            *range(0x09, 0x0E),
            0x20,
            0x85,
            0xA0,
            0x1680,
            *range(0x2000, 0x200B),
            0x2028,
            0x2029,
            0x202F,
            0x205F,
            0x3000,
        ),
    )
)


def is_blank(text: str) -> bool:
    """Whether text is empty or only white space, as the protocol pages mean by blank."""
    return all(character in WHITE_SPACE for character in text)


_UPPER: Final = {code: chr(upper) for code, upper in NAME_CASE.items()}
"""Unicode 16.0's simple uppercase mappings as a `str.translate` table, whatever Unicode the interpreter has."""


def fold_case(text: str) -> str:
    """Text with each code point's simple uppercase mapping, the comparison of names "without regard to case".

    The mappings are Unicode 16.0's, from the repository's table, never the interpreter's own case functions, whose
    Unicode version differs between Python releases; nothing is normalized or folded beyond them, and U+0131 and
    U+017F are kept, as the result-schema page's names section says.
    """
    if text.isascii():
        return text.upper()
    return text.translate(_UPPER)


class FieldFlags(enum.IntFlag):
    """The flags word of a result-schema field; every bit is defined."""

    NONE = 0
    NULLABLE = 0x0001
    PRIMARY_KEY = 0x0002
    POLYMORPHIC = 0x0004
    REFERENCE = 0x0008
    DISCRIMINATOR = 0x0010
    SUBTYPES = 0x0020
    ENUM = 0x0040
    AUTO_INCREMENT = 0x0080
    ENGINE_MANAGED = 0x0100
    PINNED = 0x0200
    DEFAULT = 0x0400
    COMPUTED = 0x0800
    SEQUENTIAL = 0x1000
    MATCH_FULL = 0x2000
    NAMED_TYPE = 0x4000
    OBJECT_CHECKS = 0x8000


class ReferenceBindingKind(enum.IntEnum):
    """What catalog object a name inside a computed expression or a check refers to."""

    COLLECTION = 1
    ENUM = 2
    NAMED_TYPE = 3
    VIEW = 4
    MATERIALIZED_VIEW = 5
    ENUM_MEMBER = 6


class ReadMode(enum.IntEnum):
    """How a read of a statement read its collection."""

    CURRENT = 0
    AS_OF = 1
    RANGE = 2
    LAST_PER = 3
    PER_ROW = 4
    UNKNOWN = 5


class ReadEntryKind(enum.IntEnum):
    """Whether an entry's values passed unchanged from one read or were computed from several."""

    ROW = 0
    COMPUTED = 1


@dataclass(frozen=True, slots=True)
class ReferenceBinding:
    """Which catalog object a name at `path` inside an expression's text refers to."""

    path: str
    kind: ReferenceBindingKind
    collection_id: int
    definition_id: uuid.UUID
    member: str | None


@dataclass(frozen=True, slots=True)
class Reference:
    """A foreign key: the target collection's identity, or the name of a pending target, and the remove action."""

    target_id: int
    pending_target: str | None
    remove_action: str


@dataclass(frozen=True, slots=True)
class Computed:
    """A computed column's expression as MQL text, whether it is stored, and its reference bindings."""

    expression: str
    stored: bool
    bindings: tuple[ReferenceBinding, ...]


@dataclass(frozen=True, slots=True)
class ObjectCheck:
    """A `CHECK` an `OBJECT` carries from its named type; an empty name is an anonymous check."""

    name: str
    expression: str
    bindings: tuple[ReferenceBinding, ...]


@dataclass(frozen=True, slots=True)
class Subtype:
    """A subtype of a polymorphic value: its discriminator value and its extension fields."""

    value: str
    fields: tuple[Field, ...]
    extension_version: int | None = None
    """The subtype's extension version, in a collection's polymorphic mapping only."""


@dataclass(frozen=True, slots=True)
class Field:
    """One column of a result, or one nested field, element or extension field of one."""

    name: str
    type: MqlType
    flags: FieldFlags
    created_by: bool = False
    """The CreatedBy marker: the field holds a row's CreatedBy attribution bytes."""
    dimensions: int | None = None
    """A `VECTOR`'s dimension."""
    fields: tuple[Field, ...] = ()
    """An `OBJECT`'s nested fields."""
    element: Field | None = None
    """An `ARRAY`'s element field."""
    reference: Reference | None = None
    enum_id: uuid.UUID | None = None
    type_id: uuid.UUID | None = None
    discriminator: str | None = None
    subtypes: tuple[Subtype, ...] = ()
    default: str | None = None
    computed: Computed | None = None
    checks: tuple[ObjectCheck, ...] = ()

    @property
    def nullable(self) -> bool:
        return bool(self.flags & FieldFlags.NULLABLE)

    @property
    def primary_key(self) -> bool:
        return bool(self.flags & FieldFlags.PRIMARY_KEY)

    @property
    def polymorphic(self) -> bool:
        return bool(self.flags & FieldFlags.POLYMORPHIC)

    @property
    def pinned(self) -> bool:
        return bool(self.flags & FieldFlags.PINNED)

    @property
    def engine_managed(self) -> bool:
        return bool(self.flags & FieldFlags.ENGINE_MANAGED)


@dataclass(frozen=True, slots=True)
class PolymorphicMapping:
    """The mapping of a polymorphic collection: the discriminator field and the subtypes."""

    discriminator: str
    subtypes: tuple[Subtype, ...]


@dataclass(frozen=True, slots=True)
class Read:
    """One read of a statement: its mode, the collection read, its instants and where its version bounds lie."""

    mode: ReadMode
    collection_id: int
    at_ticks: int | None
    from_ticks: int | None
    to_ticks: int | None
    valid_from: tuple[int, ...]
    valid_to: tuple[int, ...]


@dataclass(frozen=True, slots=True)
class ReadEntry:
    """Which reads the values at `path` in the rows came from."""

    path: tuple[int, ...]
    kind: ReadEntryKind
    reads: tuple[int, ...]


@dataclass(frozen=True, slots=True)
class ReadSources:
    """The reads a statement made and which of them each column's values came from."""

    reads: tuple[Read, ...]
    entries: tuple[ReadEntry, ...]


@dataclass(frozen=True, slots=True)
class ResultSchema:
    """A result's columns, with the polymorphic mapping and read sources when the server sent them."""

    version: int
    """The version of the collection schema the rows were read under; informative only."""
    collection_flags: int
    fields: tuple[Field, ...]
    polymorphic: PolymorphicMapping | None = None
    read_sources: ReadSources | None = None

    @property
    def names(self) -> tuple[str, ...]:
        """The top-level column names, in row order."""
        return tuple(field.name for field in self.fields)


_PATH_SYNTAX: Final = ".[]"
"""The characters a field path reads as its structure, a separator and element markers, which no field name holds."""

_KEY_TYPES: Final = frozenset(
    {MqlType.INT8, MqlType.INT16, MqlType.INT32, MqlType.INT64, MqlType.GUID, MqlType.STRING, MqlType.BYTES}
)
_ENUM_TYPES: Final = frozenset({MqlType.INT8, MqlType.INT16, MqlType.INT32, MqlType.INT64, MqlType.GUID})
_MAX_TYPE: Final = max(MqlType)


def is_envelope(field: Field) -> bool:
    """Whether a top-level field is a polymorphic collection's row envelope, the engine-managed `BYTES` `Envelope`."""
    return field.name == "Envelope" and field.engine_managed and field.type is MqlType.BYTES


def _unique(names: list[str], what: str) -> None:
    seen: set[str] = set()
    for name in names:
        folded = fold_case(name)
        if folded in seen:
            malformed(f"A result schema repeats {what} {name!r} without regard to case.")
        seen.add(folded)


def _find(fields: tuple[Field, ...], name: str) -> Field | None:
    folded = fold_case(name)
    for field in fields:
        if fold_case(field.name) == folded:
            return field
    return None


def _check_discriminator(fields: tuple[Field, ...], name: str, owner: str) -> None:
    target = _find(fields, name)
    if (
        target is None
        or target.type is not MqlType.STRING
        or target.flags & (FieldFlags.COMPUTED | FieldFlags.ENGINE_MANAGED | FieldFlags.DEFAULT)
    ):
        malformed(f"{owner} names the discriminator {name!r}, which is no plain STRING field.")


def _check_extensions(fields: tuple[Field, ...], subtypes: tuple[Subtype, ...], owner: str) -> None:
    base = {fold_case(field.name) for field in fields}
    for subtype in subtypes:
        for extension in subtype.fields:
            if fold_case(extension.name) in base:
                malformed(f"{owner} has a subtype {subtype.value!r} that repeats the base field {extension.name!r}.")


class _SchemaParser:
    __slots__ = ("_extended", "_marker_seen", "_reader")

    def __init__(self, data: bytes, start: int) -> None:
        self._reader = Reader(data, "A result schema", start)
        self._extended = False
        self._marker_seen = False

    def parse(self) -> ResultSchema:
        reader = self._reader
        if reader.u8("the magic") != 0xFF:
            malformed("A result schema does not begin with the magic byte FF.")
        if reader.u8("the format version") != 1:
            malformed("A result schema is not of format version 1.")
        version = reader.i32("the schema version")
        if version < 0:
            malformed(f"A result schema has the negative schema version {version}.")
        flags = reader.u16("the collection flags")
        if flags & ~_COLLECTION_DEFINED or flags & COLLECTION_RESERVED:
            malformed(f"A result schema sets undefined collection flags {flags:#06x}.")
        self._extended = bool(flags & COLLECTION_EXTENDED_FLAGS)
        mapping_discriminator: str | None = None
        mapping_subtypes: tuple[Subtype, ...] = ()
        if flags & COLLECTION_POLYMORPHIC:
            mapping_discriminator = reader.text_i16("the polymorphic mapping's discriminator")
            if is_blank(mapping_discriminator):
                malformed("A polymorphic mapping's discriminator name is blank.")
            mapping_subtypes = self._subtypes(0, with_version=True, owner="The polymorphic mapping")
        fields = self._fields(0)
        mapping = None
        if mapping_discriminator is not None:
            _check_discriminator(fields, mapping_discriminator, "The polymorphic mapping")
            _check_extensions(fields, mapping_subtypes, "The polymorphic mapping")
            if not any(is_envelope(field) for field in fields):
                malformed("A polymorphic mapping comes without the engine-managed BYTES column Envelope.")
            mapping = PolymorphicMapping(mapping_discriminator, mapping_subtypes)
        read_sources = self._read_sources(fields) if flags & COLLECTION_READ_SOURCES else None
        reader.finish()
        if self._extended and not self._marker_seen:
            malformed("A result schema sets the extended-flags bit while no field sets the CreatedBy marker.")
        return ResultSchema(version, flags, fields, mapping, read_sources)

    def _read_sources(self, fields: tuple[Field, ...]) -> ReadSources:
        return _read_sources_of(self._reader, fields)

    def _count(self, field: str, low: int, high: int) -> int:
        count = self._reader.i16(field)
        if not low <= count <= high:
            malformed(f"A result schema's {field} is {count}, outside {low} to {high}.")
        return count

    def _fields(self, depth: int) -> tuple[Field, ...]:
        count = self._count("field count", 0, MAX_FIELDS)
        fields = tuple(self._field(depth) for _ in range(count))
        _unique([field.name for field in fields], "the field name")
        return fields

    def _subtypes(self, depth: int, *, with_version: bool, owner: str) -> tuple[Subtype, ...]:
        count = self._count("subtype count", 1, MAX_SUBTYPES)
        subtypes = []
        for _ in range(count):
            value = self._reader.text_i16("a discriminator value")
            if is_blank(value):
                malformed(f"{owner} has a blank discriminator value.")
            extension_version = None
            if with_version:
                extension_version = self._reader.i32("an extension version")
                if extension_version < 0:
                    malformed(f"{owner} has the negative extension version {extension_version}.")
            subtypes.append(Subtype(value, self._fields(depth), extension_version))
        _unique([subtype.value for subtype in subtypes], "the discriminator value")
        return tuple(subtypes)

    def _bindings(self) -> tuple[ReferenceBinding, ...]:
        reader = self._reader
        length = reader.i32("the reference bindings' length")
        if length < 5 or length > reader.remaining:
            malformed(f"A result schema's reference bindings have the length {length}.")
        end = reader.position + length
        if reader.u8("the reference bindings' format") != 1:
            malformed("A result schema's reference bindings are not of format 1.")
        count = reader.i32("the reference binding count")
        if not 0 <= count <= MAX_BINDINGS:
            malformed(f"A result schema has {count} reference bindings, outside 0 to 4,096.")
        bindings = []
        paths: set[str] = set()
        for _ in range(count):
            path_length = reader.i32("a binding path's length")
            if not 1 <= path_length <= MAX_BINDING_PATH:
                malformed(f"A binding path is {path_length} bytes, outside 1 to 4,096.")
            path = reader.text(path_length, "a binding path")
            if not path.startswith("$"):
                malformed(f"The binding path {path!r} does not start with $.")
            if path in paths:
                malformed(f"A reference-binding set repeats the path {path!r}.")
            paths.add(path)
            kind_byte = reader.u8("a binding kind")
            if not 1 <= kind_byte <= 6:
                malformed(f"{kind_byte} is no reference-binding kind.")
            kind = ReferenceBindingKind(kind_byte)
            collection_id = reader.i32("a binding's collection identity")
            definition_id = reader.guid("a binding's definition identity")
            if kind is ReferenceBindingKind.COLLECTION:
                if collection_id <= 0 or definition_id.int != 0:
                    malformed("A collection binding needs a positive collection identity and no definition.")
            elif collection_id != 0 or definition_id.int == 0:
                malformed("A binding other than a collection needs a definition identity and no collection.")
            member = None
            if kind is ReferenceBindingKind.ENUM_MEMBER:
                member_length = reader.i32("an enum member's length")
                if not 1 <= member_length <= MAX_BINDING_MEMBER:
                    malformed(f"An enum member binding is {member_length} bytes, outside 1 to 1,024.")
                member = reader.text(member_length, "an enum member")
            bindings.append(ReferenceBinding(path, kind, collection_id, definition_id, member))
        if reader.position != end:
            malformed("A result schema's reference bindings do not fill their length exactly.")
        return tuple(bindings)

    def _field(self, depth: int) -> Field:
        if depth > MAX_DEPTH:
            malformed("A result schema nests deeper than depth 32.")
        reader = self._reader
        type_byte = reader.u8("a field type")
        if type_byte > _MAX_TYPE:
            malformed(f"{type_byte:#04x} is no field type.")
        mql_type = MqlType(type_byte)
        flags = FieldFlags(reader.u16("a field's flags"))
        created_by = False
        if self._extended:
            extended = reader.u8("a field's extended flags")
            if extended & 0xFE:
                malformed(f"A field sets undefined extended flags {extended:#04x}.")
            created_by = bool(extended & 1)
            if created_by:
                self._marker_seen = True
        name = reader.text_i16("a field name")
        if is_blank(name) or any(character in name for character in _PATH_SYNTAX):
            malformed(f"{name!r} is no field name: it is blank or holds a field path's {_PATH_SYNTAX}.")

        dimensions = None
        nested: tuple[Field, ...] = ()
        element = None
        if mql_type is MqlType.VECTOR:
            dimensions = reader.i32("a VECTOR's dimensions")
            if not 1 <= dimensions <= 32_768:
                malformed(f"A VECTOR has {dimensions} dimensions, outside 1 to 32,768.")
        elif mql_type is MqlType.OBJECT:
            nested = self._fields(depth + 1)
        elif mql_type is MqlType.ARRAY:
            element = self._field(depth + 1)
            if element.nullable:
                malformed(f"The element of the ARRAY {name!r} sets the nullable flag, which no element is.")
            if element.pinned and element.type is not MqlType.ARRAY:
                malformed(
                    f"The element of the ARRAY {name!r} sets the pinned flag, which only an ARRAY that holds pins sets."
                )

        reference = None
        if flags & FieldFlags.REFERENCE:
            target_id = reader.i32("a reference's target")
            if target_id < 0:
                malformed(f"A reference has the negative target identity {target_id}.")
            pending = None
            if target_id == 0:
                pending = reader.text_i16("a pending reference's target")
                if is_blank(pending):
                    malformed("A pending reference names a blank target.")
            action = reader.text_i16("a reference's remove action")
            if action not in REMOVE_ACTIONS:
                malformed(f"{action!r} is no remove action.")
            reference = Reference(target_id, pending, action)
        enum_id = reader.nonzero_guid("an enum identity") if flags & FieldFlags.ENUM else None
        type_id = reader.nonzero_guid("a named-type identity") if flags & FieldFlags.NAMED_TYPE else None
        discriminator = reader.text_i16("a discriminator") if flags & FieldFlags.DISCRIMINATOR else None
        subtypes: tuple[Subtype, ...] = ()
        if flags & FieldFlags.SUBTYPES:
            subtypes = self._subtypes(depth + 1, with_version=False, owner=f"The field {name!r}")
        default = None
        if flags & FieldFlags.DEFAULT:
            default = reader.text_i16("a default")
            if is_blank(default):
                malformed(f"The field {name!r} has a blank default.")
        computed = None
        if flags & FieldFlags.COMPUTED:
            expression = reader.text_i16("a computed expression")
            if is_blank(expression):
                malformed(f"The field {name!r} has a blank computed expression.")
            storage = reader.u8("a computed column's storage")
            if storage > 1:
                malformed(f"{storage} is no computed-column storage.")
            computed = Computed(expression, storage == 1, self._bindings())
        checks: tuple[ObjectCheck, ...] = ()
        if flags & FieldFlags.OBJECT_CHECKS:
            count = self._count("object check count", 1, MAX_CHECKS)
            parsed = []
            for _ in range(count):
                check_name = reader.text_i16("a check's name")
                check_expression = reader.text_i16("a check's expression")
                if is_blank(check_expression):
                    malformed(f"The field {name!r} has a check with a blank expression.")
                parsed.append(ObjectCheck(check_name, check_expression, self._bindings()))
            checks = tuple(parsed)

        field = Field(
            name,
            mql_type,
            flags,
            created_by,
            dimensions,
            nested,
            element,
            reference,
            enum_id,
            type_id,
            discriminator,
            subtypes,
            default,
            computed,
            checks,
        )
        _validate(field)
        return field


def _validate(field: Field) -> None:
    flags = field.flags
    name = field.name
    mql_type = field.type
    if flags & FieldFlags.PRIMARY_KEY and (
        flags
        & (
            FieldFlags.NULLABLE
            | FieldFlags.COMPUTED
            | FieldFlags.ENGINE_MANAGED
            | FieldFlags.PINNED
            | FieldFlags.DEFAULT
        )
        or mql_type not in _KEY_TYPES
    ):
        malformed(f"The primary key {name!r} is nullable, computed, engine-managed, pinned, defaulted or no key type.")
    if flags & FieldFlags.AUTO_INCREMENT and (
        not flags & FieldFlags.PRIMARY_KEY or mql_type not in (MqlType.INT32, MqlType.INT64)
    ):
        malformed(f"Auto-increment is on {name!r}, which is no INT32 or INT64 primary key.")
    if flags & FieldFlags.SEQUENTIAL and (not flags & FieldFlags.PRIMARY_KEY or mql_type is not MqlType.GUID):
        malformed(f"Sequential is on {name!r}, which is no GUID primary key.")
    if flags & FieldFlags.AUTO_INCREMENT and flags & FieldFlags.SEQUENTIAL:
        malformed(f"The field {name!r} is both auto-increment and sequential.")
    if flags & FieldFlags.COMPUTED and flags & (FieldFlags.DEFAULT | FieldFlags.PINNED | FieldFlags.REFERENCE):
        malformed(f"The computed field {name!r} declares a default, a pin or a reference.")
    if flags & FieldFlags.PINNED and flags & FieldFlags.DEFAULT:
        malformed(f"The pinned field {name!r} declares a default.")
    reference = field.reference
    if reference is not None:
        if flags & FieldFlags.PINNED and reference.remove_action == "Cascade":
            malformed(f"The pinned reference {name!r} uses the remove action Cascade.")
        if reference.remove_action == "SetNull" and not flags & FieldFlags.NULLABLE:
            malformed(f"SetNull is on {name!r}, which is not nullable.")
    if flags & FieldFlags.MATCH_FULL and not flags & FieldFlags.REFERENCE:
        malformed(f"Match full is set without a reference on {name!r}.")
    if flags & (FieldFlags.PINNED | FieldFlags.REFERENCE):
        key_type = field.element.type if field.element is not None else mql_type
        if key_type not in _KEY_TYPES:
            malformed(f"The pinned or reference field {name!r} has no key type.")
    if flags & FieldFlags.ENUM and (mql_type not in _ENUM_TYPES or flags & FieldFlags.NAMED_TYPE):
        malformed(f"An enum identity is on {name!r}, which is no integer or GUID, or also has a named type.")
    if flags & FieldFlags.NAMED_TYPE and mql_type is not MqlType.OBJECT:
        malformed(f"A named-type identity is on {name!r}, which is no OBJECT.")
    if flags & FieldFlags.OBJECT_CHECKS and mql_type is not MqlType.OBJECT:
        malformed(f"Object checks are on {name!r}, which is no OBJECT.")
    if field.created_by and (
        mql_type is not MqlType.BYTES or flags & (FieldFlags.PINNED | FieldFlags.REFERENCE | FieldFlags.COMPUTED)
    ):
        malformed(f"The CreatedBy marker is on {name!r}, which is no plain BYTES field.")

    polymorphism = flags & (FieldFlags.POLYMORPHIC | FieldFlags.DISCRIMINATOR | FieldFlags.SUBTYPES)
    if mql_type is not MqlType.OBJECT and mql_type is not MqlType.ARRAY:
        if polymorphism:
            malformed(f"The {mql_type.name} field {name!r} carries a polymorphic mapping.")
        return
    element = field.element
    if not flags & FieldFlags.POLYMORPHIC:
        if polymorphism:
            malformed(f"The field {name!r} carries a discriminator or subtypes without the polymorphic flag.")
        if element is not None and element.type is MqlType.OBJECT and element.polymorphic:
            malformed(f"The ARRAY {name!r} holds polymorphic elements without the polymorphic flag.")
        return
    owner = f"The field {name!r}"
    if mql_type is MqlType.OBJECT:
        if field.discriminator is None or not field.subtypes:
            malformed(f"The polymorphic OBJECT {name!r} lacks a discriminator or subtypes.")
        _check_discriminator(field.fields, field.discriminator, owner)
        _check_extensions(field.fields, field.subtypes, owner)
        return
    if element is None or element.type is not MqlType.OBJECT or not element.polymorphic:
        malformed(f"The polymorphic ARRAY {name!r} does not hold polymorphic OBJECT elements.")
    if flags & FieldFlags.SUBTYPES and not flags & FieldFlags.DISCRIMINATOR:
        malformed(f"The polymorphic ARRAY {name!r} repeats subtypes without a discriminator.")
    if field.discriminator is not None and field.discriminator != element.discriminator:
        malformed(f"The polymorphic ARRAY {name!r} repeats a discriminator that differs from its element's.")
    if field.subtypes and field.subtypes != element.subtypes:
        malformed(f"The polymorphic ARRAY {name!r} repeats subtypes that differ from its element's.")


def _resolve_path(path: tuple[int, ...], fields: tuple[Field, ...]) -> Field:
    level = fields
    target: Field | None = None
    for index, ordinal in enumerate(path):
        if ordinal >= len(level):
            malformed(f"A read-source path names ordinal {ordinal}, which its level does not have.")
        target = level[ordinal]
        if index + 1 < len(path):
            if target.type is not MqlType.OBJECT:
                malformed("A read-source path passes through a field that is no OBJECT.")
            level = target.fields
    assert target is not None
    return target


def _path(reader: Reader, what: str) -> tuple[int, ...]:
    depth = reader.u8(f"{what}'s depth")
    if depth > MAX_PATH_DEPTH:
        malformed(f"A read-source path is {depth} ordinals deep, above 33.")
    ordinals = tuple(reader.u16(f"{what}'s ordinal") for _ in range(depth))
    if any(ordinal > MAX_ORDINAL for ordinal in ordinals):
        malformed("A read-source path ordinal is above 1,027.")
    return ordinals


def _ticks(reader: Reader, what: str) -> int:
    value = reader.i64(what)
    if not 0 <= value <= MAX_TICKS:
        malformed(f"A read source's {what} {value} is outside the DATETIME range.")
    return value


def _version_path(reader: Reader, fields: tuple[Field, ...], what: str) -> tuple[int, ...]:
    path = _path(reader, what)
    if path and _resolve_path(path, fields).type is not MqlType.DATETIME:
        malformed(f"A read's {what} path does not end at a DATETIME field.")
    return path


def _read_sources_of(reader: Reader, fields: tuple[Field, ...]) -> ReadSources:
    reads = []
    for _ in range(reader.u16("the read count")):
        mode_byte = reader.u8("a read's mode")
        if mode_byte > ReadMode.UNKNOWN:
            malformed(f"{mode_byte} is no read mode.")
        mode = ReadMode(mode_byte)
        collection_id = reader.i32("a read's collection")
        if collection_id < 0:
            malformed(f"A read names the negative collection {collection_id}.")
        at = start = end = None
        if mode is ReadMode.AS_OF:
            at = _ticks(reader, "instant")
        elif mode is ReadMode.RANGE or mode is ReadMode.LAST_PER:
            start = _ticks(reader, "start")
            end = _ticks(reader, "end")
            if start >= end:
                malformed("A read's range does not start before it ends.")
        valid_from = _version_path(reader, fields, "ValidFrom")
        valid_to = _version_path(reader, fields, "ValidTo")
        reads.append(Read(mode, collection_id, at, start, end, valid_from, valid_to))
    if len(set(reads)) != len(reads):
        malformed("Two reads of a read-source section hold the same values.")
    entries = []
    next_read = 0
    previous: tuple[int, ...] | None = None
    for _ in range(reader.u16("the entry count")):
        path = _path(reader, "an entry path")
        if not path:
            malformed("A read-source entry has an empty path.")
        _resolve_path(path, fields)
        if previous is not None and (path <= previous or path[: len(previous)] == previous):
            malformed("Read-source entries are not in strictly ascending order of paths that do not nest.")
        previous = path
        kind_byte = reader.u8("an entry kind")
        if kind_byte > ReadEntryKind.COMPUTED:
            malformed(f"{kind_byte} is no read-source entry kind.")
        kind = ReadEntryKind(kind_byte)
        if kind is ReadEntryKind.ROW:
            indices: tuple[int, ...] = (reader.u16("an entry's read"),)
        else:
            count = reader.u16("an entry's read count")
            if count < 1:
                malformed("A computed read-source entry names no read.")
            indices = tuple(reader.u16("an entry's read") for _ in range(count))
            if any(later <= earlier for earlier, later in itertools.pairwise(indices)):
                malformed("A computed read-source entry's reads are not in strictly ascending order.")
        for index in indices:
            if index >= len(reads):
                malformed(f"A read-source entry names read {index} of {len(reads)}.")
            if index == next_read:
                next_read += 1
            elif index > next_read:
                malformed("Reads are not numbered in the order the entries first name them.")
        entries.append(ReadEntry(path, kind, indices))
    if next_read != len(reads):
        malformed("A read of a read-source section is named by no entry.")
    return ReadSources(tuple(reads), tuple(entries))


def decode_result_schema(data: bytes, start: int = 0) -> ResultSchema:
    """Parse a result schema payload from `start` to the end of `data`, refusing every malformed one."""
    return _SchemaParser(data, start).parse()
