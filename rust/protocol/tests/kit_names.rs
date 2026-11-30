// SPDX-License-Identifier: Apache-2.0

//! Every vector of `names.json` (`conformance.md#namesjson`): each written name written as its text and read back,
//! a result field taking it exactly where the kit says a field may; each refused name refused by its rule; each read
//! text read as its name and each unread text refused by its rule; and each statement scanned, every `[` outside its
//! strings, comments and names opening what the kit says, where it says, up to where it says.

use mnemic_kit::{Json, from_hex, read, str_of};
use mnemic_protocol::{NameRule, Scanner, TokenKind, decode_result_schema, read_name, write_name};

fn entries<'a>(kit: &'a Json, list: &str) -> &'a [Json] {
    let entries = kit[list].as_array().unwrap_or_else(|| panic!("names.json has no {list}"));
    assert!(!entries.is_empty(), "names.json holds no {list} entry");
    entries
}

/// A result schema of an `INT32` key `Id` and a nullable `STRING` named `name`, as the kit's malformed vectors are.
fn schema_with_field(name: &str) -> Vec<u8> {
    let mut bytes = from_hex("ff010100000000000200010200020049640c0100");
    bytes.extend_from_slice(&u16::try_from(name.len()).unwrap().to_le_bytes());
    bytes.extend_from_slice(name.as_bytes());
    bytes
}

#[test]
fn every_written_name_is_written_as_its_text_and_reads_back() {
    let kit = read("names.json");
    for v in entries(&kit, "written") {
        let (case, name, text) = (str_of(&v["case"]), str_of(&v["name"]), str_of(&v["text"]));
        assert_eq!(write_name(name).as_deref(), Ok(text), "{case}");
        assert_eq!(read_name(text).as_deref(), Ok(name), "{case}: read back");
        let field = decode_result_schema(&schema_with_field(name));
        assert_eq!(field.is_ok(), v["field"] == Json::Bool(true), "{case}: a result field named {name:?}: {field:?}");
    }
}

#[test]
fn every_refused_name_is_refused_by_its_rule() {
    let kit = read("names.json");
    for v in entries(&kit, "refused") {
        let case = str_of(&v["case"]);
        let refused = write_name(str_of(&v["name"])).map_err(NameRule::as_str);
        assert_eq!(refused, Err(str_of(&v["rule"])), "{case}");
    }
}

#[test]
fn every_read_text_reads_as_its_name() {
    let kit = read("names.json");
    for v in entries(&kit, "read") {
        assert_eq!(read_name(str_of(&v["text"])).as_deref(), Ok(str_of(&v["name"])), "{}", str_of(&v["case"]));
    }
}

#[test]
fn every_unread_text_is_refused_by_its_rule() {
    let kit = read("names.json");
    for v in entries(&kit, "unread") {
        let refused = read_name(str_of(&v["text"])).map_err(NameRule::as_str);
        assert_eq!(refused, Err(str_of(&v["rule"])), "{}", str_of(&v["case"]));
    }
}

/// What each `[` of `text` opens, as the kit writes it: its offset, the offset just past it, and its kind, with offsets
/// in UTF-16 code units.
fn opens(text: &str) -> Vec<Json> {
    let utf16 = |byte: usize| text[..byte].encode_utf16().count();
    let mut found: Vec<(usize, usize, &str)> = Vec::new();
    let mut arrays = Vec::new();
    for token in Scanner::new(text) {
        match token.kind {
            TokenKind::Name => found.push((token.start, token.end, "name")),
            TokenKind::ElementMarker => found.push((token.start, token.end, "element")),
            TokenKind::ArrayOpen => {
                arrays.push(found.len());
                found.push((token.start, token.start, "array"));
            }
            TokenKind::ArrayClose => {
                let open = arrays.pop().expect("an array close closes an array");
                found[open].1 = token.end;
            }
            _ => {}
        }
    }
    found
        .into_iter()
        .map(|(at, end, kind)| serde_json::json!({ "at": utf16(at), "end": utf16(end), "kind": kind }))
        .collect()
}

#[test]
fn every_statement_opens_what_the_kit_says_at_each_bracket() {
    let kit = read("names.json");
    for v in entries(&kit, "brackets") {
        let text = str_of(&v["text"]);
        assert_eq!(Json::Array(opens(text)), v["opens"], "{}: {text}", str_of(&v["case"]));
    }
}
