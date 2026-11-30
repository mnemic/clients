# SPDX-License-Identifier: Apache-2.0
"""Typed models: frozen dataclasses that rows decode into, which an application writes or `mnemic-codegen` generates.

A model is a frozen, slotted dataclass deriving from `Model`, whose `__mnemic__` describes the row or object it holds:
each attribute's column and the exact type of its value. `bind` attaches that description once the classes exist.
`Model.from_row` decodes a `Row` and `Model.from_dict` the `dict` an `OBJECT` value decodes to, each column filling the
field of its name as MQL compares names, and both refuse with `ShapeError`, at the first place it differs, anything of
another shape: a discriminator naming no subtype, a column no field takes or a field no column fills, a value of
another type, NULL where the field is not nullable, or an enum value no member has. A `Collection` names a collection
and its fields as MQL writes them, and decodes its rows into its model.
"""

from __future__ import annotations

import array
import datetime as _dt
import decimal
import enum as _enum
import uuid
from collections.abc import Iterable, Mapping, Sequence
from dataclasses import dataclass
from typing import ClassVar, Final, Generic, Self, TypeVar

from mnemic.protocol.rows import Row
from mnemic.protocol.schema import fold_case
from mnemic.types import DateTime, MqlType, PinnedReference, TimeOnly

__all__ = [
    "Collection",
    "FieldSpec",
    "Meta",
    "Model",
    "ModelSpec",
    "ShapeError",
    "ValueSpec",
    "bind",
]


class ShapeError(ValueError):
    """A row or a value whose shape is not the one its model describes."""


@dataclass(frozen=True, slots=True)
class ValueSpec:
    """The exact type of a value: its `mql_type`, whether it may be NULL, and what it holds.

    `model` is the model of an `OBJECT`, `item` the element of an `ARRAY`, which is never nullable since no element
    is ever NULL (a nullable `item` raises `ValueError`), `enum` the enum class whose members a value of the enum's
    underlying type must be, `pinned` a pinned reference whose key has the type, and `dimensions` a `VECTOR`'s
    component count.
    """

    mql_type: MqlType
    nullable: bool = False
    model: type[Model] | None = None
    item: ValueSpec | None = None
    enum: type[_enum.Enum] | None = None
    pinned: bool = False
    dimensions: int | None = None

    def __post_init__(self) -> None:
        if self.item is not None and self.item.nullable:
            raise ValueError("An ARRAY's element is never NULL, so its item cannot be nullable.")


@dataclass(frozen=True, slots=True)
class FieldSpec:
    """A model attribute and the column, or the field of an `OBJECT`, it holds."""

    attribute: str
    column: str
    value: ValueSpec


class ModelSpec:
    """What a model holds: its fields in column order and, for a polymorphic one, its discriminator and subtypes.

    A polymorphic base names its `discriminator` and its subtypes; a subtype also has its discriminator `value` and
    its `extension`, the fields its subtype adds. A collection's subtype reads its extension from `Row.extension`, a
    polymorphic field's from the same `dict` as its base fields. Two fields, a subtype's own among them, or two
    subtypes, that are one name as MQL compares names raise `ValueError`: a column would not say which it fills.
    """

    __slots__ = ("_exact", "_folded", "_subtypes", "columns", "discriminator", "every", "extension", "fields", "value")

    fields: tuple[FieldSpec, ...]
    columns: tuple[str, ...]
    discriminator: str | None
    value: str | None
    extension: tuple[FieldSpec, ...]
    every: tuple[FieldSpec, ...]
    """The fields every subtype has, then the subtype's own: the model's order, in which its values are read."""
    _exact: dict[str, int]
    _folded: dict[str, int]
    _subtypes: dict[str, type[Model]]

    def __init__(
        self,
        fields: Sequence[FieldSpec],
        *,
        discriminator: str | None = None,
        value: str | None = None,
        extension: Sequence[FieldSpec] = (),
        subtypes: Mapping[str, type[Model]] | None = None,
    ) -> None:
        self.fields = tuple(fields)
        self.columns = tuple(field.column for field in self.fields)
        self.discriminator = discriminator
        self.value = value
        self.extension = tuple(extension)
        self.every = self.fields + self.extension
        self._exact = {}
        self._folded = {}
        for index, field in enumerate(self.every):
            folded = fold_case(field.column)
            earlier = self._folded.get(folded)
            if earlier is not None:
                raise ValueError(
                    f"The fields {self.every[earlier].column} and {field.column} are one name as MQL compares names, "
                    "so a column would not say which it fills."
                )
            self._exact[field.column] = index
            self._folded[folded] = index
        self._subtypes = {}
        names: dict[str, str] = {}
        for name, model in (subtypes or {}).items():
            folded = fold_case(name)
            if folded in names:
                raise ValueError(
                    f"The subtypes {names[folded]} and {name} are one name as MQL compares names, so a discriminator "
                    "would not say which it names."
                )
            names[folded] = name
            self._subtypes[folded] = model

    @property
    def polymorphic(self) -> bool:
        """Whether the model's rows or values are told apart by a discriminator."""
        return self.discriminator is not None

    def subtype(self, value: str) -> type[Model] | None:
        """The model of the subtype a discriminator value names, as MQL compares names, or `None`."""
        return self._subtypes.get(fold_case(value))

    def field(self, column: str) -> int | None:
        """The position in `every` of the field a column fills: the field of exactly its name, or else the one of its
        name as MQL compares names; `None` when no field has its name."""
        index = self._exact.get(column)
        if index is None:
            index = self._folded.get(fold_case(column))
        return index


def bind(
    model: type[Model],
    fields: Sequence[FieldSpec],
    *,
    discriminator: str | None = None,
    subtypes: Mapping[str, tuple[type[Model], Sequence[FieldSpec]]] | None = None,
) -> None:
    """Describe `model`, and each subtype class of a polymorphic one with the fields its subtype adds.

    A model whose two fields, a subtype's own field and a field every subtype has included, or whose two subtypes, are
    one name as MQL compares names is refused with `ValueError` before any class is described.
    """
    classes = {value: entry[0] for value, entry in (subtypes or {}).items()}
    spec = ModelSpec(fields, discriminator=discriminator, subtypes=classes)
    described: list[tuple[type[Model], ModelSpec]] = []
    for value, (subclass, extension) in (subtypes or {}).items():
        if not issubclass(subclass, model):
            raise TypeError(f"The subtype class {subclass.__name__} does not derive from {model.__name__}.")
        own = ModelSpec(fields, discriminator=discriminator, value=value, extension=extension, subtypes=classes)
        described.append((subclass, own))
    model.__mnemic__ = spec
    for subclass, own in described:
        subclass.__mnemic__ = own


_ABSENT: Final = object()
"""A field no column filled, told apart from one a column filled with NULL."""


class Model:
    """The base of every model: decoding from a `Row` or a `dict`, refusing any of another shape.

    A column fills the field of exactly its name, or else the one of its name as MQL compares names. A decoder refuses
    at the first place a row or a value differs from its model, and names that place alone: a polymorphic one's
    discriminator that is missing, no `STRING` or names no subtype; then the first column, in the row's order, a
    polymorphic collection's row's own columns before its subtype's fields from `Row.extension`, that no field takes
    or whose field an earlier column filled; then the first field, in the model's order, that no column fills; then
    the values in the model's order, each `OBJECT` value and array element the same way, so a level's names are read
    before any of its values.
    """

    __slots__ = ()
    __mnemic__: ClassVar[ModelSpec]

    @classmethod
    def from_row(cls, row: Row) -> Self:
        """The model of a row of the collection, which has exactly the model's columns."""
        spec = cls.__mnemic__
        columns = row.items()
        model = cls._subclass(spec, columns, cls.__name__) if spec.polymorphic else cls
        spec = model.__mnemic__
        subject = f"A row for {cls.__name__}"
        slots: list[object] = [_ABSENT] * len(spec.every)
        own = len(spec.fields)
        _fill(spec, slots, columns, 0, own, subject, "column")
        if row.extension:
            _fill(spec, slots, row.extension.items(), own, len(slots), subject, "subtype field")
        _require(spec, slots, own, subject)
        return model._build(spec, slots, cls.__name__)

    @classmethod
    def from_dict(cls, value: Mapping[str, object]) -> Self:
        """The model of an `OBJECT` value, with exactly the model's fields and, if polymorphic, its subtype's."""
        return cls._from_mapping(value, cls.__name__)

    @classmethod
    def _from_mapping(cls, value: Mapping[str, object], path: str) -> Self:
        spec = cls.__mnemic__
        columns = tuple(value.items())
        model = cls._subclass(spec, columns, path) if spec.polymorphic else cls
        spec = model.__mnemic__
        subject = f"{path}: the value for {model.__name__}"
        slots: list[object] = [_ABSENT] * len(spec.every)
        _fill(spec, slots, columns, 0, len(slots), subject, "column")
        _require(spec, slots, len(slots), subject)
        return model._build(spec, slots, path)

    @classmethod
    def _subclass(cls, spec: ModelSpec, columns: Sequence[tuple[str, object]], path: str) -> type[Self]:
        """The subtype class the discriminator names: the column of exactly its name, or else the first of its name as
        MQL compares names, holding a `STRING` that names a subtype of `cls` the same way."""
        name = spec.discriminator
        assert name is not None
        discriminator = next((value for column, value in columns if column == name), _ABSENT)
        if discriminator is _ABSENT:
            folded = fold_case(name)
            discriminator = next((value for column, value in columns if fold_case(column) == folded), _ABSENT)
        if discriminator is _ABSENT:
            raise ShapeError(f"{path}: the discriminator {name} is missing.")
        if not isinstance(discriminator, str):
            raise ShapeError(f"{path}: the discriminator {name} is {discriminator!r}, not a name.")
        subclass = spec.subtype(discriminator)
        if subclass is None or not issubclass(subclass, cls):
            expected = f" ({spec.value})" if spec.value is not None else ""
            raise ShapeError(
                f"{path}: the discriminator {discriminator!r} names no subtype of {cls.__name__}{expected}."
            )
        return subclass

    @classmethod
    def _build(cls, spec: ModelSpec, slots: list[object], path: str) -> Self:
        arguments: dict[str, object] = {}
        for field, value in zip(spec.every, slots, strict=True):
            arguments[field.attribute] = _convert(field.value, value, f"{path}.{field.column}")
        return cls(**arguments)


def _fill(
    spec: ModelSpec,
    slots: list[object],
    columns: Iterable[tuple[str, object]],
    low: int,
    high: int,
    subject: str,
    noun: str,
) -> None:
    """Put each column's value in the slot of the field it fills, in the columns' order, refusing the first column
    whose field is not among `every[low:high]` or was filled by an earlier column; `subject` and `noun` name it."""
    for column, value in columns:
        index = spec.field(column)
        if index is None or not low <= index < high:
            raise ShapeError(f"{subject} has the {noun} {column}, which the model does not.")
        if slots[index] is not _ABSENT:
            raise ShapeError(
                f"{subject} has the {noun} {column}, whose field {spec.every[index].column} an earlier {noun} filled."
            )
        slots[index] = value


def _require(spec: ModelSpec, slots: list[object], own: int, subject: str) -> None:
    """Refuse the first field, in the model's order, that no column filled: a column of the row before `own`, a
    subtype field from its extension after."""
    for index, value in enumerate(slots):
        if value is _ABSENT:
            noun = "column" if index < own else "subtype field"
            raise ShapeError(f"{subject} lacks the {noun} {spec.every[index].column}.")


_INTEGER_RANGES: Final[dict[MqlType, tuple[int, int]]] = {
    MqlType.INT8: (-(2**7), 2**7 - 1),
    MqlType.INT16: (-(2**15), 2**15 - 1),
    MqlType.INT32: (-(2**31), 2**31 - 1),
    MqlType.INT64: (-(2**63), 2**63 - 1),
}

_SCALAR_TYPES: Final[dict[MqlType, type]] = {
    MqlType.BOOL: bool,
    MqlType.FLOAT32: float,
    MqlType.FLOAT64: float,
    MqlType.DECIMAL: decimal.Decimal,
    MqlType.GUID: uuid.UUID,
    MqlType.DATETIME: DateTime,
    MqlType.TIMEONLY: TimeOnly,
    MqlType.STRING: str,
    MqlType.BYTES: bytes,
}


def _check_scalar(mql_type: MqlType, value: object, path: str) -> None:
    bounds = _INTEGER_RANGES.get(mql_type)
    if bounds is not None:
        if type(value) is not int:
            raise ShapeError(f"{path} is {type(value).__name__} {value!r}, not an {mql_type} int.")
        if not bounds[0] <= value <= bounds[1]:
            raise ShapeError(f"{path} is {value}, outside {mql_type}.")
        return
    if mql_type is MqlType.DATEONLY:
        if type(value) is not _dt.date:
            raise ShapeError(f"{path} is {type(value).__name__} {value!r}, not a DATEONLY datetime.date.")
        return
    expected = _SCALAR_TYPES.get(mql_type)
    if expected is None or type(value) is not expected:
        name = "a value" if expected is None else expected.__name__
        raise ShapeError(f"{path} is {type(value).__name__} {value!r}, not the {mql_type} {name}.")


def _convert(spec: ValueSpec, value: object, path: str) -> object:
    if value is None:
        if not spec.nullable:
            raise ShapeError(f"{path} is NULL, which its field is not.")
        return None
    if spec.pinned:
        if not isinstance(value, PinnedReference):
            raise ShapeError(f"{path} is {type(value).__name__}, not a PinnedReference.")
        _check_scalar(spec.mql_type, value.key, f"{path} key")
        return value
    if spec.enum is not None:
        _check_scalar(spec.mql_type, value, path)
        try:
            return spec.enum(value)
        except ValueError:
            raise ShapeError(f"{path} is {value!r}, which no member of {spec.enum.__name__} has.") from None
    if spec.mql_type is MqlType.OBJECT:
        if spec.model is None:
            raise ShapeError(f"{path}: an OBJECT without a model.")
        if not isinstance(value, dict):
            raise ShapeError(f"{path} is {type(value).__name__}, not an OBJECT's dict.")
        return spec.model._from_mapping(value, path)
    if spec.mql_type is MqlType.ARRAY:
        if spec.item is None:
            raise ShapeError(f"{path}: an ARRAY without an element.")
        if not isinstance(value, list):
            raise ShapeError(f"{path} is {type(value).__name__}, not an ARRAY's list.")
        item = spec.item
        return tuple(_convert(item, element, f"{path}[{index}]") for index, element in enumerate(value))
    if spec.mql_type is MqlType.VECTOR:
        if not isinstance(value, array.array) or value.typecode != "f":
            raise ShapeError(f"{path} is {type(value).__name__}, not a VECTOR's array('f').")
        if spec.dimensions is not None and len(value) != spec.dimensions:
            raise ShapeError(f"{path} has {len(value)} components, not the {spec.dimensions} of its VECTOR.")
        return value
    _check_scalar(spec.mql_type, value, path)
    return value


M = TypeVar("M", bound=Model)
N = TypeVar("N")


class Collection(Generic[M, N]):
    """A collection: its name and its fields' names as MQL writes them, and the model its rows decode into.

    `fields` holds each field's bracketed name by its model attribute, such as `ORDERS.fields.total == "[Total]"`,
    for writing MQL text; a value never goes into the text, it is a parameter.
    """

    __slots__ = ("fields", "model", "name", "primary_key", "temporal")

    name: str
    model: type[M]
    fields: N
    primary_key: str
    temporal: bool

    def __init__(self, name: str, model: type[M], fields: N, *, primary_key: str, temporal: bool = False) -> None:
        self.name = name
        self.model = model
        self.fields = fields
        self.primary_key = primary_key
        self.temporal = temporal

    @property
    def columns(self) -> tuple[str, ...]:
        """The columns of a row `FROM` the collection returns without a `SELECT`, in order."""
        return self.model.__mnemic__.columns

    @property
    def discriminator(self) -> str | None:
        """The column that names a row's subtype, for a polymorphic collection."""
        return self.model.__mnemic__.discriminator

    def statement(self, where: str | None = None) -> str:
        """`FROM` the collection, with a `WHERE` condition when given: the statement whose rows `decode` reads."""
        if where is None:
            return f"FROM {self.name}"
        return f"FROM {self.name} WHERE {where}"

    def decode(self, row: Row) -> M:
        """The model of a row of the collection; see `Model.from_row`."""
        return self.model.from_row(row)

    def __str__(self) -> str:
        return self.name

    def __repr__(self) -> str:
        return f"Collection({self.name!r}, {self.model.__name__})"


@dataclass(frozen=True, slots=True, kw_only=True)
class Meta(Model):
    """The engine-managed `Meta` column of a stored collection's row."""

    valid_from: DateTime | None
    """The start of the version's validity; NULL on a collection that is not temporal."""
    valid_to: DateTime | None
    """The end of the version's validity; NULL for the current version."""
    revision: int
    """The document's revision."""
    created_by: bytes | None
    """The version's attribution, or NULL without one."""
    sealed: bool
    """Whether the version is sealed."""
    created_at: DateTime
    """When the version was authored."""
    schema_version: int
    """The schema version the version was written under."""


bind(
    Meta,
    [
        FieldSpec("valid_from", "ValidFrom", ValueSpec(MqlType.DATETIME, nullable=True)),
        FieldSpec("valid_to", "ValidTo", ValueSpec(MqlType.DATETIME, nullable=True)),
        FieldSpec("revision", "Revision", ValueSpec(MqlType.INT64)),
        FieldSpec("created_by", "CreatedBy", ValueSpec(MqlType.BYTES, nullable=True)),
        FieldSpec("sealed", "Sealed", ValueSpec(MqlType.BOOL)),
        FieldSpec("created_at", "CreatedAt", ValueSpec(MqlType.DATETIME)),
        FieldSpec("schema_version", "SchemaVersion", ValueSpec(MqlType.INT32)),
    ],
)
