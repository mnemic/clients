# SPDX-License-Identifier: Apache-2.0
"""Typed models: decoding a row into the frozen dataclass its collection's catalog describes, and refusing any row of
another shape. The models here are written as `mnemic codegen` writes them."""

from __future__ import annotations

import decimal as _decimal
import enum as _enum
import uuid as _uuid
from dataclasses import FrozenInstanceError, dataclass
from typing import Any, Final

import pytest

import mnemic.models as _models
from mnemic import DateTime, MqlType, PinnedReference
from mnemic.protocol.rows import Row, RowDecoder
from mnemic.protocol.schema import Field, FieldFlags, decode_result_schema
from support import harness
from support.encode import encode_document, encode_schema
from support.kit import kit_value, load


class Priority(_enum.IntEnum):
    LOW = 1
    HIGH = 3


@dataclass(frozen=True, slots=True, kw_only=True)
class Line(_models.Model):
    sku: str
    qty: int


@dataclass(frozen=True, slots=True, kw_only=True)
class Order(_models.Model):
    id: _uuid.UUID
    total: _decimal.Decimal
    pin: PinnedReference | None
    priority: Priority
    lines: tuple[Line, ...] | None


@dataclass(frozen=True, slots=True, kw_only=True)
class Vehicles(_models.Model):
    type: str
    id: int
    label: str
    meta: _models.Meta
    envelope: bytes | None


@dataclass(frozen=True, slots=True, kw_only=True)
class VehiclesCar(Vehicles):
    doors: int


@dataclass(frozen=True, slots=True, kw_only=True)
class VehiclesBike(Vehicles):
    gears: int


@dataclass(frozen=True, slots=True, kw_only=True)
class Part(_models.Model):
    power: int | None
    type: str


@dataclass(frozen=True, slots=True, kw_only=True)
class PartSolar(Part):
    efficiency: _decimal.Decimal | None


@dataclass(frozen=True, slots=True, kw_only=True)
class PartWind(Part):
    blades: int | None


@dataclass(frozen=True, slots=True, kw_only=True)
class Sized(_models.Model):
    size: int


class OrderFields:
    __slots__ = ()
    id: Final = "[Id]"
    total: Final = "[Total]"


V = _models.ValueSpec
F = _models.FieldSpec
_models.bind(Line, [F("sku", "Sku", V(MqlType.STRING)), F("qty", "Qty", V(MqlType.INT32))])
_models.bind(
    Order,
    [
        F("id", "Id", V(MqlType.GUID)),
        F("total", "Total", V(MqlType.DECIMAL)),
        F("pin", "Pin", V(MqlType.INT64, nullable=True, pinned=True)),
        F("priority", "Priority", V(MqlType.INT16, enum=Priority)),
        F("lines", "Lines", V(MqlType.ARRAY, nullable=True, item=V(MqlType.OBJECT, model=Line))),
    ],
)
_models.bind(
    Vehicles,
    [
        F("type", "_type", V(MqlType.STRING)),
        F("id", "Id", V(MqlType.INT32)),
        F("label", "Label", V(MqlType.STRING)),
        F("meta", "Meta", V(MqlType.OBJECT, model=_models.Meta)),
        F("envelope", "Envelope", V(MqlType.BYTES, nullable=True)),
    ],
    discriminator="_type",
    subtypes={
        "Car": (VehiclesCar, [F("doors", "Doors", V(MqlType.INT32))]),
        "Bike": (VehiclesBike, [F("gears", "Gears", V(MqlType.INT32))]),
    },
)

_models.bind(
    Part,
    [F("power", "Power", V(MqlType.INT32, nullable=True)), F("type", "_type", V(MqlType.STRING))],
    discriminator="_type",
    subtypes={
        "Solar": (PartSolar, [F("efficiency", "Efficiency", V(MqlType.DECIMAL, nullable=True))]),
        "Wind": (PartWind, [F("blades", "Blades", V(MqlType.INT32, nullable=True))]),
    },
)
_models.bind(Sized, [F("size", "Größe", V(MqlType.INT32))])

ORDERS = _models.Collection("[Shop].[Orders]", Order, OrderFields(), primary_key="Id")
VEHICLES = _models.Collection("[Kit].[Vehicles]", Vehicles, None, primary_key="Id")

_ORDER_FIELDS = (
    Field("Id", MqlType.GUID, FieldFlags.PRIMARY_KEY),
    Field("Total", MqlType.DECIMAL, FieldFlags.NONE),
    Field("Pin", MqlType.INT64, FieldFlags.NULLABLE | FieldFlags.PINNED),
    Field("Priority", MqlType.INT16, FieldFlags.NONE),
    Field(
        "Lines",
        MqlType.ARRAY,
        FieldFlags.NULLABLE,
        element=Field(
            "Element",
            MqlType.OBJECT,
            FieldFlags.NONE,
            fields=(Field("Sku", MqlType.STRING, FieldFlags.NONE), Field("Qty", MqlType.INT32, FieldFlags.NONE)),
        ),
    ),
)


def _order_row(values: list[object], fields: tuple[Field, ...] = _ORDER_FIELDS) -> Row:
    return RowDecoder(decode_result_schema(encode_schema(fields))).decode(encode_document(fields, values))


GUID = _uuid.UUID("0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13")


def test_row_decodes_into_its_model() -> None:
    row = _order_row([GUID, _decimal.Decimal("99.95"), PinnedReference(7, 1), 3, [{"Sku": "A-1", "Qty": 2}]])
    order = ORDERS.decode(row)
    assert order == Order(
        id=GUID,
        total=_decimal.Decimal("99.95"),
        pin=PinnedReference(7, 1),
        priority=Priority.HIGH,
        lines=(Line(sku="A-1", qty=2),),
    )
    assert order.priority is Priority.HIGH
    with pytest.raises(FrozenInstanceError):
        order.total = _decimal.Decimal(0)  # type: ignore[misc]


def test_a_row_decodes_by_column_name_whatever_their_order() -> None:
    fields = (_ORDER_FIELDS[3], _ORDER_FIELDS[1], _ORDER_FIELDS[4], _ORDER_FIELDS[0], _ORDER_FIELDS[2])
    row = _order_row([3, _decimal.Decimal("99.95"), None, GUID, None], fields)
    order = ORDERS.decode(row)
    assert (order.id, order.total, order.priority, order.pin, order.lines) == (
        GUID,
        _decimal.Decimal("99.95"),
        Priority.HIGH,
        None,
        None,
    )


def test_collection_describes_its_statement_and_columns() -> None:
    assert ORDERS.statement() == "FROM [Shop].[Orders]"
    assert ORDERS.statement("[Total] > @minimum") == "FROM [Shop].[Orders] WHERE [Total] > @minimum"
    assert ORDERS.columns == ("Id", "Total", "Pin", "Priority", "Lines")
    assert (ORDERS.fields.total, ORDERS.primary_key, ORDERS.temporal) == ("[Total]", "Id", False)
    assert ORDERS.discriminator is None
    assert (str(VEHICLES), VEHICLES.discriminator) == ("[Kit].[Vehicles]", "_type")
    assert VEHICLES.columns == ("_type", "Id", "Label", "Meta", "Envelope")


def test_subtypes_have_their_specs_bound() -> None:
    assert VehiclesCar.__mnemic__.value == "Car"
    assert [field.column for field in VehiclesCar.__mnemic__.extension] == ["Doors"]
    assert Vehicles.__mnemic__.subtype("car") is VehiclesCar
    assert Vehicles.__mnemic__.subtype("Plane") is None


def test_row_of_other_columns_is_refused_at_its_first_column_no_field_takes() -> None:
    """A row that lacks fields and has a column the model does not is refused at that column alone: a level's columns
    are read before what it lacks."""
    fields = (*_ORDER_FIELDS[:2], Field("Note", MqlType.STRING, FieldFlags.NULLABLE))
    row = _order_row([GUID, _decimal.Decimal(1), None], fields)
    with pytest.raises(_models.ShapeError) as refused:
        ORDERS.decode(row)
    assert str(refused.value) == "A row for Order has the column Note, which the model does not."


def _row(columns: dict[str, object], extension: dict[str, object] | None = None) -> Row:
    """A row of these columns, in this order, as the row decoder makes one, and a polymorphic row's extension."""
    return Row(tuple(columns.values()), {name: index for index, name in enumerate(columns)}, extension)


_META: Final[dict[str, object]] = {
    "ValidFrom": None,
    "ValidTo": None,
    "Revision": 1,
    "CreatedBy": None,
    "Sealed": False,
    "CreatedAt": DateTime(638_000_000_000_000_000),
    "SchemaVersion": 1,
}


def _order(**columns: object) -> dict[str, object]:
    """An order's columns, each named as the model names it unless `columns` renames or adds it."""
    return {"Id": GUID, "Total": _decimal.Decimal(1), "Pin": None, "Priority": 1, "Lines": None, **columns}


def _car(**columns: object) -> dict[str, object]:
    return {"_type": "Car", "Id": 1, "Label": "roadster", "Meta": _META, "Envelope": None, **columns}


_DOTLESS_ID: Final = chr(0x0131) + "d"
"""A column of a dotless i, which the table leaves as it is, while the platform's `upper()` makes it `ID`."""

_ORDER = Order(id=GUID, total=_decimal.Decimal(1), pin=None, priority=Priority.LOW, lines=None)


@pytest.mark.parametrize(
    ("decode", "expected"),
    [
        pytest.param(
            lambda: Order.from_row(
                _row({"id": GUID, "TOTAL": _decimal.Decimal(1), "pin": None, "PRIORITY": 1, "lines": None})
            ),
            _ORDER,
            id="every column by the comparison",
        ),
        pytest.param(
            lambda: Order.from_dict(
                {"Lines": None, "priority": 1, "Pin": None, "total": _decimal.Decimal(1), "ID": GUID}
            ),
            _ORDER,
            id="an object's fields by the comparison, in any order",
        ),
        pytest.param(lambda: Sized.from_dict({"GRÖßE": 3}), Sized(size=3), id="beyond ASCII, by the table"),
        pytest.param(
            lambda: Order.from_dict(
                _order(Lines=[{"sKU": "A-1", "QTY": 2}]),
            ),
            Order(id=GUID, total=_decimal.Decimal(1), pin=None, priority=Priority.LOW, lines=(Line(sku="A-1", qty=2),)),
            id="inside an array's element",
        ),
        pytest.param(
            lambda: Vehicles.from_row(_row(_car(_type="cAR"), {"DOORS": 2})),
            VehiclesCar(type="cAR", id=1, label="roadster", meta=_models.Meta.from_dict(_META), envelope=None, doors=2),
            id="a subtype's own field from the extension, and the subtype the discriminator names",
        ),
        pytest.param(
            lambda: Vehicles.from_row(
                _row({"_TYPE": "Car", **{k: v for k, v in _car().items() if k != "_type"}}, {"Doors": 2})
            ),
            VehiclesCar(type="Car", id=1, label="roadster", meta=_models.Meta.from_dict(_META), envelope=None, doors=2),
            id="the discriminator by the comparison",
        ),
        pytest.param(
            lambda: Part.from_dict({"power": 5, "_Type": "wind", "BLADES": 3}),
            PartWind(power=5, type="wind", blades=3),
            id="a polymorphic object's discriminator and fields by the comparison",
        ),
    ],
)
def test_a_column_finds_its_field_by_its_name_as_mql_compares_names(decode: Any, expected: object) -> None:
    """A column takes the field of exactly its name, or else the field of its name by the shared Unicode 16.0 table:
    `GRÖßE` is `Größe`, since `ß` has no simple uppercase mapping, though the platform's `upper()` makes it `SS`."""
    decoded = decode()
    assert decoded == expected
    assert type(decoded) is type(expected)


@pytest.mark.parametrize(
    ("decode", "message"),
    [
        pytest.param(
            lambda: Sized.from_dict({"GRÖSSE": 3}),
            "Sized: the value for Sized has the column GRÖSSE, which the model does not.",
            id="a full case mapping is no simple one",
        ),
        pytest.param(
            lambda: Order.from_row(_row({_DOTLESS_ID: GUID, **{k: v for k, v in _order().items() if k != "Id"}})),
            f"A row for Order has the column {_DOTLESS_ID}, which the model does not.",
            id="a dotless i, which the platform maps to I, is left as it is",
        ),
        pytest.param(
            lambda: Order.from_row(_row(_order(ID=GUID))),
            "A row for Order has the column ID, whose field Id an earlier column filled.",
            id="a column after the field's exact one",
        ),
        pytest.param(
            lambda: Order.from_row(_row({"ID": GUID, **_order()})),
            "A row for Order has the column Id, whose field Id an earlier column filled.",
            id="the field's exact column after one by the comparison",
        ),
        pytest.param(
            lambda: Order.from_dict(_order(Lines=[{"SKU": "A-1", "Sku": "A-2", "Qty": 2}])),
            "Order.Lines[0]: the value for Line has the column Sku, whose field Sku an earlier column filled.",
            id="inside an array's element",
        ),
        pytest.param(
            lambda: Part.from_dict({"_TYPE": "Wind", "_type": "Plane", "Power": 1, "Blades": 3}),
            "Part: the discriminator 'Plane' names no subtype of Part.",
            id="the discriminator of its exact name before one by the comparison",
        ),
        pytest.param(
            lambda: Part.from_dict({"Power": 1, "_TYPE": "Plane", "_Type": "Wind", "Blades": 3}),
            "Part: the discriminator 'Plane' names no subtype of Part.",
            id="the first discriminator by the comparison",
        ),
        pytest.param(
            lambda: Part.from_dict({"_TYPE": "Wind", "_Type": "Wind", "Power": 1, "Blades": 3}),
            "Part: the value for PartWind has the column _Type, whose field _type an earlier column filled.",
            id="two discriminators by the comparison",
        ),
    ],
)
def test_a_field_takes_one_column(decode: Any, message: str) -> None:
    """A column whose field an earlier column took is refused, whichever of them is the field's exact name; a column
    only a full case mapping or the platform's case functions would make the field's name is no column of it."""
    with pytest.raises(_models.ShapeError) as refused:
        decode()
    assert str(refused.value) == message


@pytest.mark.parametrize(
    ("decode", "message"),
    [
        pytest.param(
            lambda: Vehicles.from_row(_row(_car(_type="Plane", Wheels=4, Label=None))),
            "Vehicles: the discriminator 'Plane' names no subtype of Vehicles.",
            id="a discriminator naming no subtype before the row's columns and values",
        ),
        pytest.param(
            lambda: Vehicles.from_row(_row({k: v for k, v in _car(Wheels=4).items() if k != "_type"})),
            "Vehicles: the discriminator _type is missing.",
            id="a missing discriminator",
        ),
        pytest.param(
            lambda: Vehicles.from_row(_row(_car(_type=None, Wheels=4))),
            "Vehicles: the discriminator _type is None, not a name.",
            id="a NULL discriminator",
        ),
        pytest.param(
            lambda: Part.from_dict({"_type": 5, "Power": 1, "X": 1}),
            "Part: the discriminator _type is 5, not a name.",
            id="an object's discriminator that is no STRING, before its columns",
        ),
        pytest.param(
            lambda: Order.from_row(_row(_order(X=1, Y=2))),
            "A row for Order has the column X, which the model does not.",
            id="the first column no field takes, in the row's order",
        ),
        pytest.param(
            lambda: Order.from_row(_row({"Id": GUID, "Note": "n", "Total": None})),
            "A row for Order has the column Note, which the model does not.",
            id="a column no field takes before a missing field and a value",
        ),
        pytest.param(
            lambda: Order.from_row(_row({"Lines": None, "Id": GUID})),
            "A row for Order lacks the column Total.",
            id="the first missing field, in the model's order",
        ),
        pytest.param(
            lambda: Order.from_row(_row(_order(Total=None), {"X": 1})),
            "A row for Order has the subtype field X, which the model does not.",
            id="an extension a model without subtypes has no place for",
        ),
        pytest.param(
            lambda: Order.from_row(_row(_order(Note="n"), {"X": 1})),
            "A row for Order has the column Note, which the model does not.",
            id="the row's own columns before its extension",
        ),
        pytest.param(
            lambda: Vehicles.from_row(_row(_car(Wheels=4), {"Speed": 1})),
            "A row for Vehicles has the column Wheels, which the model does not.",
            id="a polymorphic row's own columns before its extension",
        ),
        pytest.param(
            lambda: Vehicles.from_row(_row(_car(), {"Doors": 2, "Speed": 1})),
            "A row for Vehicles has the subtype field Speed, which the model does not.",
            id="an extension's field the subtype does not have",
        ),
        pytest.param(
            lambda: Vehicles.from_row(_row(_car(Doors=2), {"Doors": 2})),
            "A row for Vehicles has the column Doors, which the model does not.",
            id="a subtype's own field among the row's own columns",
        ),
        pytest.param(
            lambda: Vehicles.from_row(_row(_car(), {"Doors": 2, "LABEL": "x"})),
            "A row for Vehicles has the subtype field LABEL, which the model does not.",
            id="a field every subtype has in the extension",
        ),
        pytest.param(
            lambda: Vehicles.from_row(_row(_car(Label=None))),
            "A row for Vehicles lacks the subtype field Doors.",
            id="a row without its subtype's fields, before its values",
        ),
        pytest.param(
            lambda: Order.from_row(_row({"Priority": 2, "Lines": None, "Pin": None, "Total": 1.5, "Id": GUID})),
            "Order.Total is float 1.5, not the DECIMAL Decimal.",
            id="the first value of another type, in the model's order",
        ),
        pytest.param(
            lambda: Order.from_row(_row(_order(Lines=[{"Sku": None, "Qty": 1, "X": 1}]))),
            "Order.Lines[0]: the value for Line has the column X, which the model does not.",
            id="an element's columns before its values",
        ),
        pytest.param(
            lambda: Order.from_row(_row(_order(Lines=[{"Qty": "two"}]))),
            "Order.Lines[0]: the value for Line lacks the column Sku.",
            id="an element's missing field before its values",
        ),
        pytest.param(
            lambda: Vehicles.from_row(_row(_car(Meta={**_META, "Revision": None}, Envelope=5), {"Doors": 2})),
            "Vehicles.Meta.Revision is NULL, which its field is not.",
            id="an object's values before the next field's, depth first",
        ),
    ],
)
def test_a_row_is_refused_at_the_first_place_it_differs(decode: Any, message: str) -> None:
    """The discriminator first, then each column in the row's order, the row's own before its extension, then the first
    field no column fills in the model's order, then the values in the model's order, each object's the same way."""
    with pytest.raises(_models.ShapeError) as refused:
        decode()
    assert str(refused.value) == message


def _bind(fields: list[_models.FieldSpec], subtypes: dict[str, list[_models.FieldSpec]] | None = None) -> None:
    """Bind a model of its own, and a subclass of it for each subtype, which no other test decodes through."""

    @dataclass(frozen=True, slots=True, kw_only=True)
    class Fresh(_models.Model):
        pass

    _models.bind(
        Fresh,
        fields,
        discriminator=None if subtypes is None else "_type",
        subtypes=None
        if subtypes is None
        else {name: (type(f"Fresh{name}", (Fresh,), {"__slots__": ()}), own) for name, own in subtypes.items()},
    )


_TYPE = F("type", "_type", V(MqlType.STRING))


@pytest.mark.parametrize(
    "bind",
    [
        pytest.param(
            lambda: _bind([F("sku", "Sku", V(MqlType.STRING)), F("other", "SKU", V(MqlType.STRING))]),
            id="two fields by the comparison",
        ),
        pytest.param(
            lambda: _bind([F("sku", "Sku", V(MqlType.STRING)), F("other", "Sku", V(MqlType.STRING))]),
            id="two fields of one exact name",
        ),
        pytest.param(
            lambda: _bind([F("size", "Größe", V(MqlType.INT32)), F("other", "GRÖßE", V(MqlType.INT32))]),
            id="two fields by the comparison beyond ASCII",
        ),
        pytest.param(
            lambda: _bind(
                [_TYPE, F("label", "Label", V(MqlType.STRING))], {"Car": [F("doors", "label", V(MqlType.INT32))]}
            ),
            id="a subtype's own field and a field every subtype has",
        ),
        pytest.param(
            lambda: _bind([_TYPE], {"Car": [F("doors", "_TYPE", V(MqlType.STRING))]}),
            id="a subtype's own field and the discriminator",
        ),
        pytest.param(lambda: _bind([_TYPE], {"Car": [], "CAR": []}), id="two subtypes by the comparison"),
    ],
)
def test_a_model_that_names_a_column_twice_is_refused_when_bound(bind: Any) -> None:
    """A model whose two fields, or two subtypes, are one name as MQL compares names could not say which field a
    column fills, so binding it raises before it decodes anything."""
    with pytest.raises(ValueError, match="one name"):
        bind()


def test_two_subtypes_may_each_have_an_own_field_of_one_name() -> None:
    """Two subtypes' own fields never meet in a row, so they may share a name."""
    _bind([_TYPE], {"Car": [F("doors", "Doors", V(MqlType.INT32))], "Van": [F("doors", "DOORS", V(MqlType.INT32))]})


def test_an_untyped_row_finds_a_column_by_exactly_its_name() -> None:
    """A row read without a model looks a column up as a mapping looks a key up; only a model's decoder matches names
    as MQL compares them."""
    row = _row({"Sku": "A-1", "Qty": 2})
    assert (row["Sku"], row.get("Qty"), row.get("sku"), row.get("SKU", "none")) == ("A-1", 2, None, "none")
    with pytest.raises(KeyError):
        row["sku"]


@pytest.mark.parametrize(
    ("values", "message"),
    [
        pytest.param([GUID, _decimal.Decimal(1), None, 2, None], "no member", id="an enum value without a member"),
        pytest.param([GUID, None, None, 1, None], "NULL", id="NULL in a field that is not nullable"),
        pytest.param([GUID, _decimal.Decimal(1), None, 1, [{"Sku": "A", "Qty": 1, "X": 1}]], "Lines", id="nested"),
    ],
)
def test_value_of_another_shape_is_refused(values: list[object], message: str) -> None:
    fields = _ORDER_FIELDS
    if values[1] is None:
        fields = (_ORDER_FIELDS[0], Field("Total", MqlType.DECIMAL, FieldFlags.NULLABLE), *_ORDER_FIELDS[2:])
    if isinstance(values[4], list):
        element = Field(
            "Element",
            MqlType.OBJECT,
            FieldFlags.NONE,
            fields=(
                Field("Sku", MqlType.STRING, FieldFlags.NONE),
                Field("Qty", MqlType.INT32, FieldFlags.NONE),
                Field("X", MqlType.INT32, FieldFlags.NONE),
            ),
        )
        fields = (*_ORDER_FIELDS[:4], Field("Lines", MqlType.ARRAY, FieldFlags.NULLABLE, element=element))
    with pytest.raises(_models.ShapeError, match=message):
        ORDERS.decode(_order_row(values, fields))


def test_value_of_another_type_is_refused() -> None:
    with pytest.raises(_models.ShapeError, match="Total"):
        Order.from_dict({"Id": GUID, "Total": 1.5, "Pin": None, "Priority": 1, "Lines": None})
    with pytest.raises(_models.ShapeError, match="Priority"):
        Order.from_dict({"Id": GUID, "Total": _decimal.Decimal(1), "Pin": None, "Priority": True, "Lines": None})


def test_an_element_is_never_null() -> None:
    with pytest.raises(_models.ShapeError, match=r"Lines\[0\] is NULL"):
        Order.from_dict({"Id": GUID, "Total": _decimal.Decimal(1), "Pin": None, "Priority": 1, "Lines": [None]})
    with pytest.raises(ValueError, match="element"):
        V(MqlType.ARRAY, item=V(MqlType.INT32, nullable=True))
    with pytest.raises(ValueError, match="element"):
        V(MqlType.ARRAY, item=V(MqlType.ARRAY, item=V(MqlType.STRING, nullable=True)))


def _vehicle_case() -> dict[str, Any]:
    case: dict[str, Any] = next(
        case for case in load("results.json")["cases"] if case["name"] == "a polymorphic collection's rows"
    )
    return case


def _vehicle_rows() -> list[Row]:
    case = _vehicle_case()
    decoder = RowDecoder(decode_result_schema(bytes.fromhex(case["schema"])))
    return [decoder.decode(bytes.fromhex(document)) for document in case["rows"]]


def test_polymorphic_row_decodes_into_its_subtype() -> None:
    car, bike = (VEHICLES.decode(row) for row in _vehicle_rows())
    assert isinstance(car, VehiclesCar)
    assert (car.type, car.id, car.label, car.doors) == ("Car", 1, "roadster", 2)
    (expected_car, _) = _vehicle_case()["expected"]["rows"]
    assert car.meta.created_at == kit_value("DATETIME", expected_car["Meta"]["CreatedAt"])
    assert car.meta.valid_from is None
    assert isinstance(bike, VehiclesBike)
    assert bike.gears == 21
    assert VehiclesCar.from_row(_vehicle_rows()[0]) == car


def test_subtype_class_refuses_a_row_of_another_subtype() -> None:
    with pytest.raises(_models.ShapeError, match="Bike"):
        VehiclesCar.from_row(_vehicle_rows()[1])


def test_meta_has_the_engine_managed_shape() -> None:
    assert _models.Meta.__mnemic__.columns == (
        "ValidFrom",
        "ValidTo",
        "Revision",
        "CreatedBy",
        "Sealed",
        "CreatedAt",
        "SchemaVersion",
    )


def test_decoding_rows_of_a_live_answer_works_through_the_harness() -> None:
    scenario = harness.Scenario()
    scenario.connected()
    request_id = scenario.execute()
    schema = encode_schema(_ORDER_FIELDS)
    document = encode_document(_ORDER_FIELDS, [GUID, _decimal.Decimal(2), None, 1, []])
    events = scenario.server(harness.result_schema(request_id, schema), harness.row(request_id, document))
    row = events[-1].row  # type: ignore[union-attr]
    assert ORDERS.decode(row).lines == ()
