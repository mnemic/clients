# SPDX-License-Identifier: Apache-2.0
"""Generating a typed module from a catalog: no I/O, and the same text for the same catalog.

Enums come first, then named types, then collections, each sorted by name, and a model's fields keep their declared
order. Every model is a frozen, slotted dataclass deriving from `mnemic.models.Model`; `bind` calls after the classes
describe each model's columns and their exact types, and a `Collection` per collection names it and its fields.
"""

from __future__ import annotations

from collections.abc import Iterable, Mapping, Sequence
from dataclasses import dataclass, field
from typing import Any, Final

from mnemic.codegen._catalog import CatalogField, CodegenError, field_tree
from mnemic.codegen._names import (
    IdentifierTable,
    attribute_name,
    bracketed,
    class_name,
    constant_name,
    literal,
    member_name,
    nested_class_name,
    parse_name,
    text,
)
from mnemic.protocol.schema import fold_case
from mnemic.types import MqlType

__all__ = ["generate"]

_SYSTEM_NAMESPACE: Final = "Mnemic"

_SCALARS: Final[dict[MqlType, tuple[str, str | None]]] = {
    MqlType.BOOL: ("bool", None),
    MqlType.INT8: ("int", None),
    MqlType.INT16: ("int", None),
    MqlType.INT32: ("int", None),
    MqlType.INT64: ("int", None),
    MqlType.FLOAT32: ("float", None),
    MqlType.FLOAT64: ("float", None),
    MqlType.DECIMAL: ("_decimal.Decimal", "decimal"),
    MqlType.GUID: ("_uuid.UUID", "uuid"),
    MqlType.DATETIME: ("_mnemic.DateTime", "mnemic"),
    MqlType.DATEONLY: ("_datetime.date", "datetime"),
    MqlType.TIMEONLY: ("_mnemic.TimeOnly", "mnemic"),
    MqlType.STRING: ("str", None),
    MqlType.BYTES: ("bytes", None),
}
"""Each scalar MQL type's Python annotation, and the import it needs."""

_IMPORTS: Final = (
    ("array", "import array as _array"),
    ("dataclasses", "import dataclasses as _dataclasses"),
    ("datetime", "import datetime as _datetime"),
    ("decimal", "import decimal as _decimal"),
    ("enum", "import enum as _enum"),
    ("typing", "import typing as _typing"),
    ("uuid", "import uuid as _uuid"),
    ("", ""),
    ("mnemic", "import mnemic as _mnemic"),
    ("models", "from mnemic import models as _models"),
)

_INTEGER_ENUMS: Final = frozenset({"INT8", "INT16", "INT32", "INT64"})
_DISCRIMINATOR_DOC: Final = "The subtype's name, as the schema declares it."
_RESERVED: Final = ("COLLECTIONS", "annotations")


@dataclass
class _Attribute:
    attribute: str
    column: str
    annotation: str
    spec: str
    doc: str | None
    engine_managed: bool = False
    """Whether the engine fills the column, which a descriptor's fields then leave out."""

    def field_spec(self) -> str:
        return f"_F({literal(self.attribute)}, {literal(self.column)}, {self.spec})"


@dataclass(eq=False)
class _Class:
    name: str
    doc: str
    base: str
    attributes: list[_Attribute] = field(default_factory=list)
    discriminator: str | None = None
    subtypes: list[tuple[str, _Class]] = field(default_factory=list)
    bound: bool = True
    """Whether the class has a `bind` of its own; a subtype class is bound by its base's."""


@dataclass
class _Enum:
    name: str
    mql_name: str
    underlying: str
    members: list[tuple[str, str, str]]
    """Each member's name, value expression and label."""


@dataclass(eq=False)
class _Collection:
    mql_name: str
    model: _Class
    fields_class: str
    constant: str
    primary_key: str
    temporal: bool
    fields: list[tuple[str, str]]
    """The descriptor's fields: each attribute and the field's bracketed name."""


def _spec(mql_type: MqlType, extras: Sequence[str], *, nullable: bool) -> str:
    parts = [f"_T.{mql_type.name}"]
    if nullable:
        parts.append("nullable=True")
    parts.extend(extras)
    return f"_V({', '.join(parts)})"


def _field_doc(node: CatalogField) -> str | None:
    parts = []
    if node.primary_key:
        parts.append("The primary key.")
    if node.computed:
        parts.append("Computed and stored." if node.stored else "Computed.")
    many = node.type is MqlType.ARRAY
    if node.pinned:
        if node.reference is not None:
            parts.append(
                f"Pinned references to `{node.reference}`." if many else f"A pinned reference to `{node.reference}`."
            )
        else:
            parts.append("Pinned references." if many else "A pinned reference.")
    elif node.reference is not None:
        parts.append(f"References `{node.reference}`.")
    if node.default is not None:
        parts.append(f"Defaults to `{node.default}`.")
    return " ".join(parts) or None


def _walk(nodes: Iterable[CatalogField]) -> Iterable[CatalogField]:
    for node in nodes:
        yield node
        yield from _walk(node.children)
        for extension in node.extensions.values():
            yield from _walk(extension)


def _namespace(name: str) -> str:
    return parse_name(name)[0]


def _by_name(entries: Iterable[Mapping[str, Any]]) -> dict[str, Mapping[str, Any]]:
    return {fold_case(entry["Name"]): entry for entry in sorted(entries, key=lambda entry: str(entry["Name"]))}


class _Generator:
    def __init__(self, catalog: Mapping[str, Any]) -> None:
        self._catalog = catalog
        self._collections = _by_name(catalog["collections"])
        self._enums = _by_name(catalog["enums"])
        self._types = _by_name(catalog["types"])
        self._module_names: set[str] = set()
        """Every class and constant the module defines, which no attribute may be named, since an attribute of that
        name would hide the class from the annotations of the attributes after it."""
        self._attribute_names: set[str] = set()
        """Every attribute any model has, which no class or constant may be named, for the same reason."""
        self._names = IdentifierTable(_RESERVED, separator="", avoid=self._attribute_names, records=self._module_names)
        self._uses: set[str] = {"typing"}
        self._enum_classes: dict[str, str] = {}
        self._type_classes: dict[str, str] = {}
        self._classes: list[_Class] = []
        self._enum_defs: list[_Enum] = []
        self._collection_defs: list[_Collection] = []

    # What to generate

    def _select(self, namespaces: Sequence[str], collections: Sequence[str]) -> tuple[list[str], set[str], set[str]]:
        chosen: set[str] = set()
        enums: set[str] = set()
        types: set[str] = set()
        if not namespaces and not collections:
            chosen = {key for key, entry in self._collections.items() if not self._system(entry["Name"])}
        for namespace in namespaces:
            folded = fold_case(namespace)
            found = False
            for kind, target in ((self._collections, chosen), (self._enums, enums), (self._types, types)):
                for key, entry in kind.items():
                    if fold_case(_namespace(entry["Name"])) == folded:
                        target.add(key)
                        found = True
            if not found:
                raise CodegenError(f"The namespace {namespace!r} holds no collection, enum or named type.")
        for name in collections:
            key = fold_case(name)
            if key not in self._collections:
                raise CodegenError(f"The catalog has no collection {name}.")
            chosen.add(key)
        pending = [field_tree(self._collections[key]["Fields"], key) for key in sorted(chosen)]
        pending += [field_tree(self._types[key]["Fields"], key) for key in sorted(types)]
        while pending:
            top, extensions = pending.pop()
            for node in _walk([*top, *(node for nodes in extensions.values() for node in nodes)]):
                if node.enum is not None:
                    enums.add(fold_case(node.enum))
                if node.type_name is not None:
                    key = fold_case(node.type_name)
                    if key in self._types and key not in types:
                        types.add(key)
                        pending.append(field_tree(self._types[key]["Fields"], key))
        missing = sorted(key for key in enums if key not in self._enums)
        if missing:
            raise CodegenError(f"The catalog's fields use the enums {', '.join(missing)}, which it does not list.")
        return sorted(chosen, key=lambda key: str(self._collections[key]["Name"])), enums, types

    @staticmethod
    def _system(name: str) -> bool:
        return fold_case(_namespace(name)) == fold_case(_SYSTEM_NAMESPACE)

    # Building

    def build(self, namespaces: Sequence[str], collections: Sequence[str]) -> None:
        chosen, enums, types = self._select(namespaces, collections)
        enum_keys = sorted(enums, key=lambda key: str(self._enums[key]["Name"]))
        type_keys = sorted(types, key=lambda key: str(self._types[key]["Name"]))
        for key in enum_keys:
            self._enum_classes[key] = self._names.take(class_name(self._enums[key]["Name"]))
        for key in type_keys:
            self._type_classes[key] = self._names.take(class_name(self._types[key]["Name"]))
        collection_classes = {key: self._names.take(class_name(self._collections[key]["Name"])) for key in chosen}
        for key in enum_keys:
            self._enum(self._enums[key])
        for key in type_keys:
            self._named_type(self._types[key])
        for key in chosen:
            self._collection(self._collections[key], collection_classes[key])

    def _enum(self, entry: Mapping[str, Any]) -> None:
        mql_name = entry["Name"]
        underlying = entry["UnderlyingType"]
        if underlying not in _INTEGER_ENUMS and underlying != "GUID":
            raise CodegenError(f"The enum {mql_name} has the underlying type {underlying!r}, which no enum may have.")
        table = IdentifierTable((), separator="_")
        members = []
        for value in entry["Values"]:
            label = value["Description"]
            if underlying == "GUID":
                self._uses.add("uuid")
                expression = f"_uuid.UUID({literal(value['Value'])})"
            else:
                expression = str(int(value["Value"]))
            members.append((table.take(member_name(label)), expression, label))
        self._uses.add("enum")
        self._enum_defs.append(_Enum(self._enum_classes[fold_case(mql_name)], mql_name, underlying, members))

    def _named_type(self, entry: Mapping[str, Any]) -> None:
        mql_name = entry["Name"]
        name = self._type_classes[fold_case(mql_name)]
        top, _ = field_tree(entry["Fields"], mql_name)
        model = _Class(name, f"`{mql_name}`, a named type: the value of an OBJECT declared with it.", "_models.Model")
        self._classes.append(model)
        table = self._attribute_table()
        model.attributes = [self._attribute(table, name, mql_name, node) for node in top]

    def _collection(self, entry: Mapping[str, Any], name: str) -> None:
        mql_name = entry["Name"]
        top, extensions = field_tree(entry["Fields"], mql_name)
        discriminator = entry["Discriminator"]
        returns = f"A row of `{mql_name}`, as `FROM {mql_name}` returns it"
        if discriminator is None:
            model = _Class(name, f"{returns}.", "_models.Model")
        else:
            doc = f"{returns}: an instance of the subclass its `{discriminator}` names."
            model = _Class(name, doc, "_models.Model", discriminator=discriminator)
        self._classes.append(model)
        subtypes = self._subtype_classes(model, entry["SubTypes"] if discriminator is not None else (), mql_name, None)
        table = self._attribute_table()
        listed = discriminator is not None and any(fold_case(node.name) == fold_case(discriminator) for node in top)
        if discriminator is not None and not listed:
            # A catalog that leaves the discriminator out of Fields: the rows still carry it, first.
            attribute = table.take(attribute_name(discriminator))
            model.attributes.append(_Attribute(attribute, discriminator, "str", "_V(_T.STRING)", _DISCRIMINATOR_DOC))
        for node in top:
            member = self._attribute(table, name, mql_name, node)
            if discriminator is not None and fold_case(node.name) == fold_case(discriminator):
                member.doc = _DISCRIMINATOR_DOC
            model.attributes.append(member)
        model.attributes.append(
            _Attribute(
                table.take(attribute_name("Meta")),
                "Meta",
                "_models.Meta",
                "_V(_T.OBJECT, model=_models.Meta)",
                "The engine-managed metadata of the row's version.",
                engine_managed=True,
            )
        )
        if discriminator is not None:
            model.attributes.append(
                _Attribute(
                    table.take(attribute_name("Envelope")),
                    "Envelope",
                    "bytes",
                    "_V(_T.BYTES)",
                    "The row's stored envelope, which holds its subtype's fields; never NULL.",
                    engine_managed=True,
                )
            )
        self._fill_subtypes(subtypes, extensions, table, mql_name)
        descriptor = IdentifierTable((), separator="_")
        seen: set[str] = set()
        fields: list[tuple[str, str]] = []
        for owner in (model, *(subtype for _, subtype in subtypes)):
            for member in owner.attributes:
                folded = fold_case(member.column)
                if member.engine_managed or folded in seen:
                    continue
                seen.add(folded)
                try:
                    written = bracketed(member.column)
                except ValueError as error:
                    raise CodegenError(f"{mql_name}: {error}") from None
                fields.append((descriptor.take(member.attribute), written))
        self._collection_defs.append(
            _Collection(
                mql_name,
                model,
                self._names.take(f"{name}Fields"),
                self._names.take(constant_name(name)),
                entry["PrimaryKey"],
                bool(entry["IsTemporal"]),
                fields,
            )
        )

    def _subtype_classes(
        self, base: _Class, values: Iterable[str], mql_name: str, what: str | None
    ) -> list[tuple[str, _Class]]:
        subtypes = []
        for value in values:
            if what is None:
                doc = f"A row of `{mql_name}` whose subtype is `{value}`."
            else:
                doc = f"{what} of `{mql_name}` whose subtype is `{value}`."
            subtype = _Class(self._names.take(nested_class_name(base.name, value)), doc, base.name, bound=False)
            self._classes.append(subtype)
            subtypes.append((value, subtype))
        base.subtypes = subtypes
        return subtypes

    def _fill_subtypes(
        self,
        subtypes: list[tuple[str, _Class]],
        extensions: Mapping[str, list[CatalogField]],
        base_table: IdentifierTable,
        mql_name: str,
    ) -> None:
        by_value = {fold_case(value): nodes for value, nodes in extensions.items()}
        known = {fold_case(value) for value, _ in subtypes}
        unknown = sorted(value for value in by_value if value not in known)
        if unknown:
            raise CodegenError(
                f"{mql_name}: fields belong to the subtypes {', '.join(unknown)}, which it does not list."
            )
        for value, subtype in subtypes:
            table = base_table.copy()
            nodes = by_value.get(fold_case(value), [])
            # A subtype's field, of a collection or of a polymorphic field, is nullable exactly when the catalog
            # declares it so: adding a field to a subtype gives every stored value of it the field's default, and a
            # NOT NULL field without one is refused while such a value exists (the rows page's polymorphic envelopes).
            subtype.attributes = [self._attribute(table, subtype.name, mql_name, node) for node in nodes]

    def _attribute_table(self) -> IdentifierTable:
        return IdentifierTable((), separator="_", avoid=self._module_names, records=self._attribute_names)

    def _attribute(self, table: IdentifierTable, owner: str, mql_name: str, node: CatalogField) -> _Attribute:
        annotation, spec = self._value(owner, mql_name, node, node.nullable)
        return _Attribute(table.take(attribute_name(node.name)), node.name, annotation, spec, _field_doc(node))

    def _value(self, owner: str, mql_name: str, node: CatalogField, nullable: bool) -> tuple[str, str]:
        levels = 0
        if node.type is MqlType.ARRAY:
            levels = max(node.array_dimensions, 1)
        annotation, extras = self._innermost(owner, mql_name, node, element=levels > 0)
        inner = node.innermost
        spec = _spec(inner, extras, nullable=levels == 0 and nullable)
        for level in range(levels):
            annotation = f"tuple[{annotation}, ...]"
            spec = _spec(MqlType.ARRAY, [f"item={spec}"], nullable=level == levels - 1 and nullable)
        if nullable:
            annotation = f"{annotation} | None"
        return annotation, spec

    def _innermost(self, owner: str, mql_name: str, node: CatalogField, *, element: bool) -> tuple[str, list[str]]:
        inner = node.innermost
        if node.pinned:
            self._uses.add("mnemic")
            return "_mnemic.PinnedReference", ["pinned=True"]
        if node.enum is not None:
            name = self._enum_classes[fold_case(node.enum)]
            return name, [f"enum={name}"]
        if inner is MqlType.OBJECT:
            name = self._object_model(owner, mql_name, node, element=element)
            return name, [f"model={name}"]
        if inner is MqlType.VECTOR:
            self._uses.add("array")
            if node.vector_dimensions is None:
                return "_array.array[float]", []
            return "_array.array[float]", [f"dimensions={node.vector_dimensions}"]
        scalar = _SCALARS.get(inner)
        if scalar is None:
            raise CodegenError(f"{mql_name}: the field {node.path} has elements of the type {inner}, which none may.")
        annotation, module = scalar
        if module is not None:
            self._uses.add(module)
        return annotation, []

    def _object_model(self, owner: str, mql_name: str, node: CatalogField, *, element: bool) -> str:
        if node.type_name is not None:
            named = self._type_classes.get(fold_case(node.type_name))
            if named is not None:
                return named
        name = self._names.take(nested_class_name(owner, node.name))
        what = f"An element of the field `{node.path}`" if element else f"The value of the field `{node.path}`"
        each = f"An element of the field `{node.path}`" if element else f"A value of the field `{node.path}`"
        if node.polymorphic and node.discriminator is not None:
            doc = f"{what} of `{mql_name}`: an instance of the subclass its `{node.discriminator}` names."
            model = _Class(name, doc, "_models.Model", discriminator=node.discriminator)
        else:
            model = _Class(name, f"{what} of `{mql_name}`.", "_models.Model")
        self._classes.append(model)
        subtypes = self._subtype_classes(model, node.subtypes, mql_name, each) if model.discriminator else []
        table = self._attribute_table()
        for child in node.children:
            attribute = self._attribute(table, name, mql_name, child)
            if model.discriminator is not None and fold_case(child.name) == fold_case(model.discriminator):
                attribute.doc = _DISCRIMINATOR_DOC
            model.attributes.append(attribute)
        self._fill_subtypes(subtypes, node.extensions, table, mql_name)
        return name

    # Writing

    def render(self) -> str:
        if self._classes:
            self._uses.update({"dataclasses", "mnemic", "models"})
        if self._collection_defs:
            self._uses.add("models")
        catalog = self._catalog
        database = "'" + text(str(catalog["database"])).replace("'", "\\'") + "'"
        lines = [
            f"# Generated by mnemic-codegen from Mnemic {text(str(catalog['serverVersion']))}: database {database}, "
            f"schema level {int(catalog['schemaLevel'])}.",
            "# Do not edit: run mnemic-codegen again after a migration, and mnemic-codegen --check to find this file "
            "stale.",
            "# fmt: off",
            "# ruff: noqa",
            "",
            "from __future__ import annotations",
            "",
        ]
        previous_blank = False
        for key, statement in _IMPORTS:
            if not key:
                if not previous_blank:
                    lines.append("")
                    previous_blank = True
                continue
            if key in self._uses:
                lines.append(statement)
                previous_blank = False
        while lines[-1] == "":
            lines.pop()
        lines += ["", "__all__ = ["]
        lines += [f"    {literal(name)}," for name in sorted(self._public())]
        lines.append("]")
        if self._classes:
            lines += ["", "_F = _models.FieldSpec", "_V = _models.ValueSpec", "_T = _mnemic.MqlType"]
        for enum in self._enum_defs:
            lines += ["", "", *self._render_enum(enum)]
        for model in self._classes:
            lines += ["", "", *self._render_class(model)]
        binds = [model for model in self._classes if model.bound]
        if binds:
            lines += ["", "", "# What each model holds: its columns, in order, and each one's exact type."]
            for model in binds:
                lines += ["", *self._render_bind(model)]
        for collection in self._collection_defs:
            lines += ["", "", *self._render_collection(collection)]
        lines += ["", "", "COLLECTIONS: _typing.Final[tuple[_models.Collection[_typing.Any, _typing.Any], ...]] = ("]
        lines += [f"    {collection.constant}," for collection in self._collection_defs]
        lines += [")", '"""Every collection generated here, by name."""', ""]
        return "\n".join(lines)

    def _public(self) -> list[str]:
        names = [enum.name for enum in self._enum_defs] + [model.name for model in self._classes]
        for collection in self._collection_defs:
            names += [collection.fields_class, collection.constant]
        return [*names, "COLLECTIONS"]

    @staticmethod
    def _render_enum(enum: _Enum) -> list[str]:
        base = "_enum.Enum" if enum.underlying == "GUID" else "_enum.IntEnum"
        doc = (
            f"`{enum.mql_name}`, an enum of {enum.underlying} values: a row carries a member's value, never its label."
        )
        lines = [f"class {enum.name}({base}):", f'    """{text(doc)}"""', ""]
        lines += [f"    {name} = {value}  # {text(label)}" for name, value, label in enum.members]
        return lines

    @staticmethod
    def _render_class(model: _Class) -> list[str]:
        lines = [
            "@_dataclasses.dataclass(frozen=True, slots=True, kw_only=True)",
            f"class {model.name}({model.base}):",
            f'    """{text(model.doc)}"""',
        ]
        if model.attributes:
            lines.append("")
        for attribute in model.attributes:
            lines.append(f"    {attribute.attribute}: {attribute.annotation}")
            if attribute.doc is not None:
                lines.append(f'    """{text(attribute.doc)}"""')
        return lines

    @staticmethod
    def _render_fields(attributes: Sequence[_Attribute], indent: str) -> list[str]:
        return [f"{indent}{attribute.field_spec()}," for attribute in attributes]

    def _render_bind(self, model: _Class) -> list[str]:
        if not model.attributes and model.discriminator is None:
            return [f"_models.bind({model.name}, [])"]
        lines = [f"_models.bind({model.name}, [", *self._render_fields(model.attributes, "    ")]
        if model.discriminator is None:
            return [*lines, "])"]
        lines.append(f"], discriminator={literal(model.discriminator)}, subtypes={{")
        for value, subtype in model.subtypes:
            if not subtype.attributes:
                lines.append(f"    {literal(value)}: ({subtype.name}, []),")
                continue
            lines.append(f"    {literal(value)}: ({subtype.name}, [")
            lines += self._render_fields(subtype.attributes, "        ")
            lines.append("    ]),")
        return [*lines, "})"]

    @staticmethod
    def _render_collection(collection: _Collection) -> list[str]:
        doc = f"The names of `{collection.mql_name}`'s fields, as MQL writes them."
        descriptor_doc = f"`{collection.mql_name}`: its name, its fields' names and the model of its rows."
        lines = [f"class {collection.fields_class}:", f'    """{text(doc)}"""', "", "    __slots__ = ()"]
        if collection.fields:
            lines.append("")
        lines += [f"    {attribute}: _typing.Final = {literal(name)}" for attribute, name in collection.fields]
        lines += [
            "",
            "",
            f"{collection.constant}: _typing.Final = _models.Collection(",
            f"    {literal(collection.mql_name)},",
            f"    {collection.model.name},",
            f"    {collection.fields_class}(),",
            f"    primary_key={literal(collection.primary_key)},",
            f"    temporal={collection.temporal},",
            ")",
            f'"""{text(descriptor_doc)}"""',
        ]
        return lines


def generate(
    catalog: Mapping[str, Any],
    *,
    namespaces: Sequence[str] = (),
    collections: Sequence[str] = (),
) -> str:
    """The typed module of a catalog in the JSON form `read_catalog` gives.

    Without `namespaces` and `collections`, every collection outside `[Mnemic]` is generated; a namespace brings its
    collections, enums and named types, and a collection, such as `[Shop].[Products]`, itself. Either way the enums
    and named types the generated fields use come too. A name that matches nothing raises `CodegenError`.
    """
    generator = _Generator(catalog)
    generator.build(tuple(namespaces), tuple(collections))
    return generator.render()
