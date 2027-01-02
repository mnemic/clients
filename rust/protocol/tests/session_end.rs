// SPDX-License-Identifier: Apache-2.0

//! What every request fails with once a `SessionTerminated` notice ended the session
//! (`connection.md#session-termination`, `conventions.md#telemetry`): the notice's error, whatever ends the connection
//! after it, the end of the stream the server closes behind the notice, a failure of the transport, the application's
//! close, or a frame after the notice, which faults the connection all the same.

use mnemic_protocol::{CommandError, Connect, Connection, Event, ExecuteMql, Failure, Phase, RequestOptions};

fn frame(opcode: u8, body: &[u8]) -> Vec<u8> {
    let mut out = u32::try_from(body.len() + 1).unwrap().to_le_bytes().to_vec();
    out.push(opcode);
    out.extend_from_slice(body);
    out
}

fn text16(out: &mut Vec<u8>, text: &str) {
    out.extend_from_slice(&u16::try_from(text.len()).unwrap().to_le_bytes());
    out.extend_from_slice(text.as_bytes());
}

/// A connection whose `Connect` succeeded and whose session the server then ended.
fn terminated() -> Connection {
    let mut core = Connection::default();
    let id = core.connect(&Connect::new("shop", "app", "secret")).unwrap();
    let mut ok = id.to_le_bytes().to_vec();
    ok.extend_from_slice(&1i32.to_le_bytes());
    ok.extend_from_slice(&1u16.to_le_bytes());
    text16(&mut ok, "0.0.0-test");
    let mut notice = Vec::new();
    text16(&mut notice, "The server is shutting down.");
    notice.push(3);
    notice.push(18);
    notice.extend_from_slice(b"SESSION_TERMINATED");
    core.feed(&frame(0x80, &ok));
    core.feed(&frame(0x75, &notice));
    while core.process_frame() {}
    core
}

fn statement() -> ExecuteMql {
    ExecuteMql { mql: "FROM [A].[B]".to_owned(), parameters: Vec::new(), options: RequestOptions::default() }
}

/// What ends the connection after the notice.
type End = fn(&mut Connection);

#[test]
fn every_request_after_a_session_terminated_notice_fails_with_the_notice() {
    // Each end, and whether it faults the connection, which a frame after the notice, its last, does all the same.
    let ends: [(&str, End, bool); 7] = [
        ("nothing more", |_| {}, false),
        ("the end of the stream", Connection::receive_end, false),
        ("a failure of the transport", |core| core.connection_lost("the connection was reset"), false),
        ("the application's close", |core| core.close(None), false),
        ("a close for a reason", |core| core.close(Some("a bound passed")), false),
        (
            "a frame after it",
            |core| {
                core.feed(&frame(0x71, &[]));
                while core.process_frame() {}
            },
            true,
        ),
        (
            "a frame the stream's end cuts short",
            |core| {
                core.feed(&[9, 0, 0, 0, 0x71]);
                while core.process_frame() {}
                core.receive_end();
            },
            true,
        ),
    ];
    for (after, end, faults) in ends {
        let mut core = terminated();
        while core.poll_event().is_some() {}
        end(&mut core);
        assert!(core.is_stopped() || after == "nothing more", "{after}");
        let faulted = std::iter::from_fn(|| core.poll_event()).any(|e| matches!(e, Event::Faulted(_)));
        assert_eq!((faulted, core.phase() == Phase::Faulted), (faults, faults), "after the notice and {after}");
        match core.execute(&statement()) {
            Err(CommandError::Stopped(Failure::Terminated(error))) => {
                assert_eq!(error.code(), "SESSION_TERMINATED", "{after}");
            }
            other => panic!("after the notice and {after}: {other:?}"),
        }
        assert!(matches!(core.failure(), Some(Failure::Terminated(_))), "after the notice and {after}");
    }
}
