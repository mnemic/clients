// SPDX-License-Identifier: Apache-2.0

//! The result-schema decoder takes any payload: it decodes or refuses, never panics, and a schema it decodes lays out
//! rows.

#![no_main]

use std::sync::Arc;

use libfuzzer_sys::fuzz_target;
use mnemic_protocol::{RowDecoder, decode_result_schema};

fuzz_target!(|data: &[u8]| {
    let (schema, row) = data.split_at(data.len() / 2);
    if let Ok(schema) = decode_result_schema(schema) {
        let _ = RowDecoder::new(Arc::new(schema)).decode(row);
    }
});
