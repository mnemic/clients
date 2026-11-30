// SPDX-License-Identifier: Apache-2.0

//! The file generated from the catalog of odd names compiled: names holding every line break and a character that
//! turns the text's direction, which no `//` comment can hold, names holding a quote, comment delimiters, a backslash
//! and a backtick, names of letters and digits no identifier holds, and names Rust keeps for itself, the prelude's types
//! the generated fields name and keywords, which take a number or an underscore. Its descriptors and decoders hold every
//! name exactly, and the core reads each descriptor back into the names the catalog gave. The live test decodes the
//! server's rows with it.

// The golden file is the generator's own output, which the workspace's rustfmt settings must not rewrite.
#[rustfmt::skip]
#[path = "golden/odd_names.rs"]
mod odd_names;

use mnemic::{Collection, FromValue, Param, ToParameter, Value};
use mnemic_protocol::read_names;
use odd_names::{
    BreaksCustomers, BreaksMood, BreaksOrders, BreaksOrdersFields, BreaksVehicles, BreaksVehiclesFields, Option2,
    PreludeKinds, PreludeValuesFields, Self2, String2, Vec2,
};

const BREAKS: &str = "\n\r\u{85}\u{2028}\u{2029}\u{202e}";

/// A quote, both block comment delimiters, a backslash, a backtick and a line comment's delimiter.
const MARKS: &str = "\" */ /* \\ ` //";

#[test]
fn the_descriptors_hold_every_name_exactly() {
    for (descriptor, parts) in [
        (BreaksCustomers::NAME, ["Breaks".to_owned(), format!("Customers{BREAKS}")]),
        (BreaksOrders::NAME, ["Breaks".to_owned(), format!("Orders{BREAKS}")]),
        (BreaksVehicles::NAME, ["Breaks".to_owned(), format!("Vehicles{BREAKS}")]),
        (PreludeKinds::NAME, ["Prelude".to_owned(), format!("Kinds{MARKS}")]),
    ] {
        assert_eq!(read_names(descriptor).unwrap(), parts, "{descriptor:?}");
    }
    for (field, name) in [
        (BreaksOrdersFields::ADDRESS, format!("Address{BREAKS}")),
        (BreaksOrdersFields::LINES, format!("Lines{BREAKS}")),
        (BreaksOrdersFields::PART, format!("Part{BREAKS}")),
        (BreaksOrdersFields::AREA_M2, "Area m\u{b2}".to_owned()),
        (BreaksOrdersFields::A1_2_X, "\u{24b6}\u{bd} x".to_owned()),
        (BreaksVehiclesFields::DOORS, "Doors".to_owned()),
        (PreludeValuesFields::MARKS, format!("Marks{MARKS}")),
        (PreludeValuesFields::SELF_, "Self".to_owned()),
        (PreludeValuesFields::CRATE, "crate".to_owned()),
    ] {
        assert_eq!(read_names(field).unwrap(), [name], "{field:?}");
    }
    assert_eq!(<BreaksVehicles as Collection>::DISCRIMINATOR, Some("_type"));
}

#[test]
fn an_enum_whose_name_holds_line_breaks_binds_and_reads_its_members() {
    assert_eq!(BreaksMood::Calm.to_parameter().unwrap(), Param::Int32(1));
    assert_eq!(BreaksMood::from_value(&Value::Int32(1)).unwrap(), BreaksMood::Calm);
    let refused = BreaksMood::from_value(&Value::Int32(2)).unwrap_err().to_string();
    assert!(refused.contains(&format!("Mood{BREAKS}")), "the refusal names the enum as the catalog does: {refused}");
    assert_eq!(odd_names::ĸ::One.value(), 1);
}

#[test]
fn names_rust_keeps_for_itself_take_a_number_and_shadow_nothing() {
    // `[Self]`, `[Vec]`, `[Option]` and `[String]` take numbers, so the file's own `Option`, `Vec` and `String` stay
    // the prelude's, which its other fields name.
    assert_eq!((Self2::Self2.value(), Self2::None.value(), Vec2::Some.value()), (1, 2, 1));
    assert_eq!(Self2::from_value(&Value::Int32(1)).unwrap(), Self2::Self2);
    let (wrapped, text) = (Option2 { vec: 2 }, String2 { some: Some(3) });
    assert_eq!((wrapped.vec, text.some), (2, Some(3)));
}
