// SPDX-License-Identifier: Apache-2.0

//! Every vector of `parameters.json`: each value encodes to its tag and bytes, and each tag and bytes decode back to
//! the value (`conformance.md#parametersjson`).

use mnemic_kit::{from_hex, param_of, param_value, read, same_value, str_of, to_hex};
use mnemic_protocol::{Param, Type};

#[test]
fn every_parameter_vector_encodes_and_decodes() {
    let kit = read("parameters.json");
    let vectors = kit["parameters"].as_array().expect("parameters");
    assert!(!vectors.is_empty(), "parameters.json holds no vector");
    let mut failures = Vec::new();
    for v in vectors {
        let name = str_of(&v["name"]);
        let type_name = str_of(&v["type"]);
        let tag = u8::try_from(v["tag"].as_u64().expect("tag")).expect("tag byte");
        let bytes = from_hex(str_of(&v["bytes"]));
        let value = param_of(type_name, &v["value"]);
        let mut encoded = Vec::new();
        if let Err(e) = value.encode(&mut encoded) {
            failures.push(format!("{name}: encoding failed: {e}"));
            continue;
        }
        if encoded[0] != tag {
            failures.push(format!("{name}: tag {}, want {tag}", encoded[0]));
        }
        let exact = v.get("encodeExact").and_then(serde_json::Value::as_bool).unwrap_or(true);
        if exact && encoded[1..] != bytes[..] {
            failures.push(format!("{name}: bytes {}, want {}", to_hex(&encoded[1..]), to_hex(&bytes)));
        }
        match Param::decode(tag, &bytes) {
            Err(e) => failures.push(format!("{name}: decoding failed: {e}")),
            Ok((decoded, used)) => {
                if used != bytes.len() {
                    failures.push(format!("{name}: decoding read {used} of {} bytes", bytes.len()));
                }
                if type_name == "NULL" {
                    if decoded != Param::Null {
                        failures.push(format!("{name}: NULL decoded to {decoded:?}"));
                    }
                } else {
                    let t = Type::from_name(type_name).expect("type");
                    if let Err(e) = same_value(t, &param_value(&decoded), &v["value"]) {
                        failures.push(format!("{name}: {e}"));
                    }
                }
            }
        }
    }
    assert!(failures.is_empty(), "{} of {} vectors fail:\n{}", failures.len(), vectors.len(), failures.join("\n"));
}

/// Values outside their tag's domain: a tag above 14, a negative length, a cut-short or invalid STRING, a BOOL of 2,
/// a DATETIME beyond the largest offset or past the range, a DATEONLY and a TIMEONLY past their ranges, a DECIMAL of
/// scale 29 or with a reserved bit, and a VECTOR of no components or with a NaN.
#[test]
fn every_tag_refuses_bytes_outside_its_domain() {
    let refused: [(u8, &str); 12] = [
        (15, ""),
        (1, "ffffffff"),
        (1, "02000000ff00"),
        (5, "02"),
        (7, "0000000000000000f003"),
        (7, "ffffffffffffffff0000"),
        (9, "dbb93700"),
        (10, "00c0692ac9000000"),
        (11, "00000000000000000000000000001d00"),
        (11, "00000000000000000000000001000000"),
        (14, "00000000"),
        (14, "010000000000c07f"),
    ];
    for (tag, hex) in refused {
        assert!(Param::decode(tag, &from_hex(hex)).is_err(), "tag {tag} with {hex} decoded");
    }
}
