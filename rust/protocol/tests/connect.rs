// SPDX-License-Identifier: Apache-2.0

//! The `Connect` a client sends: the features it asks for, the session parameters it gives and what goes in its place
//! where a server predates them; the answers it gets only when it asked for them; and what the client reads in an answer
//! to a cancelled request.

use mnemic_protocol::{
    Cancel, CommandError, Connect, Connection, ErrorClass, Event, ExecuteMql, Failure, FaultCategory, Features, Opcode,
    Page, Param, Parameter, Phase, RequestOptions, SessionParameter, Uuid, encode_connect, encode_frame,
    order_session_parameters,
};

fn text16(out: &mut Vec<u8>, text: &str) {
    out.extend_from_slice(&u16::try_from(text.len()).unwrap().to_le_bytes());
    out.extend_from_slice(text.as_bytes());
}

fn frame(opcode: Opcode, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    encode_frame(&mut out, opcode, body);
    out
}

fn connect_ok(id: u32) -> Vec<u8> {
    let mut body = id.to_le_bytes().to_vec();
    body.extend_from_slice(&1i32.to_le_bytes());
    body.extend_from_slice(&1u16.to_le_bytes());
    text16(&mut body, "0.0.0-test");
    frame(Opcode::Ok, &body)
}

fn error(id: u32, class: ErrorClass, code: &str) -> Vec<u8> {
    let mut body = id.to_le_bytes().to_vec();
    body.push(0);
    text16(&mut body, "Refused.");
    body.push(class.as_byte());
    body.push(u8::try_from(code.len()).unwrap());
    body.extend_from_slice(code.as_bytes());
    frame(Opcode::Error, &body)
}

fn session_ended() -> Vec<u8> {
    let mut body = vec![11];
    body.extend_from_slice(b"MAINTENANCE");
    text16(&mut body, "The session was ended by the server.");
    body.push(ErrorClass::Transient.as_byte());
    body.push(13);
    body.extend_from_slice(b"SESSION_ENDED");
    frame(Opcode::SessionEnded, &body)
}

fn annotated(id: u32) -> Vec<u8> {
    let mut body = id.to_le_bytes().to_vec();
    body.extend_from_slice(&[1, 8]);
    body.extend_from_slice(b"kit.flag");
    body.extend_from_slice(&[5, 1]);
    frame(Opcode::StatementAnnotations, &body)
}

fn shop(parameters: &[SessionParameter]) -> Connect {
    Connect { parameters: parameters.to_vec(), ..Connect::new("shop", "app", "s3cret") }
}

fn statement() -> ExecuteMql {
    ExecuteMql { mql: "INSERT".to_owned(), ..ExecuteMql::default() }
}

/// A core whose `Connect` asked for these features and was answered.
fn connected(features: Features) -> Connection {
    let mut core = Connection::default();
    let id = core.connect(&Connect { features, ..shop(&[]) }).unwrap();
    core.take_outgoing();
    core.receive(&connect_ok(id));
    core.take_events();
    core
}

/// Sends a `Connect`, the first request, answers it with a refusal of class `User`, and returns the core.
fn refused(connect: &Connect, with: &str) -> Connection {
    let mut core = Connection::default();
    assert_eq!(core.connect(connect), Ok(1));
    core.take_outgoing();
    core.receive(&error(1, ErrorClass::User, with));
    core
}

#[test]
fn a_connect_goes_again_without_the_features_a_server_of_the_first_releases_refuses() {
    let mut core = refused(&shop(&[]), "MALFORMED_REQUEST");
    assert_eq!(core.take_events(), [Event::ConnectRepeated { request_id: 1, repeated_as: 2 }]);
    let mut again = Vec::new();
    encode_connect(&mut again, 2, &Connect { features: Features::NONE, ..shop(&[]) }).unwrap();
    assert_eq!(core.take_outgoing(), again);
    assert!(again.ends_with(b"s3cret"), "a plain Connect ends with its password");
    core.receive(&connect_ok(2));
    assert_eq!((core.phase(), core.features()), (Phase::Ready, Features::NONE));
}

#[test]
fn a_connect_goes_again_without_optional_parameters_where_their_opcode_is_unknown() {
    let mut core = refused(&shop(&[SessionParameter::optional("kit.p", "x")]), "UNKNOWN_OPCODE");
    let mut again = Vec::new();
    encode_connect(&mut again, 2, &shop(&[])).unwrap();
    assert_eq!(core.take_outgoing(), again, "asking for the same features");
    // Refused once more for its features, it goes a third time without them.
    core.receive(&error(2, ErrorClass::User, "MALFORMED_REQUEST"));
    assert!(core.take_outgoing().ends_with(b"s3cret"));
    core.receive(&connect_ok(3));
    assert_eq!((core.phase(), core.features()), (Phase::Ready, Features::NONE));
}

#[test]
fn a_connect_stands_refused_for_a_required_parameter_any_other_code_and_once_it_went_without() {
    let optional = SessionParameter::optional("kit.p", "x");
    let refusals = [
        (shop(&[optional.clone(), SessionParameter::new("kit.q", "y")]), "UNKNOWN_OPCODE"),
        (shop(&[optional]), "MALFORMED_REQUEST"),
        (shop(&[]), "AUTHENTICATION_FAILED"),
        (Connect { features: Features::NONE, ..shop(&[]) }, "MALFORMED_REQUEST"),
    ];
    for (connect, code) in refusals {
        let mut core = refused(&connect, code);
        assert!(!core.has_outgoing(), "{code}");
        assert!(matches!(&core.take_events()[..], [Event::Error { frame, .. }] if frame.request_id == 1), "{code}");
    }
    let mut twice = refused(&shop(&[]), "MALFORMED_REQUEST");
    twice.take_events();
    twice.receive(&error(2, ErrorClass::User, "MALFORMED_REQUEST"));
    assert!(matches!(&twice.take_events()[..], [Event::Error { frame, .. }] if frame.request_id == 2));
}

#[test]
fn session_parameters_go_in_the_order_of_their_names_without_regard_to_case() {
    let given: Vec<_> = ["b_a", "Bz", "b.a", "b1", "a"].map(|name| SessionParameter::new(name, "")).into();
    let ordered = order_session_parameters(&given).unwrap();
    // An underscore sorts behind the letters, since names compare by their upper-case forms.
    assert_eq!(ordered.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["a", "b.a", "b1", "Bz", "b_a"]);
}

#[test]
fn session_parameters_no_server_takes_are_refused_before_a_frame_exists_and_quote_no_value() {
    let of = |name: &str| vec![SessionParameter::new(name, "hidden")];
    let refused: [(&str, Vec<SessionParameter>); 7] = [
        ("an empty name", of("")),
        ("a name of 128 bytes", of(&"n".repeat(128))),
        ("a hyphen in a name", of("a-b")),
        ("a letter outside ASCII", of("caf\u{e9}")),
        ("a value over 4,096 bytes", vec![SessionParameter::new("a", "hidden".repeat(700))]),
        ("a name twice", [of("kit.p"), of("KIT.P")].concat()),
        ("65 parameters", (0..65).flat_map(|i| of(&format!("p{i}"))).collect()),
    ];
    for (what, parameters) in refused {
        let mut core = Connection::default();
        let refusal = core.connect(&shop(&parameters)).unwrap_err();
        assert!(matches!(refusal, CommandError::Invalid(_)) && !refusal.to_string().contains("hidden"), "{what}");
        assert_eq!(Connection::check(&shop(&parameters)), Err(refusal), "{what}");
        assert!(!core.has_outgoing(), "{what}");
    }
    let long = shop(&["b", "c", "d", "e"].map(|name| SessionParameter::new(name, "v".repeat(4_096))));
    assert!(matches!(Connection::check(&long), Err(CommandError::TooLong { limit: 16_384, .. })));
}

#[test]
fn a_statement_is_checked_as_it_would_be_sent() {
    // The opcode, the identifier, the flags, the text's length and the number of parameters.
    const REST: usize = 1 + 4 + 1 + 4 + 2;
    let insert = |length: usize| ExecuteMql { mql: "x".repeat(length), ..ExecuteMql::default() };
    let longest = insert(16_777_216 - REST);
    assert_eq!(Connection::check_execute(&longest), Ok(()));
    let refusal = CommandError::TooLong { length: 16_777_217, limit: 16_777_216 };
    assert_eq!(Connection::check_execute(&insert(16_777_217 - REST)), Err(refusal.clone()));
    // A short text with a parameter: its name's length, its name, its type and the length of its value.
    let value = |length: usize| Parameter::new("v", Param::String("x".repeat(length)));
    let with = |length: usize| ExecuteMql { parameters: vec![value(length)], ..insert(9) };
    assert_eq!(Connection::check_execute(&with(16_777_216 - REST - 9 - 7)), Ok(()));
    assert_eq!(Connection::check_execute(&with(16_777_217 - REST - 9 - 7)), Err(refusal));
    // What a short text without parameters is refused for.
    let options = RequestOptions { page: Some(Page { offset: 0, limit: 0 }), ..RequestOptions::default() };
    let refused = Connection::check_execute(&ExecuteMql { options, ..insert(9) });
    assert!(matches!(refused, Err(CommandError::Invalid(_))), "{refused:?}");
}

#[test]
fn an_answer_the_session_did_not_ask_for_faults_it() {
    for (feature, frame) in
        [(Features::SESSION_ENDED, session_ended()), (Features::STATEMENT_ANNOTATIONS, annotated(99))]
    {
        let mut core = connected(Features::READ.without(feature));
        core.receive(&frame);
        assert!(
            matches!(core.failure(), Some(Failure::Fault(fault)) if fault.category() == FaultCategory::Body),
            "{feature:?}: {:?}",
            core.failure()
        );
    }
}

#[test]
fn a_session_a_plugin_ended_fails_every_request_with_its_reason() {
    let mut core = connected(Features::READ);
    core.execute(&statement()).unwrap();
    core.receive(&session_ended());
    let events = core.take_events();
    let [Event::RequestFailed { failure: Failure::Ended(ended), .. }, Event::SessionEnded(_)] = &events[..] else {
        panic!("{events:?}");
    };
    assert_eq!((ended.reason.as_str(), ended.error.code()), ("MAINTENANCE", "SESSION_ENDED"));
    core.receive_end();
    assert!(matches!(core.execute(&statement()), Err(CommandError::Stopped(Failure::Ended(_)))));
}

#[test]
fn the_answer_to_a_cancelled_statement_is_its_cancellation_when_nothing_took_effect() {
    let answers = [
        (ErrorClass::Transient, "STATEMENT_DRAINED", true),
        (ErrorClass::Transient, "CATALOG_PUBLICATION_RETRY", true),
        (ErrorClass::Cancellation, "CANCELLED", true),
        (ErrorClass::Cancellation, "COMMIT_OUTCOME_UNKNOWN", false),
        (ErrorClass::Transient, "WAL_FLUSH_FAILED", false),
    ];
    for (class, code, expected) in answers {
        let mut core = connected(Features::READ);
        let id = core.execute(&statement()).unwrap();
        assert_eq!(core.cancel(id), Ok(Cancel::Sent));
        core.receive(&error(id, class, code));
        let events = core.take_events();
        assert!(matches!(&events[..], [Event::Error { cancelled, .. }] if *cancelled == expected), "{events:?}");
    }
}

#[test]
fn a_statement_names_no_transaction_of_zeros() {
    let mut core = connected(Features::READ);
    let options = RequestOptions { transaction_id: Some(Uuid::NIL), ..RequestOptions::default() };
    assert!(matches!(core.execute(&ExecuteMql { options, ..statement() }), Err(CommandError::Invalid(_))));
    assert!(!core.has_outgoing());
}

#[test]
fn a_connect_shows_neither_its_password_nor_a_value() {
    let shown = format!("{:?}", shop(&[SessionParameter::new("kit.p", "hidden")]));
    assert!(shown.contains("kit.p") && !shown.contains("s3cret") && !shown.contains("hidden"), "{shown}");
    let mut core = Connection::default();
    core.connect(&shop(&[])).unwrap();
    core.take_outgoing();
    assert!(!format!("{core:?}").contains("s3cret"));
}
