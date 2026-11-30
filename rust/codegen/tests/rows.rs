// SPDX-License-Identifier: Apache-2.0

//! The golden file compiled, and its types decoding the rows of the conformance kit's `results.json` whose
//! collections the recorded catalog holds: a polymorphic collection's rows as the variant of their subtype, a
//! subtype's fields holding their defaults in a row written before they were declared, an array of arrays of
//! polymorphic objects, a named
//! type, an enum and pinned references; and a row of another shape refused, a projection without `Meta`, an enum
//! value no member names and a subtype no variant names among them.

// The golden file is the generator's own output, which the workspace's rustfmt settings must not rewrite.
#[rustfmt::skip]
#[path = "golden/catalog.rs"]
mod catalog;

use std::sync::Arc;

use catalog::{
    BillingStatus, KitCatalog, KitColor, KitFleet, KitGridsCells, KitMoney, KitVehicles, KitVehiclesBike,
    KitVehiclesCar, String2,
};
use mnemic::{Collection, Elements, FromObject, FromValue, Object, PinnedReference, Row, Value};
use mnemic_kit::{from_hex, read, str_of};
use mnemic_protocol::{RowDecoder, decode_result_schema};

/// The rows of the kit's result case `name`, as the client hands them over.
fn rows(name: &str) -> Vec<Row> {
    let kit = read("results.json");
    let case = kit["cases"].as_array().unwrap().iter().find(|c| c["name"] == name).unwrap_or_else(|| panic!("{name}"));
    let schema = Arc::new(decode_result_schema(&from_hex(str_of(&case["schema"]))).unwrap());
    let decoder = RowDecoder::new(Arc::clone(&schema));
    case["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| Row::new(decoder.decode(&from_hex(str_of(row))).unwrap(), Arc::clone(&schema)))
        .collect()
}

#[test]
fn a_polymorphic_collections_rows_read_as_the_variant_of_their_subtype() {
    let vehicles: Vec<KitVehicles> =
        rows("a polymorphic collection's rows").iter().map(|r| r.decode().unwrap()).collect();
    let [KitVehicles::Car(car), KitVehicles::Bike(bike)] = vehicles.as_slice() else {
        panic!("a Car and a Bike: {vehicles:?}");
    };
    let KitVehiclesCar { id, label, doors, meta, envelope, .. } = car;
    assert_eq!((*id, label.as_str(), *doors), (1, "roadster", 2));
    assert_eq!((meta.revision, meta.valid_from, meta.schema_version), (1, None, 1));
    assert!(!envelope.is_empty(), "the Envelope is never NULL");
    let KitVehiclesBike { gears, r#type, .. } = bike;
    assert_eq!((*gears, r#type.as_str()), (21, "Bike"));
    assert_eq!(<KitVehicles as Collection>::DISCRIMINATOR, Some("_type"));
    assert_eq!(<KitVehicles as Collection>::NAME, "[Kit].[Vehicles]");
    assert_eq!(catalog::KitVehiclesFields::DOORS, "[Doors]");
}

#[test]
fn a_subtypes_fields_hold_their_defaults_in_a_row_written_before_they_were_declared() {
    let fleet: Vec<KitFleet> =
        rows("subtype fields added after the rows were written").iter().map(|r| r.decode().unwrap()).collect();
    let [KitFleet::Truck(truck), KitFleet::Trailer(trailer)] = fleet.as_slice() else {
        panic!("a Truck and a Trailer: {fleet:?}");
    };
    // A NOT NULL field a subtype gained is no Option: every stored value took its default.
    assert_eq!((truck.axles, truck.payload, truck.note.as_deref()), (3, 40, None));
    assert_eq!(trailer.length, 12);
}

#[test]
fn nested_values_read_as_their_generated_types() {
    let grids = rows("an array of arrays of polymorphic objects");
    let Elements(cells) = grids[0].get::<Elements<Elements<KitGridsCells>>>("Cells").unwrap();
    let cells: Vec<Vec<KitGridsCells>> = cells.into_iter().map(|e| e.0).collect();
    match cells.as_slice() {
        [first, second] if second.is_empty() => match first.as_slice() {
            [KitGridsCells::Wall(wall), KitGridsCells::Door(door)] => {
                assert_eq!((wall.kind.as_str(), wall.height, door.width), ("brick", 3, 2));
            }
            other => panic!("a Wall and a Door: {other:?}"),
        },
        other => panic!("two rows of cells: {other:?}"),
    }
    let catalog_row = &rows("a default, computed columns, an enum and a named type with its checks")[0];
    assert_eq!(catalog_row.get::<Option<KitColor>>("Color").unwrap(), Some(KitColor::Green));
    let price: Option<KitMoney> = catalog_row.get("Price").unwrap();
    assert_eq!(price.map(|p| (p.amount.to_string(), p.currency)), Some(("9.50".to_owned(), "SEK".to_owned())));
    let orders = &rows("a reference, a pinned reference and an array of them")[0];
    let pin: Option<PinnedReference> = orders.get("Pin").unwrap();
    assert_eq!(pin.map(|p| p.revision()), Some(1));
    // A named type called `[String]` is its own struct beside the built-in STRING, which a bare keyword names.
    let keywords = &rows("type keywords beside types named with their letters, which only a bracketed name names")[0];
    let (text, named): (Option<String>, Option<String2>) = (keywords.get("S").unwrap(), keywords.get("Named").unwrap());
    assert_eq!((text.as_deref(), named), (Some("x"), Some(String2 { some: Some(7) })));
}

#[test]
fn a_row_of_another_shape_is_refused() {
    // The projection leaves out Meta, which a row of the collection carries.
    let projected = &rows("a default, computed columns, an enum and a named type with its checks")[0];
    let missing = projected.decode::<KitCatalog>().unwrap_err();
    assert!(missing.to_string().contains("\"Meta\""), "{missing}");
    // A polymorphic value of a subtype no variant names, and one without its discriminator.
    let text = |t: &str| Value::String(t.to_owned());
    let cell = |fields: Vec<(&str, Value)>| Object::new(fields.into_iter().map(|(n, v)| (n.to_owned(), v))).unwrap();
    let window = KitGridsCells::from_object(&cell(vec![("Kind", text("glass")), ("_type", text("Window"))]));
    assert!(window.unwrap_err().to_string().contains("KitGridsCells has no subtype \"Window\""));
    let untyped = KitGridsCells::from_object(&cell(vec![("Kind", text("glass"))])).unwrap_err();
    assert!(untyped.to_string().contains("KitGridsCells has no STRING discriminator \"_type\""), "{untyped}");
    let unknown = BillingStatus::from_value(&Value::Int32(9)).unwrap_err();
    assert!(unknown.to_string().contains("[Billing].[Status]"), "{unknown}");
    assert_eq!(BillingStatus::from_value(&Value::Int32(3)).unwrap(), BillingStatus::ItsRefunded);
    let wrong = BillingStatus::from_value(&Value::Int64(3)).unwrap_err();
    assert!(wrong.to_string().contains("no member"), "{wrong}");
    assert!(matches!(mnemic::ToParameter::to_parameter(&BillingStatus::Paid).unwrap(), mnemic::Param::Int32(2)));
}
