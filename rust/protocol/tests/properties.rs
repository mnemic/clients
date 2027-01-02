// SPDX-License-Identifier: Apache-2.0

//! Property tests: every decoder refuses or accepts any bytes without panicking, values round-trip through their
//! bytes and their text, names through their bracketed text, the MQL scanner reads any text into tokens in order, and
//! the connection's events do not depend on how the stream is cut into reads.

use std::sync::Arc;

use mnemic_kit::{StepKind, from_hex, read, sessions, str_of, wire};
use mnemic_protocol::{
    ChangeNotification, Connect, ConnectOk, Connection, DateOnly, DateTime, Decimal, ErrorFrame, Event, MAX_TICKS,
    MqlOk, Param, PluginNotification, Pong, ResetOk, ResultEnd, RowDecoder, Scanner, SchemaChanged, ServerReport,
    SessionEnded, SessionTerminated, StatementAnnotations, SubscriptionEnded, TICKS_PER_DAY, TimeOnly, Uuid,
    decode_result_schema, fold_case, is_blank, read_name, same_name, write_name,
};
use proptest::collection::vec;
use proptest::prelude::*;

/// The schema payloads and row documents of every case of `results.json`.
fn kit_results() -> Vec<(Vec<u8>, Vec<Vec<u8>>)> {
    let kit = read("results.json");
    kit["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .map(|c| {
            let rows = c["rows"].as_array().expect("rows").iter().map(|r| from_hex(str_of(r))).collect();
            (from_hex(str_of(&c["schema"])), rows)
        })
        .collect()
}

fn parse_every_frame(opcode: u8, body: &[u8]) {
    let _ = ConnectOk::parse(body, false);
    let _ = ConnectOk::parse(body, true);
    let _ = ServerReport::parse(body);
    let _ = ResetOk::parse(body);
    let _ = ErrorFrame::parse(body, false);
    let _ = ErrorFrame::parse(body, true);
    let _ = SessionEnded::parse(body);
    let _ = StatementAnnotations::parse(body);
    let _ = ResultEnd::parse(body);
    let _ = MqlOk::parse(body);
    let _ = Pong::parse(body);
    let _ = ChangeNotification::parse(body);
    let _ = SchemaChanged::parse(body);
    let _ = PluginNotification::parse(body);
    let _ = SubscriptionEnded::parse(body);
    let _ = SessionTerminated::parse(body);
    let _ = Param::decode(opcode, body);
    let _ = decode_result_schema(body);
}

fn connected() -> Connection {
    let mut core = Connection::default();
    core.connect(&Connect::new("shop", "sa", "pw")).expect("connect");
    core.take_outgoing();
    // Connect-Ok of request 1, schema level 1, server version "v".
    let mut frame = vec![0x0F, 0, 0, 0, 0x80, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 1, 0, b'v'];
    frame[0] = u8::try_from(frame.len() - 4).expect("length");
    core.receive(&frame);
    assert!(core.is_authenticated(), "{:?}", core.take_events());
    core.take_events();
    core
}

fn arb_param() -> impl Strategy<Value = Param> {
    prop_oneof![
        Just(Param::Null),
        ".*".prop_map(Param::String),
        any::<i32>().prop_map(Param::Int32),
        any::<i64>().prop_map(Param::Int64),
        any::<u64>().prop_map(|bits| Param::Float64(f64::from_bits(bits))),
        any::<bool>().prop_map(Param::Bool),
        any::<[u8; 16]>().prop_map(|b| Param::Guid(Uuid::from_bytes(b))),
        arb_datetime().prop_map(Param::DateTime),
        vec(any::<u8>(), 0..64).prop_map(Param::Bytes),
        (0..=mnemic_protocol::MAX_DAY_NUMBER).prop_map(|d| Param::DateOnly(DateOnly::from_day_number(d).expect("day"))),
        (0..TICKS_PER_DAY).prop_map(|t| Param::TimeOnly(TimeOnly::from_ticks(t).expect("ticks"))),
        arb_decimal().prop_map(Param::Decimal),
        any::<i8>().prop_map(Param::Int8),
        any::<i16>().prop_map(Param::Int16),
        vec(-1.0e30f32..1.0e30, 1..16).prop_map(Param::Vector),
    ]
}

fn arb_decimal() -> impl Strategy<Value = Decimal> {
    (0u128..=Decimal::MAX_MANTISSA, 0u8..=28, any::<bool>())
        .prop_map(|(m, s, n)| Decimal::new(m, s, n).expect("in range"))
}

fn arb_datetime() -> impl Strategy<Value = DateTime> {
    (0..=MAX_TICKS, -840i16..=840).prop_filter_map("the wall clock lies in range", |(t, o)| DateTime::new(t, o).ok())
}

fn same_param(a: &Param, b: &Param) -> bool {
    match (a, b) {
        (Param::Float64(x), Param::Float64(y)) => x.to_bits() == y.to_bits(),
        _ => a == b,
    }
}

proptest! {
    #[test]
    fn every_frame_parser_takes_any_bytes(opcode in any::<u8>(), body in vec(any::<u8>(), 0..256)) {
        parse_every_frame(opcode, &body);
    }

    #[test]
    fn a_connection_takes_any_stream(chunks in vec(vec(any::<u8>(), 0..64), 0..8)) {
        let mut core = connected();
        core.execute(&mnemic_protocol::ExecuteMql { mql: "FROM [A].[B]".into(), ..Default::default() }).expect("execute");
        for chunk in &chunks {
            core.receive(chunk);
        }
        core.receive_end();
        let _ = core.take_events();
        prop_assert!(core.is_stopped());
    }

    #[test]
    fn a_connection_takes_any_frame(opcode in any::<u8>(), body in vec(any::<u8>(), 0..128)) {
        let mut core = connected();
        core.execute(&mnemic_protocol::ExecuteMql { mql: "FROM [A].[B]".into(), ..Default::default() }).expect("execute");
        let mut frame = Vec::new();
        mnemic_protocol::encode_frame(&mut frame, mnemic_protocol::Opcode::Ping, &body);
        frame[4] = opcode;
        core.receive(&frame);
        let _ = core.take_events();
    }

    #[test]
    fn the_schema_decoder_takes_any_bytes(bytes in vec(any::<u8>(), 0..256)) {
        let _ = decode_result_schema(&bytes);
    }

    #[test]
    fn the_decoders_take_any_change_to_a_kit_answer(case in 0usize..9, flips in vec((any::<usize>(), any::<u8>()), 1..4), row_flips in vec((any::<usize>(), any::<u8>()), 1..4)) {
        let results = kit_results();
        let (schema, rows) = &results[case % results.len()];
        let mut mutated = schema.clone();
        for (at, byte) in &flips {
            let at = at % mutated.len();
            mutated[at] ^= byte | 1;
        }
        if let Ok(decoded) = decode_result_schema(&mutated) {
            let decoder = RowDecoder::new(Arc::new(decoded));
            for row in rows {
                let _ = decoder.decode(row);
            }
        }
        let decoder = RowDecoder::new(Arc::new(decode_result_schema(schema).expect("the kit's schema")));
        for row in rows {
            let mut mutated = row.clone();
            if mutated.is_empty() {
                continue;
            }
            for (at, byte) in &row_flips {
                let at = at % mutated.len();
                mutated[at] ^= byte | 1;
            }
            let _ = decoder.decode(&mutated);
            let _ = decoder.decode(&mutated[..mutated.len() / 2]);
        }
    }

    #[test]
    fn the_row_decoder_takes_any_bytes(case in 0usize..9, bytes in vec(any::<u8>(), 0..256)) {
        let results = kit_results();
        let (schema, _) = &results[case % results.len()];
        let decoder = RowDecoder::new(Arc::new(decode_result_schema(schema).expect("the kit's schema")));
        let _ = decoder.decode(&bytes);
    }

    #[test]
    fn a_parameter_round_trips_through_its_bytes(param in arb_param()) {
        let mut bytes = Vec::new();
        param.encode(&mut bytes).expect("encode");
        let (decoded, used) = Param::decode(bytes[0], &bytes[1..]).expect("decode");
        prop_assert_eq!(used, bytes.len() - 1);
        prop_assert!(same_param(&param, &decoded), "{param:?} became {decoded:?}");
    }

    #[test]
    fn a_decimal_round_trips_through_its_text_and_bytes(d in arb_decimal()) {
        let text = d.to_string();
        let parsed: Decimal = text.parse().expect("parse");
        prop_assert_eq!(parsed, d);
        prop_assert_eq!(Decimal::from_bytes(&d.to_bytes()).expect("bytes"), d);
    }

    #[test]
    fn decimal_order_agrees_with_equality_and_value(a in arb_decimal(), b in arb_decimal()) {
        prop_assert_eq!(a.cmp(&b) == std::cmp::Ordering::Equal, a == b);
        if a.cmp_value(&b) != std::cmp::Ordering::Equal {
            prop_assert_eq!(a.cmp(&b), a.cmp_value(&b));
        }
        prop_assert_eq!(a.cmp_value(&b), b.cmp_value(&a).reverse());
    }

    #[test]
    fn a_rescaled_decimal_keeps_its_value(d in arb_decimal(), scale in 0u8..=28) {
        if let Ok(r) = d.rescale(scale) {
            prop_assert!(r.eq_value(&d));
            prop_assert_eq!(r.scale(), scale);
        }
    }

    #[test]
    fn a_datetime_round_trips_through_its_text(dt in arb_datetime()) {
        let parsed: DateTime = dt.to_string().parse().expect("parse");
        prop_assert_eq!(parsed, dt);
        prop_assert_eq!(DateTime::from_unix_nanos(dt.unix_nanos(), dt.offset_minutes()).expect("nanos"), dt);
    }

    #[test]
    fn dates_and_times_round_trip_through_their_text(day in 0..=mnemic_protocol::MAX_DAY_NUMBER, ticks in 0..TICKS_PER_DAY) {
        let date = DateOnly::from_day_number(day).expect("day");
        let (y, m, d) = date.ymd();
        prop_assert_eq!(DateOnly::from_ymd(y, m, d).expect("ymd"), date);
        prop_assert_eq!(date.to_string().parse::<DateOnly>().expect("parse"), date);
        let time = TimeOnly::from_ticks(ticks).expect("ticks");
        prop_assert_eq!(time.to_string().parse::<TimeOnly>().expect("parse"), time);
    }

    #[test]
    fn a_guid_round_trips_through_its_text(bytes in any::<[u8; 16]>()) {
        let id = Uuid::from_bytes(bytes);
        prop_assert_eq!(id.to_string().parse::<Uuid>().expect("parse"), id);
        prop_assert_eq!(id.to_string().to_uppercase().parse::<Uuid>().expect("parse"), id);
    }

    #[test]
    fn folding_is_idempotent_and_decides_sameness(a in "\\PC{0,8}", b in "\\PC{0,8}") {
        prop_assert_eq!(fold_case(&fold_case(&a)), fold_case(&a));
        prop_assert_eq!(same_name(&a, &b), fold_case(&a) == fold_case(&b));
    }

    #[test]
    fn a_name_reads_back_from_its_bracketed_text(name in "[\\[\\]'a. \u{a0}\u{3000}\u{0}]{0,8}") {
        match write_name(&name) {
            Ok(text) => prop_assert_eq!(read_name(&text), Ok(name)),
            Err(_) => prop_assert!(name.is_empty() || is_blank(&name) || name.contains('\0')),
        }
    }

    #[test]
    fn the_scanner_reads_any_text_into_tokens_in_order(text in "[\\[\\]():,'@a1_ \n/*\u{a0}-]{0,24}") {
        let mut at = 0;
        for token in Scanner::new(&text) {
            prop_assert!(at <= token.start && token.start < token.end && token.end <= text.len());
            prop_assert!(text.is_char_boundary(token.start) && text.is_char_boundary(token.end));
            at = token.end;
        }
    }

    #[test]
    fn events_do_not_depend_on_how_the_stream_is_cut(scenario in 0usize..50, cuts in vec(1usize..32, 1..64)) {
        let (_, scenarios) = sessions();
        let candidates: Vec<_> = scenarios.iter().filter(|s| !s.has_raw_step()).collect();
        let scenario = candidates[scenario % candidates.len()];
        // Replays the scenario's first connection twice: every receive at once, and its bytes cut at the given sizes.
        let run = |split: bool| {
            let mut core = Connection::default();
            let mut events = Vec::new();
            for step in scenario.steps.iter().filter(|s| s.connection == 1) {
                match &step.kind {
                    StepKind::Send { frame, .. } => {
                        let fields = &frame["fields"];
                        let _ = match mnemic_kit::int_of(&frame["opcode"]) {
                            // The core sent this Connect on its own in place of the one the server refused.
                            0x60 | 0x63 if events.iter().any(|e| matches!(e, Event::ConnectRepeated { .. })) => Ok(()),
                            0x60 | 0x63 => core.connect(&mnemic_kit::connect_of(fields)).map(drop),
                            0x61 => core.reset().map(drop),
                            0xA0 => core.execute(&mnemic_kit::execute_of(fields)).map(drop),
                            0x62 => core.cancel(u32::try_from(mnemic_kit::int_of(&fields["targetRequestId"])).expect("id")).map(drop),
                            _ => core.ping(&from_hex(str_of(&fields["payload"]))),
                        };
                    }
                    StepKind::Receive(frame) => {
                        let bytes = wire(frame);
                        if split {
                            let mut at = 0;
                            for size in cuts.iter().cycle() {
                                if at >= bytes.len() {
                                    break;
                                }
                                let end = (at + size).min(bytes.len());
                                core.receive(&bytes[at..end]);
                                at = end;
                            }
                        } else {
                            core.receive(&bytes);
                        }
                    }
                    StepKind::Close(side) if side == "server" => core.receive_end(),
                    StepKind::Close(_) => core.close(None),
                    StepKind::Expect(_) => {}
                }
                events.extend(core.take_events());
            }
            events
        };
        prop_assert_eq!(run(false), run(true));
    }
}
