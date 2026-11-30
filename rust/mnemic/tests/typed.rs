// SPDX-License-Identifier: Apache-2.0

//! Rows read as the application's own types, over the conformance kit's `results.json` rows: `#[derive(FromRow)]`
//! and `#[derive(FromObject)]` by the columns' names in any order, through `rename`, `rename_all` and `array`, an
//! array of arrays of pins as `Vec`s of `PinnedReference`s, a polymorphic collection's subtype fields among the
//! columns after the row's own, `Meta` as `mnemic::Meta`; a column matched by its exact name or else as MQL compares
//! names, and a row of another shape refused at its first difference, every name before any value: a column no field
//! takes or whose field an earlier column took, a field no column fills, and then another type and NULL in a field
//! that is no `Option`; a discriminator by its exact name or else the first of its name; a derived enum reading a
//! polymorphic row or object as the variant of the subtype its discriminator names, as MQL compares names, a variant's
//! type read whether a trailing comma follows it or a `->` comes before a comma among its type arguments, and
//! refusing a subtype no variant names and a discriminator that is missing or no `STRING`; a row read without a model
//! by a column's exact name alone; a value type of the application's own, such as an MQL enum's, refusing a value no
//! member names with `Error::refused`, which its field's row refusal carries; and with the `serde` feature, a row
//! deserialized through the same exact values.

use std::sync::Arc;

use mnemic::{
    DateTime, Decimal, Elements, FromObject, FromRow, FromValue, Key, Meta, PinnedReference, Row, ToParameter, Uuid,
};
use mnemic_kit::{Json, from_hex, read, str_of};
use mnemic_protocol::{RowDecoder, decode_result_schema};

/// The kit's result case `name`.
fn case(name: &str) -> Json {
    let kit = read("results.json");
    kit["cases"].as_array().unwrap().iter().find(|c| c["name"] == name).unwrap_or_else(|| panic!("{name}")).clone()
}

/// The rows of the kit's result case `name`.
fn rows(name: &str) -> Vec<Row> {
    let case = case(name);
    let schema = Arc::new(decode_result_schema(&from_hex(str_of(&case["schema"]))).unwrap());
    let decoder = RowDecoder::new(Arc::clone(&schema));
    case["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| Row::new(decoder.decode(&from_hex(str_of(row))).unwrap(), Arc::clone(&schema)))
        .collect()
}

const SCALARS: &str = "every scalar type, present and null";
const NESTED: &str = "nested objects, arrays and a vector";

/// The scalar case's columns, in another order than the row's, by `rename_all`.
#[derive(Debug, PartialEq, FromRow)]
#[mnemic(rename_all = "PascalCase")]
struct Scalars {
    text: Option<String>,
    id: i32,
    i8: Option<i8>,
    i16: Option<i16>,
    i64: Option<i64>,
    f32: Option<f32>,
    f64: Option<f64>,
    dec: Option<Decimal>,
    flag: Option<bool>,
    uid: Option<mnemic::Uuid>,
    at: Option<DateTime>,
    day: Option<mnemic::DateOnly>,
    time: Option<mnemic::TimeOnly>,
    data: Option<Vec<u8>>,
}

#[test]
fn a_derived_struct_reads_a_row_by_its_columns_names() {
    let scalars: Vec<Scalars> = rows(SCALARS).iter().map(|r| r.decode().unwrap()).collect();
    assert_eq!(scalars[0].id, 1);
    assert_eq!(scalars[0].i64, Some(9_007_199_254_740_993));
    assert_eq!(scalars[0].dec.map(|d| d.to_string()), Some("12.50".to_owned()));
    assert_eq!(scalars[0].at.map(|a| a.to_string()), Some("2024-06-15T10:30:45.1234567+02:00".to_owned()));
    assert_eq!(scalars[0].data.as_deref(), Some(&[0x00, 0xff, 0x10, 0x80][..]));
    assert_eq!(scalars[1], Scalars { id: 2, ..Scalars::nulls() });
    assert_eq!(scalars[4].dec.map(|d| d.to_string()), Some("-0.00".to_owned()), "a DECIMAL keeps its scale and sign");
}

/// The scalar case's columns, each `rename` read as the compiler reads its literal: a `\u{…}` and a `\x…` escape, a
/// raw string with and without hashes and a line continuation spell the column's name.
#[derive(Debug, PartialEq, FromRow)]
#[mnemic(rename_all = "PascalCase")]
struct Spelled {
    #[mnemic(rename = "\u{49}d")]
    id: i32,
    #[mnemic(rename = r"Text")]
    text: Option<String>,
    #[mnemic(rename = r#"I8"#)]
    i8: Option<i8>,
    #[mnemic(rename = "I\x316")]
    i16: Option<i16>,
    #[mnemic(rename = "I\
                       64")]
    i64: Option<i64>,
    f32: Option<f32>,
    f64: Option<f64>,
    dec: Option<Decimal>,
    flag: Option<bool>,
    uid: Option<mnemic::Uuid>,
    at: Option<DateTime>,
    day: Option<mnemic::DateOnly>,
    time: Option<mnemic::TimeOnly>,
    data: Option<Vec<u8>>,
}

#[test]
fn a_rename_is_the_name_its_literal_spells() {
    let spelled: Vec<Spelled> = rows(SCALARS).iter().map(|r| r.decode().unwrap()).collect();
    assert_eq!((spelled[0].id, spelled[0].i64), (1, Some(9_007_199_254_740_993)));
}

impl Scalars {
    fn nulls() -> Self {
        Self {
            text: None,
            id: 0,
            i8: None,
            i16: None,
            i64: None,
            f32: None,
            f64: None,
            dec: None,
            flag: None,
            uid: None,
            at: None,
            day: None,
            time: None,
            data: None,
        }
    }
}

#[derive(Debug, PartialEq, FromObject)]
struct Address {
    #[mnemic(rename = "City")]
    city: String,
    #[mnemic(rename = "PostalCode")]
    postal_code: Option<String>,
}

#[derive(Debug, PartialEq, FromObject)]
#[mnemic(rename_all = "PascalCase")]
struct Line {
    sku: String,
    qty: i32,
}

/// The nested case, its arrays as `Vec`s, one per dimension.
#[derive(Debug, PartialEq, FromRow)]
#[mnemic(rename_all = "PascalCase")]
struct Nested {
    id: i32,
    address: Option<Address>,
    #[mnemic(array)]
    scores: Option<Vec<i32>>,
    #[mnemic(array)]
    tags: Option<Vec<String>>,
    #[mnemic(array)]
    blobs: Option<Vec<Vec<u8>>>,
    #[mnemic(array)]
    lines: Option<Vec<Line>>,
    #[mnemic(array = 2)]
    matrix: Option<Vec<Vec<i32>>>,
    embedding: Option<Vec<f32>>,
}

#[test]
fn objects_and_arrays_read_as_derived_structs_and_vecs() {
    let nested: Vec<Nested> = rows(NESTED).iter().map(|r| r.decode().unwrap()).collect();
    assert_eq!(nested[0].address, Some(Address { city: "Stockholm".into(), postal_code: Some("11122".into()) }));
    assert_eq!(nested[0].scores, Some(vec![1, -2, 3]));
    assert_eq!(nested[0].blobs, Some(vec![vec![0x00, 0xff], vec![]]));
    assert_eq!(nested[0].lines.as_ref().map(Vec::len), Some(2));
    assert_eq!(nested[0].matrix, Some(vec![vec![1, 2], vec![], vec![3]]));
    assert_eq!(nested[0].embedding, Some(vec![1.0, -0.5, 0.0]));
    assert_eq!((nested[1].blobs.clone(), nested[1].scores.clone()), (None, Some(vec![])));
}

/// An object's array, which may be NULL while its elements never are.
#[derive(Debug, FromObject)]
struct Scored {
    #[mnemic(rename = "Scores", array)]
    scores: Option<Vec<i32>>,
    #[mnemic(rename = "Matrix", array = 2)]
    matrix: Vec<Vec<i32>>,
}

#[test]
fn a_derived_array_refuses_a_null_element_and_keeps_an_empty_array_apart_from_null() {
    use mnemic::{Object, Value};
    let object = |scores: Value, matrix: Value| {
        Object::new([("Scores".to_owned(), scores), ("Matrix".to_owned(), matrix)]).unwrap()
    };
    let empty = || Value::Array(vec![]);
    let read = Scored::from_object(&object(empty(), empty())).unwrap();
    assert_eq!((read.scores, read.matrix), (Some(vec![]), vec![]), "an empty array is no NULL");
    assert_eq!(Scored::from_object(&object(Value::Null, empty())).unwrap().scores, None);
    let null = Scored::from_object(&object(empty(), Value::Null)).unwrap_err().to_string();
    assert!(null.contains("Scored.Matrix: NULL does not read as"), "NULL is no empty array: {null}");
    for (scores, matrix, column) in [
        (Value::Array(vec![Value::Int32(1), Value::Null]), empty(), "Scores"),
        (empty(), Value::Array(vec![empty(), Value::Null]), "Matrix"),
        (empty(), Value::Array(vec![Value::Array(vec![Value::Null])]), "Matrix"),
    ] {
        let refused = Scored::from_object(&object(scores, matrix)).unwrap_err().to_string();
        assert!(refused.contains(&format!("Scored.{column}: an ARRAY's element is never NULL")), "{refused}");
    }
}

/// The kit's array of arrays of pins collected from the orders' pins, whose inner `ARRAY` is the pinned one.
#[derive(Debug, FromRow)]
struct PinLists {
    #[mnemic(rename = "PinLists", array = 2)]
    pin_lists: Option<Vec<Vec<PinnedReference>>>,
}

/// The kit's orders with each element of their groups replaced by their pins: an array of pins beside an array of
/// arrays of them.
#[derive(Debug, FromRow)]
#[mnemic(rename_all = "PascalCase")]
struct ReplacedGroups {
    id: Uuid,
    #[mnemic(array)]
    pins: Option<Vec<PinnedReference>>,
    #[mnemic(array = 2)]
    groups: Option<Vec<Vec<PinnedReference>>>,
}

#[test]
fn an_array_of_arrays_of_pins_reads_as_vecs_of_pins() {
    let pin = PinnedReference::new(Key::Int64(7), 1).unwrap();
    let pins = || vec![pin.clone(), pin.clone()];
    let collected = rows("an array of arrays of pinned references, collected from arrays of them");
    let lists: Vec<_> = collected.iter().map(|r| r.decode::<PinLists>().unwrap().pin_lists).collect();
    assert_eq!(lists, [Some(vec![pins(), vec![]])]);
    let Elements(lists) = collected[0].get::<Elements<Elements<PinnedReference>>>("PinLists").unwrap();
    assert_eq!(lists.into_iter().map(|Elements(pins)| pins).collect::<Vec<_>>(), [pins(), vec![]]);
    let replaced: Vec<ReplacedGroups> =
        rows("an array of arrays of pinned references, each element replaced by an array of them")
            .iter()
            .map(|r| r.decode().unwrap())
            .collect();
    let replaced: Vec<_> = replaced.into_iter().map(|r| (r.id.to_string(), r.pins, r.groups)).collect();
    assert_eq!(
        replaced,
        [
            ("0193f2a1-7b5c-7d12-9f3b-a2c8d5e16024".to_owned(), Some(pins()), Some(vec![pins(), pins()])),
            ("0193f2a1-7b5c-7d13-a04c-b3d9e6f27135".to_owned(), Some(vec![]), Some(vec![vec![]])),
        ]
    );
}

/// A polymorphic collection's Car rows, the subtype's own field among the columns.
#[derive(Debug, FromRow)]
struct Car {
    #[mnemic(rename = "_type")]
    r#type: String,
    #[mnemic(rename = "Id")]
    id: i32,
    #[mnemic(rename = "Label")]
    label: String,
    #[mnemic(rename = "Doors")]
    doors: i32,
    #[mnemic(rename = "Meta")]
    meta: Meta,
    #[mnemic(rename = "Envelope")]
    envelope: Vec<u8>,
}

#[test]
fn a_polymorphic_rows_subtype_fields_are_among_its_columns() {
    let name = "a polymorphic collection's rows";
    let vehicles = rows(name);
    let car: Car = vehicles[0].decode().unwrap();
    assert_eq!((car.r#type.as_str(), car.id, car.label.as_str(), car.doors), ("Car", 1, "roadster", 2));
    // The server's clock wrote CreatedAt when the kit was made, so it is read from the kit, never copied.
    assert_eq!(car.meta.created_at.to_string(), str_of(&case(name)["expected"]["rows"][0]["Meta"]["CreatedAt"]));
    assert_ne!(car.envelope, Vec::<u8>::new(), "the Envelope is never NULL");
    // A Bike row has no Doors, and has Gears, which Car does not take: a column no field takes is refused before a
    // field no column fills.
    let refused = vehicles[1].decode::<Car>().unwrap_err().to_string();
    assert!(refused.contains("\"Gears\", which no field of Car takes") && !refused.contains("Doors"), "{refused}");
    // The row's own columns are read before its subtype's, so Label, which no field takes either, is refused first.
    let refused = vehicles[1].decode::<Unlabelled>().unwrap_err().to_string();
    assert!(refused.contains("\"Label\", which no field of Unlabelled takes"), "{refused}");
}

/// A polymorphic collection's rows without their Label.
#[derive(Debug, FromRow)]
#[allow(dead_code)]
struct Unlabelled {
    #[mnemic(rename = "_type")]
    r#type: String,
    #[mnemic(rename = "Id")]
    id: i32,
    #[mnemic(rename = "Meta")]
    meta: Meta,
    #[mnemic(rename = "Envelope")]
    envelope: Vec<u8>,
}

/// A polymorphic collection's Bike rows.
#[derive(Debug, FromRow)]
#[mnemic(rename_all = "PascalCase")]
struct Bike {
    id: i32,
    #[mnemic(rename = "_type")]
    r#type: String,
    label: String,
    gears: i32,
    meta: Meta,
    envelope: Vec<u8>,
}

/// A polymorphic collection's rows, a variant per subtype, each subtype named in another case than its rows'.
#[derive(Debug, FromRow)]
#[mnemic(discriminator = "_type")]
enum Vehicle {
    /// A variant's doc comment stands beside its subtype.
    #[mnemic(subtype = "car")]
    Car(Car),
    #[mnemic(subtype = "BIKE")]
    Bike(Bike),
}

/// The same rows, with no variant for a Bike.
#[derive(Debug, FromRow)]
#[allow(dead_code)]
#[mnemic(discriminator = "_type")]
enum Cars {
    #[mnemic(subtype = "Car")]
    Car(Car),
}

/// The same rows by a discriminator they do not have.
#[derive(Debug, FromRow)]
#[allow(dead_code)]
#[mnemic(discriminator = "Kind")]
enum ByKind {
    #[mnemic(subtype = "Car")]
    Car(Car),
}

#[test]
fn a_derived_enum_reads_a_polymorphic_row_as_the_variant_its_discriminator_names() {
    let vehicles = rows("a polymorphic collection's rows");
    let read: Vec<Vehicle> = vehicles.iter().map(|r| r.decode().unwrap()).collect();
    let [Vehicle::Car(car), Vehicle::Bike(bike)] = read.as_slice() else {
        panic!("a Car and a Bike: {read:?}");
    };
    assert_eq!((car.r#type.as_str(), car.id, car.doors), ("Car", 1, 2));
    assert_eq!((bike.r#type.as_str(), bike.id, bike.label.as_str(), bike.gears), ("Bike", 2, "tourer", 21));
    assert_eq!((bike.meta.revision, bike.envelope.is_empty()), (1, false));
    // A subtype no variant names, and a discriminator the row does not have, before any other name.
    let refused = vehicles[1].decode::<Cars>().unwrap_err().to_string();
    assert!(refused.contains("Cars has no subtype \"Bike\""), "{refused}");
    let refused = vehicles[0].decode::<ByKind>().unwrap_err().to_string();
    assert!(refused.contains("ByKind has no STRING discriminator \"Kind\""), "{refused}");
}

/// A row read as `T`, the type after a function type among its type arguments.
struct After<F, T>(T, std::marker::PhantomData<F>);

impl<F, T: FromRow> FromRow for After<F, T> {
    fn from_row(row: &Row) -> mnemic::Result<Self> {
        T::from_row(row).map(|read| Self(read, std::marker::PhantomData))
    }
}

/// The same rows, one variant's type followed by the trailing comma rustfmt writes when it breaks a type over lines,
/// and the other's a type whose arguments hold a `->` before a comma.
#[derive(FromRow)]
#[mnemic(discriminator = "_type")]
#[rustfmt::skip]
enum Written {
    #[mnemic(subtype = "Car")]
    Car(Car,),
    #[mnemic(subtype = "Bike")]
    Bike(After<fn() -> i32, Bike>),
}

#[test]
fn a_derived_enum_reads_a_variant_of_one_type_however_it_is_written() {
    let read: Vec<Written> = rows("a polymorphic collection's rows").iter().map(|r| r.decode().unwrap()).collect();
    let [Written::Car(car), Written::Bike(After(bike, _))] = read.as_slice() else {
        panic!("a Car and a Bike");
    };
    assert_eq!((car.doors, bike.gears), (2, 21));
}

/// A polymorphic object's Wall values.
#[derive(Debug, PartialEq, FromObject)]
#[mnemic(rename_all = "PascalCase")]
struct Wall {
    kind: String,
    #[mnemic(rename = "_type")]
    r#type: String,
    height: i32,
}

/// A polymorphic object's Door values.
#[derive(Debug, PartialEq, FromObject)]
#[mnemic(rename_all = "PascalCase")]
struct Door {
    kind: String,
    #[mnemic(rename = "_type")]
    r#type: String,
    width: i32,
}

/// A polymorphic object's values, a variant per subtype, which also read from a column.
#[derive(Debug, PartialEq, FromObject)]
#[mnemic(discriminator = "_type")]
enum Cell {
    #[mnemic(subtype = "Wall")]
    Wall(Wall),
    #[mnemic(subtype = "Door")]
    Door(Door),
}

#[test]
fn a_derived_enum_reads_a_polymorphic_object_as_the_variant_its_discriminator_names() {
    use mnemic::{Object, Value};
    let grids = rows("an array of arrays of polymorphic objects");
    let Elements(cells) = grids[0].get::<Elements<Elements<Cell>>>("Cells").unwrap();
    let cells: Vec<Vec<Cell>> = cells.into_iter().map(|e| e.0).collect();
    let wall = Cell::Wall(Wall { kind: "brick".into(), r#type: "Wall".into(), height: 3 });
    let door = Cell::Door(Door { kind: "oak".into(), r#type: "Door".into(), width: 2 });
    assert_eq!(cells, [vec![wall, door], vec![]]);
    let text = |t: &str| Value::String(t.to_owned());
    let object = |fields: Vec<(&str, Value)>| Object::new(fields.into_iter().map(|(n, v)| (n.to_owned(), v))).unwrap();
    for (fields, refusal) in [
        (vec![("Kind", text("glass")), ("_type", text("Window"))], "Cell has no subtype \"Window\""),
        (vec![("Kind", text("glass")), ("_type", Value::Int32(1))], "Cell has no STRING discriminator \"_type\""),
        (vec![("Kind", text("glass"))], "Cell has no STRING discriminator \"_type\""),
    ] {
        let refused = Cell::from_object(&object(fields)).unwrap_err().to_string();
        assert!(refused.contains(refusal), "{refused}");
    }
    let refused = <Cell as mnemic::FromValue>::from_value(&Value::Int32(1)).unwrap_err().to_string();
    assert!(refused.contains("INT32 does not read as Cell"), "{refused}");
}

/// Two fields of an object, which its names fill by their exact names or as MQL compares names.
#[derive(Debug, PartialEq, FromObject)]
struct Pair {
    #[mnemic(rename = "Name")]
    name: String,
    #[mnemic(rename = "Åsa")]
    qty: i32,
}

/// An object's fields in order, and the pair it reads as, or what its refusal names and what it never names.
type Case = (Vec<(&'static str, mnemic::Value)>, Result<Pair, (&'static str, &'static str)>);

#[test]
fn a_decoder_reads_every_name_before_any_value_and_refuses_at_the_first_difference() {
    use mnemic::{Object, Value};
    let text = |t: &str| Value::String(t.to_owned());
    let pair = |name: &str, qty: i32| Ok(Pair { name: name.to_owned(), qty });
    let cases: Vec<Case> = vec![
        (vec![("Name", text("a")), ("Åsa", Value::Int32(1))], pair("a", 1)),
        // As MQL compares names, by the shared table, in any order.
        (vec![("åSA", Value::Int32(2)), ("NAME", text("b"))], pair("b", 2)),
        // A field takes one column: the first keeps it, and a later one of its name is refused, its exact name too.
        (
            vec![("NAME", text("a")), ("Name", text("b")), ("Åsa", Value::Int32(1))],
            Err(("field \"Name\" names the field \"Name\" of Pair, which its field \"NAME\" before it fills", "")),
        ),
        (
            vec![("Name", text("a")), ("NAME", text("b")), ("Åsa", Value::Int32(1))],
            Err(("field \"NAME\" names the field \"Name\" of Pair, which its field \"Name\" before it fills", "")),
        ),
        // Every name before any value: a field the model has none for, before a value of another type ahead of it.
        (
            vec![("Name", Value::Int32(1)), ("Extra", Value::Int32(0))],
            Err(("\"Extra\", which no field of Pair takes", "Åsa")),
        ),
        // A field no column fills before a value of another type.
        (vec![("Name", Value::Int32(1))], Err(("has no field \"Åsa\", which Pair reads", "INT32"))),
        // Only the first difference: the first field missing in the model's order, the first extra in the object's.
        (vec![], Err(("has no field \"Name\", which Pair reads", "Åsa"))),
        (
            vec![("Name", text("a")), ("Åsa", Value::Int32(1)), ("X", Value::Int32(0)), ("Y", Value::Int32(0))],
            Err(("\"X\", which no field of Pair takes", "\"Y\"")),
        ),
        // The values field by field in the model's order, whatever the object's order.
        (
            vec![("Åsa", text("x")), ("Name", Value::Int32(1))],
            Err(("Pair.Name: INT32 does not read as String", "Pair.Åsa")),
        ),
        (vec![("Name", Value::Null), ("Åsa", Value::Int32(1))], Err(("Pair.Name: NULL does not read as String", ""))),
    ];
    for (fields, want) in cases {
        let object = Object::new(fields.iter().map(|(n, v)| ((*n).to_owned(), v.clone()))).unwrap();
        let read = Pair::from_object(&object);
        match (read, want) {
            (Ok(read), Ok(want)) => assert_eq!(read, want, "{fields:?}"),
            (Err(refused), Err((names, never))) => {
                let refused = refused.to_string();
                assert!(refused.contains(names), "{fields:?}: {refused}");
                assert!(never.is_empty() || !refused.contains(never), "{fields:?} names only the first: {refused}");
            }
            (read, want) => panic!("{fields:?}: {read:?}, not {want:?}"),
        }
    }
}

#[test]
fn a_discriminator_is_the_column_of_its_exact_name_or_else_the_first_of_its_name() {
    use mnemic::__derive::object_discriminator;
    use mnemic::{Object, Value};
    let object =
        |fields: &[(&str, Value)]| Object::new(fields.iter().map(|(n, v)| ((*n).to_owned(), v.clone()))).unwrap();
    let text = |t: &str| Value::String(t.to_owned());
    let read = |fields: &[(&str, Value)]| object_discriminator(&object(fields), "_type", "Vehicles");
    assert_eq!(read(&[("_TYPE", text("car")), ("_type", text("bike"))]).unwrap(), "bike", "its exact name first");
    assert_eq!(read(&[("_Type", text("car")), ("_TYPE", text("bike"))]).unwrap(), "car", "else the first of its name");
    for refused in [&[("_type", Value::Null)][..], &[("_type", Value::Int32(1))], &[("type", text("car"))]] {
        let message = read(refused).unwrap_err().to_string();
        assert!(message.contains("Vehicles has no STRING discriminator \"_type\""), "{refused:?}: {message}");
    }
}

#[test]
fn a_row_read_without_a_model_finds_only_the_column_of_exactly_its_name() {
    let row = &rows(SCALARS)[0];
    assert_eq!(row.get::<i32>("Id").unwrap(), 1);
    assert_eq!(row.get::<i32>("id").unwrap_err().to_string(), "mnemic: the row has no column \"id\"");
    assert_eq!(row.get::<i32>(99).unwrap_err().to_string(), "mnemic: the row has no column 99");
    let wrong = row.get::<bool>("Id").unwrap_err().to_string();
    assert_eq!(wrong, "mnemic: the column \"Id\": INT32 does not read as bool");
    assert_eq!((row.value("ID"), row.value("Id").is_some()), (None, true));
    let core = row.clone().into_inner();
    assert_eq!(
        (core.get("id"), core.position("Id")),
        (None, Some(row.names().iter().position(|n| n == "Id").unwrap()))
    );
    let nested = &rows(NESTED)[0];
    let Some(mnemic::Value::Object(address)) = nested.value("Address") else {
        panic!("the nested case's Address is an object")
    };
    assert_eq!((address.get("city"), address.get("City").is_some()), (None, true));
}

// The refused shapes are never built, so their fields are never read.
#[derive(Debug, FromRow)]
#[mnemic(rename_all = "PascalCase")]
#[allow(dead_code)]
struct TooFew {
    id: i32,
}

#[derive(Debug, FromRow)]
#[mnemic(rename_all = "PascalCase")]
#[allow(dead_code)]
struct TooMany {
    id: i32,
    text: Option<String>,
    missing: Option<i32>,
}

#[derive(Debug, FromRow)]
#[mnemic(rename_all = "PascalCase")]
#[allow(dead_code)]
struct WrongType {
    id: i64,
    i8: Option<i8>,
    text: Option<i32>,
}

#[derive(Debug, FromRow)]
#[mnemic(rename_all = "PascalCase")]
#[allow(dead_code)]
struct NotNull {
    id: i32,
    text: String,
}

/// The nested case with its Blobs required, which the second row leaves NULL.
#[derive(Debug, FromRow)]
#[mnemic(rename_all = "PascalCase")]
#[allow(dead_code)]
struct BlobsRequired {
    id: i32,
    address: Option<Address>,
    #[mnemic(array)]
    scores: Option<Vec<i32>>,
    #[mnemic(array)]
    tags: Option<Vec<String>>,
    #[mnemic(array)]
    blobs: Vec<Vec<u8>>,
    #[mnemic(array)]
    lines: Option<Vec<Line>>,
    #[mnemic(array = 2)]
    matrix: Option<Vec<Vec<i32>>>,
    embedding: Option<Vec<f32>>,
}

#[test]
fn a_row_of_another_shape_is_refused() {
    let id_text = rows("a parameter in the filter");
    let extra = id_text[0].decode::<TooFew>().unwrap_err().to_string();
    assert!(extra.contains("\"Text\"") && extra.contains("no field of TooFew"), "{extra}");
    let missing = id_text[0].decode::<TooMany>().unwrap_err().to_string();
    assert!(missing.contains("\"Missing\""), "{missing}");
    let scalars = rows(SCALARS);
    let wrong = scalars[0].decode::<WrongType>().unwrap_err().to_string();
    assert!(wrong.contains("WrongType"), "{wrong}");
    assert!(id_text[0].decode::<NotNull>().is_ok(), "the filter's row has its Text");
    let null = scalars[1].decode::<Scalars>().map(|s| s.text);
    assert_eq!(null.unwrap(), None, "NULL reads as None in an Option");
    let nested = rows(NESTED);
    assert!(nested[0].decode::<BlobsRequired>().is_ok());
    let required = nested[1].decode::<BlobsRequired>().unwrap_err().to_string();
    assert!(required.contains("Blobs"), "NULL in a field that is no Option: {required}");
}

/// A type of the application's own for a column's values, written as it writes one for an MQL enum: a member per
/// value, binding as its value, and refusing a value no member names with a refusal of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rank {
    Second,
    Third,
}

impl FromValue for Rank {
    fn from_value(value: &mnemic::Value) -> mnemic::Result<Self> {
        match i32::from_value(value)? {
            2 => Ok(Self::Second),
            3 => Ok(Self::Third),
            other => Err(mnemic::Error::refused(format!("{other} is no member of Rank"))),
        }
    }
}

impl ToParameter for Rank {
    fn to_parameter(&self) -> mnemic::Result<mnemic::Param> {
        Ok(mnemic::Param::Int32(match self {
            Self::Second => 2,
            Self::Third => 3,
        }))
    }
}

/// The filter's row, its Id read as a `Rank`, which has no member of its value.
#[derive(Debug, FromRow)]
#[mnemic(rename_all = "PascalCase")]
#[allow(dead_code)]
struct Ranked {
    id: Rank,
    text: Option<String>,
}

#[test]
fn a_type_of_the_applications_own_refuses_a_value_as_the_clients_types_do() {
    assert_eq!(Rank::from_value(&mnemic::Value::Int32(3)).unwrap(), Rank::Third);
    assert_eq!(Rank::Second.to_parameter().unwrap(), mnemic::Param::Int32(2));
    let mnemic::Error::Refused(refusal) = Rank::from_value(&mnemic::Value::Int32(1)).unwrap_err() else {
        panic!("a value no member names is a refusal");
    };
    assert_eq!((refusal.message(), refusal.rule()), ("1 is no member of Rank", None));
    // A field of the type refuses the row as a field of the client's own types does, naming the field.
    let refused = rows("a parameter in the filter")[0].decode::<Ranked>().unwrap_err();
    assert!(matches!(refused, mnemic::Error::Refused(_)), "{refused:?}");
    assert_eq!(refused.to_string(), "mnemic: Ranked.Id: 1 is no member of Rank");
}

#[cfg(feature = "serde")]
mod serde_rows {
    use serde::Deserialize;

    use super::{NESTED, SCALARS, rows};

    #[derive(Debug, Deserialize, PartialEq)]
    #[serde(rename_all = "PascalCase")]
    struct Scalars {
        id: i32,
        #[serde(rename = "I64")]
        i64: Option<i64>,
        dec: Option<String>,
        #[serde(deserialize_with = "mnemic::serde::parsed_option")]
        at: Option<mnemic::DateTime>,
        #[serde(default, deserialize_with = "mnemic::serde::parsed_option")]
        uid: Option<mnemic::Uuid>,
        text: Option<String>,
        #[serde(with = "serde_bytes_like")]
        data: Option<Vec<u8>>,
    }

    /// Bytes read as bytes, which serde's `Vec<u8>` reads as a sequence otherwise.
    mod serde_bytes_like {
        pub(super) fn deserialize<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Vec<u8>>, D::Error> {
            struct Bytes;
            impl<'de> serde::de::Visitor<'de> for Bytes {
                type Value = Option<Vec<u8>>;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("BYTES or NULL")
                }
                fn visit_none<E>(self) -> Result<Self::Value, E> {
                    Ok(None)
                }
                fn visit_some<D: serde::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
                    d.deserialize_bytes(self)
                }
                fn visit_bytes<E>(self, v: &[u8]) -> Result<Self::Value, E> {
                    Ok(Some(v.to_vec()))
                }
            }
            d.deserialize_option(Bytes)
        }
    }

    #[test]
    fn a_row_deserializes_through_the_exact_values() {
        let row = &rows(SCALARS)[0];
        let scalars: Scalars = row.deserialize().unwrap();
        assert_eq!(scalars.id, 1);
        assert_eq!(scalars.i64, Some(9_007_199_254_740_993));
        assert_eq!(scalars.dec.as_deref(), Some("12.50"), "a DECIMAL is its exact text");
        assert_eq!(scalars.at.map(mnemic::DateTime::offset_minutes), Some(120));
        assert!(scalars.uid.is_some());
        assert_eq!(scalars.data.as_deref(), Some(&[0x00, 0xff, 0x10, 0x80][..]));
        let pair = &rows("a parameter in the filter")[0];
        let (id, text): (i32, Option<String>) = pair.deserialize().unwrap();
        assert_eq!((id, text.is_some()), (1, true), "a tuple takes the columns in their order");
    }

    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "PascalCase")]
    #[allow(dead_code)]
    struct DecimalAsFloat {
        dec: Option<f64>,
    }

    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "PascalCase")]
    #[allow(dead_code)]
    struct Narrow {
        #[serde(rename = "I64")]
        i64: Option<i32>,
    }

    #[test]
    fn a_value_a_type_cannot_hold_exactly_is_refused() {
        #[derive(Deserialize)]
        #[allow(dead_code)]
        struct OnlyI64 {
            #[serde(rename = "I64")]
            i64: Option<f64>,
        }
        let row = &rows(SCALARS)[0];
        let object = row_object(row, &["I64"]);
        assert!(mnemic::serde::from_value::<OnlyI64>(&object).is_err(), "2^53 + 1 is no f64");
        let object = row_object(row, &["Dec"]);
        assert!(mnemic::serde::from_value::<DecimalAsFloat>(&object).is_err(), "a DECIMAL is no binary float");
        let object = row_object(row, &["I64"]);
        assert!(mnemic::serde::from_value::<Narrow>(&object).is_err(), "an INT64 beyond i32 refuses an i32");
        let nested = &rows(NESTED)[0];
        let matrix: Vec<Vec<i32>> = mnemic::serde::from_value(nested.value("Matrix").unwrap()).unwrap();
        assert_eq!(matrix, vec![vec![1, 2], vec![], vec![3]]);
    }

    /// The nested case's arrays, each of which may be NULL, while their elements never are.
    #[derive(Debug, Deserialize, PartialEq)]
    #[serde(rename_all = "PascalCase")]
    struct Arrays {
        scores: Option<Vec<i32>>,
        tags: Option<Vec<String>>,
        matrix: Option<Vec<Vec<i32>>>,
    }

    #[test]
    fn an_array_is_a_sequence_of_elements_that_are_never_null() {
        use mnemic::Value;
        use mnemic::serde::from_value;

        let nested = rows(NESTED);
        let arrays: Vec<Arrays> = nested.iter().map(|r| r.deserialize().unwrap()).collect();
        let tags = ["a", "", "åäö"].map(str::to_owned).to_vec();
        let matrix = vec![vec![1, 2], vec![], vec![3]];
        assert_eq!(arrays[0], Arrays { scores: Some(vec![1, -2, 3]), tags: Some(tags), matrix: Some(matrix) });
        // An empty array is an empty sequence and NULL is None, never the one for the other.
        assert_eq!(arrays[1], Arrays { scores: Some(vec![]), tags: Some(vec![]), matrix: None });
        assert_eq!(from_value::<Option<Vec<i32>>>(&Value::Array(vec![])).unwrap(), Some(vec![]));
        assert_eq!(from_value::<Option<Vec<i32>>>(&Value::Null).unwrap(), None);
        assert!(from_value::<Vec<i32>>(&Value::Null).is_err(), "NULL is no empty array");
        // A NULL element is refused as a value no array holds, an Option element included.
        let holding_null = Value::Array(vec![Value::Int32(1), Value::Null]);
        let nested_null = Value::Array(vec![Value::Array(vec![]), Value::Null]);
        for refusal in [
            from_value::<Vec<Option<i32>>>(&holding_null).map(drop),
            from_value::<Vec<i32>>(&holding_null).map(drop),
            from_value::<Vec<Option<Vec<i32>>>>(&nested_null).map(drop),
        ] {
            let message = refusal.unwrap_err().to_string();
            assert!(message.contains("an ARRAY's element is never NULL"), "{message}");
        }
        assert_eq!(from_value::<Vec<Option<i32>>>(&Value::Array(vec![Value::Int32(1)])).unwrap(), [Some(1)]);
    }

    /// An OBJECT of some of a row's columns.
    fn row_object(row: &mnemic::Row, names: &[&str]) -> mnemic::Value {
        let fields = names.iter().map(|n| ((*n).to_owned(), row.value(*n).unwrap().clone()));
        mnemic::Value::Object(mnemic::Object::new(fields).unwrap())
    }
}
