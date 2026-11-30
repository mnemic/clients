# SPDX-License-Identifier: Apache-2.0
"""The catalog: read through MQL from `[Mnemic].[Collections]`, `[Mnemic].[Enums]` and `[Mnemic].[Types]`, kept as
plain JSON, and read into the tree of fields that each flat `Fields` list describes.

The JSON form holds only what generating needs, by the system collections' own column names, so a saved catalog
generates the same module as the server it came from. Identities (`Id`, `CollectionId`) and live counters stay out:
they differ between two databases with the same schema.
"""

from __future__ import annotations

from collections.abc import Callable, Iterable, Mapping
from dataclasses import dataclass, field
from typing import TYPE_CHECKING, Any, Final

from mnemic.protocol.schema import fold_case
from mnemic.types import MqlType

if TYPE_CHECKING:
    from mnemic._async import AsyncConnection
    from mnemic._sync import Connection

__all__ = [
    "CatalogField",
    "CodegenError",
    "read_catalog",
    "read_catalog_async",
]


class CodegenError(Exception):
    """A catalog the generator cannot read or generate from, or a choice that names nothing in it."""


COLLECTIONS_QUERY: Final = (
    "FROM [Mnemic].[Collections] ORDER BY [Name] "
    "SELECT [Name], [PrimaryKey], [IsTemporal], [Discriminator], [SubTypes], [Fields]"
)
ENUMS_QUERY: Final = "FROM [Mnemic].[Enums] ORDER BY [Name] SELECT [Name], [UnderlyingType], [Values]"
TYPES_QUERY: Final = "FROM [Mnemic].[Types] ORDER BY [Name] SELECT [Name], [Fields]"

FIELD_KEYS: Final = (
    "FieldPath",
    "SubType",
    "FieldName",
    "FieldType",
    "IsNullable",
    "IsPrimaryKey",
    "EnumName",
    "TypeName",
    "ArrayElementType",
    "ArrayDimensions",
    "VectorDimensions",
    "IsPolymorphic",
    "DiscriminatorFieldName",
    "SubTypes",
    "ReferencedCollection",
    "IsPinned",
    "IsComputed",
    "IsStoredComputed",
    "DefaultValue",
)
"""The columns of a `Fields` entry the generator reads."""

_ATTEMPTS: Final = 3


def _fields(entries: Iterable[Mapping[str, Any]]) -> list[dict[str, Any]]:
    return [{key: entry.get(key) for key in FIELD_KEYS} for entry in entries]


def _collection(row: Mapping[str, Any]) -> dict[str, Any]:
    return {
        "Name": row["Name"],
        "PrimaryKey": row["PrimaryKey"],
        "IsTemporal": row["IsTemporal"],
        "Discriminator": row["Discriminator"],
        "SubTypes": list(row["SubTypes"] or ()),
        "Fields": _fields(row["Fields"] or ()),
    }


def _enum(row: Mapping[str, Any]) -> dict[str, Any]:
    values = [{"Value": value["Value"], "Description": value["Description"]} for value in row["Values"] or ()]
    return {"Name": row["Name"], "UnderlyingType": row["UnderlyingType"], "Values": values}


def _type(row: Mapping[str, Any]) -> dict[str, Any]:
    return {"Name": row["Name"], "Fields": _fields(row["Fields"] or ())}


_READERS: Final[tuple[tuple[str, str, Callable[[Mapping[str, Any]], dict[str, Any]]], ...]] = (
    ("collections", COLLECTIONS_QUERY, _collection),
    ("enums", ENUMS_QUERY, _enum),
    ("types", TYPES_QUERY, _type),
)


def _catalog(
    server_version: str | None, database: str, level: int, parts: dict[str, list[dict[str, Any]]]
) -> dict[str, Any]:
    return {
        "serverVersion": server_version or "",
        "database": database,
        "schemaLevel": level,
        **{key: sorted(parts[key], key=lambda entry: entry["Name"]) for key, _, _ in _READERS},
    }


def read_catalog(connection: Connection) -> dict[str, Any]:
    """The catalog of the database a connection is bound to, in the JSON form `generate` reads.

    The three system collections are read one after another; a migration that lands meanwhile changes the schema
    level, and the catalog is read again, up to three times.
    """
    for _ in range(_ATTEMPTS):
        level = connection.schema_level
        parts = {key: [read(row.as_dict()) for row in connection.query(query)] for key, query, read in _READERS}
        if connection.schema_level == level:
            return _catalog(connection.server_version, connection.db_name, level, parts)
    raise CodegenError("The catalog kept changing while it was read: run the generator again once migrations end.")


async def read_catalog_async(connection: AsyncConnection) -> dict[str, Any]:
    """`read_catalog` over an `AsyncConnection`."""
    for _ in range(_ATTEMPTS):
        level = connection.schema_level
        parts: dict[str, list[dict[str, Any]]] = {}
        for key, query, read in _READERS:
            rows = await connection.query(query)
            parts[key] = [read(row.as_dict()) async for row in rows]
        if connection.schema_level == level:
            return _catalog(connection.server_version, connection.db_name, level, parts)
    raise CodegenError("The catalog kept changing while it was read: run the generator again once migrations end.")


# The tree of fields


@dataclass(eq=False)
class CatalogField:
    """One field of a collection or a named type, with the fields beneath it."""

    name: str
    path: str
    type: MqlType
    nullable: bool
    primary_key: bool
    enum: str | None
    type_name: str | None
    element_type: MqlType | None
    """The type of an array's innermost elements."""
    array_dimensions: int
    """The number of `ARRAY` levels; 0 for a field that is not an array."""
    vector_dimensions: int | None
    polymorphic: bool
    discriminator: str | None
    subtypes: tuple[str, ...]
    reference: str | None
    pinned: bool
    computed: bool
    stored: bool
    default: str | None
    children: list[CatalogField] = field(default_factory=list)
    """The fields of an object, or of an array's innermost object elements."""
    extensions: dict[str, list[CatalogField]] = field(default_factory=dict)
    """The fields each subtype of a polymorphic object adds, by its discriminator value."""

    @property
    def innermost(self) -> MqlType:
        """The field's type, or an array's innermost elements' type."""
        if self.type is MqlType.ARRAY:
            if self.element_type is None:
                raise CodegenError(f"The catalog gives the array {self.path} no element type.")
            return self.element_type
        return self.type


def _mql_type(name: object, path: str) -> MqlType:
    if not isinstance(name, str) or name not in MqlType.__members__:
        raise CodegenError(f"The catalog gives the field {path} the type {name!r}, which this generator does not know.")
    return MqlType[name]


def _entry(entry: Mapping[str, Any]) -> CatalogField:
    path = entry["FieldPath"]
    element = entry["ArrayElementType"]
    return CatalogField(
        name=entry["FieldName"],
        path=path,
        type=_mql_type(entry["FieldType"], path),
        nullable=bool(entry["IsNullable"]),
        primary_key=bool(entry["IsPrimaryKey"]),
        enum=entry["EnumName"],
        type_name=entry["TypeName"],
        element_type=None if element is None else _mql_type(element, path),
        array_dimensions=int(entry["ArrayDimensions"] or 0),
        vector_dimensions=entry["VectorDimensions"],
        polymorphic=bool(entry["IsPolymorphic"]),
        discriminator=entry["DiscriminatorFieldName"],
        subtypes=tuple(entry["SubTypes"] or ()),
        reference=entry["ReferencedCollection"],
        pinned=bool(entry["IsPinned"]),
        computed=bool(entry["IsComputed"]),
        stored=bool(entry["IsStoredComputed"]),
        default=entry["DefaultValue"],
    )


def field_tree(
    entries: Iterable[Mapping[str, Any]], owner: str
) -> tuple[list[CatalogField], dict[str, list[CatalogField]]]:
    """The top-level fields of a flat `Fields` list, and the fields each collection-level subtype adds.

    Each entry follows its parent: `Address.City` is a field of `Address`, `Lines[].Sku` of `Lines`'s object
    elements and `Groups[][].Name` of `Groups`'s, and an entry with a `SubType` belongs to that subtype.
    """
    top: list[CatalogField] = []
    top_extensions: dict[str, list[CatalogField]] = {}
    by_path: dict[str, CatalogField] = {}
    for entry in entries:
        node = _entry(entry)
        subtype = entry["SubType"]
        if node.path == node.name:
            children, extensions = top, top_extensions
        else:
            suffix = "." + node.name
            if not node.path.endswith(suffix):
                raise CodegenError(f"{owner}: the field path {node.path!r} does not end with its name {node.name!r}.")
            prefix = node.path[: -len(suffix)]
            while prefix.endswith("[]"):
                prefix = prefix[:-2]
            parent = by_path.get(prefix)
            if parent is None:
                raise CodegenError(f"{owner}: the field {node.path!r} follows no field {prefix!r}.")
            children, extensions = parent.children, parent.extensions
        if subtype is None:
            children.append(node)
        else:
            extensions.setdefault(subtype, []).append(node)
        by_path[node.path] = node
    return top, top_extensions


def same_name(left: str, right: str) -> bool:
    """Whether two MQL names are equal, which they are without regard to case."""
    return fold_case(left) == fold_case(right)
