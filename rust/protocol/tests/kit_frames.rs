// SPDX-License-Identifier: Apache-2.0

//! Every frame of `frames.json`: each client frame built from its fields, each server frame parsed to its fields,
//! and every malformed payload refused (`conformance.md#framesjson`).

use mnemic_kit::{Json, asked_for, connect_of, execute_of, from_hex, int_of, read, server_fields, str_of, to_hex};
use mnemic_protocol::{
    ChangeNotification, ConnectOk, ErrorFrame, FaultCategory, FrameReader, MqlOk, PluginNotification, Pong,
    ProtocolError, ResetOk, ResultEnd, SchemaChanged, ServerReport, SessionEnded, SessionTerminated,
    StatementAnnotations, SubscriptionEnded, encode_cancel, encode_connect, encode_execute, encode_ping, encode_reset,
};

/// The `answers` of an Error entry whose request asked for its commit's outcome.
const ANSWERS_OUTCOME: &str = "ExecuteMql with flag 0x08";

fn build_client_frame(opcode: i64, fields: &Json) -> Vec<u8> {
    let mut out = Vec::new();
    let id = || u32::try_from(int_of(&fields["requestId"])).expect("request id");
    match opcode {
        0x60 | 0x63 => encode_connect(&mut out, id(), &connect_of(fields)).expect("Connect"),
        0xA0 => encode_execute(&mut out, id(), &execute_of(fields)).expect("ExecuteMql"),
        0x62 => encode_cancel(&mut out, u32::try_from(int_of(&fields["targetRequestId"])).expect("target")),
        0x61 => encode_reset(&mut out, id()),
        0x70 => encode_ping(&mut out, &from_hex(str_of(&fields["payload"]))),
        other => panic!("no client frame has the opcode {other}"),
    }
    out
}

#[test]
fn every_frame_builds_and_parses_to_its_fields() {
    let kit = read("frames.json");
    let frames = kit["frames"].as_array().expect("frames");
    let mut failures = Vec::new();
    let (mut clients, mut servers) = (0, 0);
    for f in frames.iter().filter(|f| asked_for(f)) {
        let name = str_of(&f["name"]);
        let opcode = int_of(&f["opcode"]);
        let payload = from_hex(str_of(&f["payload"]));
        let frame = from_hex(str_of(&f["frame"]));
        // The frame is the length, which counts the opcode and the payload, the opcode and the payload.
        let mut reader = FrameReader::new();
        reader.feed(&frame);
        match reader.next_frame() {
            Ok(Some(span)) if i64::from(span.opcode) == opcode && reader.buffer()[span.body.clone()] == payload[..] => {
            }
            other => failures.push(format!("{name}: the frame cuts to {other:?}")),
        }
        if str_of(&f["direction"]) == "client" {
            clients += 1;
            let built = build_client_frame(opcode, &f["fields"]);
            if built != frame {
                failures.push(format!("{name}: built {}, want {}", to_hex(&built), to_hex(&frame)));
            }
        } else {
            servers += 1;
            let connect_ok = f["fields"].get("protocolVersion").is_some();
            let opcode = u8::try_from(opcode).expect("opcode");
            let asked_outcome = f.get("answers").and_then(Json::as_str) == Some(ANSWERS_OUTCOME);
            match server_fields(opcode, &payload, connect_ok, asked_outcome) {
                Ok(fields) if fields == f["fields"] => {}
                Ok(fields) => failures.push(format!("{name}: parsed {fields}, want {}", f["fields"])),
                Err(e) => failures.push(format!("{name}: {e}")),
            }
        }
    }
    assert!(clients > 0 && servers > 0, "frames.json holds {clients} client and {servers} server frames");
    assert!(failures.is_empty(), "{} frames fail:\n{}", failures.len(), failures.join("\n"));
}

fn parse(opcode: i64, answers: Option<&str>, asked_group: bool, payload: &[u8]) -> Result<(), ProtocolError> {
    match opcode {
        0x80 if answers == Some("Connect") => ConnectOk::parse(payload, asked_group).map(drop),
        0x80 if answers == Some("ResetSession") => ResetOk::parse(payload).map(drop),
        0x73 => SchemaChanged::parse(payload).map(drop),
        0x71 => Pong::parse(payload).map(drop),
        0xA3 => MqlOk::parse(payload).map(drop),
        0xA2 => ResultEnd::parse(payload).map(drop),
        0x81 => ErrorFrame::parse(payload, answers == Some(ANSWERS_OUTCOME)).map(drop),
        0x77 => SessionEnded::parse(payload).map(drop),
        0x78 => ServerReport::parse(payload).map(drop),
        0xA6 => StatementAnnotations::parse(payload).map(drop),
        0x72 => ChangeNotification::parse(payload).map(drop),
        0x74 => PluginNotification::parse(payload).map(drop),
        0x76 => SubscriptionEnded::parse(payload).map(drop),
        0x75 => SessionTerminated::parse(payload).map(drop),
        other => panic!("no parser for the opcode {other}"),
    }
}

#[test]
fn every_malformed_payload_is_refused() {
    let kit = read("frames.json");
    let malformed = kit["malformed"].as_array().expect("malformed");
    assert!(!malformed.is_empty(), "frames.json holds no malformed payload");
    for m in malformed.iter().filter(|m| asked_for(m)) {
        let name = str_of(&m["name"]);
        let answers = m.get("answers").and_then(Json::as_str);
        let asked_group = m["requires"].as_array().is_some_and(|r| r.iter().any(|f| str_of(f) == "ServerGroup"));
        match parse(int_of(&m["opcode"]), answers, asked_group, &from_hex(str_of(&m["payload"]))) {
            Ok(()) => panic!("{name}: the payload was accepted"),
            Err(e) => assert_eq!(e.category(), FaultCategory::Body, "{name}: {e}"),
        }
    }
}
