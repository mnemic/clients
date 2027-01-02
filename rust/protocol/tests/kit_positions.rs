// SPDX-License-Identifier: Apache-2.0

//! Every position of `group-rules.json`: each text read to its group, number and database and written back as it was,
//! and each text that is no position refused (`conformance.md#group-rulesjson`); and the bounds of a declared read the
//! client refuses to send.

use mnemic_kit::{int_of, read, str_of};
use mnemic_protocol::{DeclaredRead, ExecuteMql, Position, RequestOptions, Uuid, encode_execute};

#[test]
fn every_position_reads_and_writes_as_the_kit_says() {
    let kit = read("group-rules.json");
    let positions = kit["positions"].as_array().expect("positions");
    assert_ne!(positions.len(), 0);
    for p in positions {
        let text = str_of(&p["text"]);
        let read = text.parse::<Position>();
        if p["valid"] == false {
            assert!(read.is_err(), "{text:?} was read as {read:?}");
            continue;
        }
        let position = read.unwrap_or_else(|e| panic!("{text:?}: {e}"));
        let group = Uuid::from_u128(0x4000_8000_0000_0000_0000 | u128::try_from(int_of(&p["group"])).unwrap());
        assert_eq!((position.group, position.value), (group, int_of(&p["value"])), "{text:?}");
        assert_eq!(position.database, str_of(&p["database"]), "{text:?}");
        assert_eq!(position.to_string(), text);
    }
}

#[test]
fn a_declared_read_the_protocol_cannot_carry_is_refused() {
    let refused = |options: RequestOptions| {
        let request = ExecuteMql { mql: "FROM [A].[B]".into(), options, ..ExecuteMql::default() };
        encode_execute(&mut Vec::new(), 1, &request).is_err()
    };
    let read = |max_staleness_ms, min_position| Some(DeclaredRead { max_staleness_ms, min_position });
    let options = RequestOptions::default();
    assert!(!refused(RequestOptions { read: read(3_600_000, Some(0)), ..options }));
    assert!(refused(RequestOptions { read: read(3_600_001, None), ..options }));
    assert!(refused(RequestOptions { read: read(0, Some(-1)), ..options }));
    let transaction_id = Some(Uuid::from_u128(1));
    assert!(refused(RequestOptions { read: read(0, None), transaction_id, ..options }), "a read commits nothing");
}
