// SPDX-License-Identifier: Apache-2.0

//! Every parameter tag takes any bytes, and a value it decodes encodes back to the same bytes.

#![no_main]

use libfuzzer_sys::fuzz_target;
use mnemic_protocol::Param;

fuzz_target!(|data: &[u8]| {
    let Some((tag, bytes)) = data.split_first() else {
        return;
    };
    if let Ok((value, used)) = Param::decode(*tag, bytes) {
        let mut encoded = Vec::new();
        value.encode(&mut encoded).expect("a decoded value encodes");
        assert_eq!(&encoded[1..], &bytes[..used], "{value:?} round-trips");
    }
});
