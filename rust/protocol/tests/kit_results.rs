// SPDX-License-Identifier: Apache-2.0

//! Every case of `results.json` decoded offline, its schema and rows compared with what they decode to, and every
//! malformed schema and row refused (`conformance.md#resultsjson`). The `row` fuzz target, which builds without the
//! submodule, holds one case's schema of its own, held here to the pinned kit's.

use std::path::Path;
use std::sync::Arc;

use mnemic_kit::{Json, compare_row, from_hex, read, schema_json, str_of};
use mnemic_protocol::{RowDecoder, decode_result_schema};

#[test]
fn every_case_decodes_to_its_schema_and_rows() {
    let kit = read("results.json");
    let cases = kit["cases"].as_array().expect("cases");
    assert!(!cases.is_empty(), "results.json holds no case");
    for case in cases {
        let name = str_of(&case["name"]);
        let schema = decode_result_schema(&from_hex(str_of(&case["schema"])))
            .unwrap_or_else(|e| panic!("{name}: the schema is refused: {e}"));
        let expected = &case["expected"];
        assert_eq!(schema_json(&schema), expected["schema"], "{name}: the schema");
        let decoder = RowDecoder::new(Arc::new(schema));
        let rows = case["rows"].as_array().expect("rows");
        let wanted = expected["rows"].as_array().expect("expected rows");
        assert_eq!(rows.len(), wanted.len(), "{name}: the row count");
        let extensions = expected.get("extensions").and_then(Json::as_array);
        for (i, row) in rows.iter().enumerate() {
            let got = decoder.decode(&from_hex(str_of(row))).unwrap_or_else(|e| panic!("{name}: row {i}: {e}"));
            if let Err(e) = compare_row(decoder.schema(), &got, &wanted[i], extensions.map(|e| &e[i])) {
                panic!("{name}: row {i}: {e}");
            }
            if extensions.is_none() {
                assert!(got.extension().is_none(), "{name}: row {i} has an extension");
            }
        }
    }
}

#[test]
fn every_malformed_schema_and_row_is_refused() {
    let kit = read("results.json");
    let malformed = kit["malformed"].as_array().expect("malformed");
    assert!(!malformed.is_empty(), "results.json holds no malformed entry");
    for m in malformed {
        let name = str_of(&m["name"]);
        let schema = decode_result_schema(&from_hex(str_of(&m["schema"])));
        let rows = m.get("rows").and_then(Json::as_array).cloned().unwrap_or_default();
        if rows.is_empty() {
            assert!(schema.is_err(), "{name}: the malformed schema was accepted");
            continue;
        }
        let schema = schema.unwrap_or_else(|e| panic!("{name}: the sound schema is refused: {e}"));
        let decoder = RowDecoder::new(Arc::new(schema));
        for row in rows {
            assert!(decoder.decode(&from_hex(str_of(&row))).is_err(), "{name}: the malformed row was accepted");
        }
    }
}

#[test]
fn the_row_fuzz_targets_schema_is_the_kits() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../fuzz/fuzz_targets/row.rs");
    let source = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let (_, after) = source.split_once("const SCHEMA: &str = concat!(").expect("the target's SCHEMA");
    let (literals, _) = after.split_once(");").expect("the end of the target's SCHEMA");
    let schema: String = literals.split('"').skip(1).step_by(2).collect();
    let kit = read("results.json");
    let case = kit["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .find(|c| c["name"] == "nested objects, arrays and a vector")
        .expect("the case the target names");
    assert_eq!(schema, str_of(&case["schema"]), "the row fuzz target's SCHEMA is not the kit's");
}
