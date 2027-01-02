// SPDX-License-Identifier: Apache-2.0

//! A connected core fed any stream after its Connect-Ok and a pending query: it faults, ends or answers, never
//! panics.

#![no_main]

use libfuzzer_sys::fuzz_target;
use mnemic_protocol::{Connect, Connection, ExecuteMql};

fuzz_target!(|data: &[u8]| {
    let mut core = Connection::default();
    let _ = core.connect(&Connect::new("shop", "sa", "pw"));
    core.receive(&[0x0E, 0, 0, 0, 0x80, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 1, 0, b'v']);
    let _ = core.execute(&ExecuteMql { mql: "FROM [A].[B]".into(), ..Default::default() });
    let _ = core.ping(b"12345678");
    for chunk in data.chunks(7) {
        core.receive(chunk);
    }
    core.receive_end();
    while core.poll_event().is_some() {}
});
