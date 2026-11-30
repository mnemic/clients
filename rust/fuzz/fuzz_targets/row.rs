// SPDX-License-Identifier: Apache-2.0

//! The row decoder of a schema with every kind of variable-width field takes any document: it decodes or refuses,
//! never panics.

#![no_main]

use std::sync::{Arc, OnceLock};

use libfuzzer_sys::fuzz_target;
use mnemic_protocol::{RowDecoder, decode_result_schema};

/// The schema of the kit's case `nested objects, arrays and a vector`: an object, arrays of integers, strings, bytes,
/// objects and arrays, and a vector.
const SCHEMA: &str = concat!(
    "ff010100000000000800010200020049640e010007004164647265737302000c00000400436974790c01000a00506f7374616c436f6465",
    "0f0100060053636f7265730100000700456c656d656e740f01000400546167730c00000700456c656d656e740f01000500426c6f62730d",
    "00000700456c656d656e740f010005004c696e65730e00000700456c656d656e7402000c00000300536b7501000003005174790f010006",
    "004d61747269780f00000700456c656d656e740100000700456c656d656e741001000900456d62656464696e6703000000",
);

fn decoder() -> &'static RowDecoder {
    static DECODER: OnceLock<RowDecoder> = OnceLock::new();
    DECODER.get_or_init(|| {
        let bytes: Vec<u8> =
            (0..SCHEMA.len()).step_by(2).map(|i| u8::from_str_radix(&SCHEMA[i..i + 2], 16).expect("hex")).collect();
        RowDecoder::new(Arc::new(decode_result_schema(&bytes).expect("the kit's schema")))
    })
}

fuzz_target!(|data: &[u8]| {
    let _ = decoder().decode(data);
});
