// SPDX-License-Identifier: Apache-2.0

//! Result schemas of nested arrays the kit holds no malformed vector of, offline. The pinned flag sits on the
//! innermost `ARRAY`, whose elements are the pins, alone (`rows.md#pinned-references`): `results.json` holds that
//! schema and the flag set on the pins' key or on the outer `ARRAY` beside the inner one's, and here the flag set on
//! the pins' key or on the outer `ARRAY` while the inner `ARRAY` does not carry it is malformed too. No element is
//! ever NULL, so an element field flagged nullable is malformed at any depth (`result-schema.md#field-flags`): the kit
//! holds it on an array's element and on an inner array's, and here on the elements of an array of arrays of pins and
//! three arrays deep.

use mnemic_kit::from_hex;
use mnemic_protocol::decode_result_schema;

/// One `ARRAY` named `All` with the flags `outer`, whose element is an `ARRAY` with the flags `inner` of `INT64`
/// elements with the flags `leaf`, each flag word as its little-endian hex.
fn lists(outer: &str, inner: &str, leaf: &str) -> Vec<u8> {
    from_hex(&format!("ff0100000000000001000f{outer}0300416c6c0f{inner}0700456c656d656e7402{leaf}0700456c656d656e74"))
}

/// One nullable `ARRAY` named `All` of arrays of arrays of `INT32` elements with the flags `leaf`.
fn cubes(leaf: &str) -> Vec<u8> {
    from_hex(&format!(
        "ff0100000000000001000f01000300416c6c0f00000700456c656d656e740f00000700456c656d656e7401{leaf}0700456c656d656e74"
    ))
}

#[test]
fn the_pinned_flag_sits_on_the_innermost_array_alone() {
    assert!(decode_result_schema(&lists("0100", "0002", "0000")).is_ok(), "the inner ARRAY pinned, as the kit's are");
    for (outer, inner, leaf, what) in [
        ("0100", "0000", "0002", "the pins' key pinned under an inner ARRAY that is not"),
        ("0102", "0000", "0000", "the outer ARRAY pinned above an inner ARRAY that is not"),
    ] {
        assert!(decode_result_schema(&lists(outer, inner, leaf)).is_err(), "{what}");
    }
}

#[test]
fn no_element_is_nullable_at_any_depth() {
    for (outer, inner, leaf, what) in [
        ("0100", "0102", "0000", "the pinned inner ARRAY of an array of arrays of pins nullable"),
        ("0100", "0002", "0100", "the pins' key under the pinned inner ARRAY nullable"),
    ] {
        assert!(decode_result_schema(&lists(outer, inner, leaf)).is_err(), "{what}");
    }
    assert!(
        decode_result_schema(&cubes("0000")).is_ok(),
        "an array of arrays of arrays whose elements are not nullable"
    );
    assert!(decode_result_schema(&cubes("0100")).is_err(), "the INT32 elements three arrays deep nullable");
}
