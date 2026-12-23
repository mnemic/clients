// SPDX-License-Identifier: Apache-2.0

//! What a connection asks its server for and gives it, against the scripted server: session parameters from the URL and
//! the configuration, the features whose answers it reads, and what it makes of those answers. The session decides each,
//! which both APIs share; what an API adds of its own is tested through both.

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use mnemic::blocking::{Connection, Pool};
use mnemic::protocol::{Connect, Features, connect_body};
use mnemic::{
    CancelReason, Config, Error, ErrorClass, PoolConfig, RetryPolicy, SessionParameter, Statement, TransactionOptions,
};
use support::{CANCEL, CONNECT, CONNECT_WITH_SESSION_PARAMETERS, EXECUTE, Peer, RESET, serve, serve_each};

const USER: u8 = 0;
const TRANSIENT: u8 = 1;

fn config(url: &str) -> Config {
    Config::parse(url).unwrap().with_connect_timeout(Duration::from_secs(10))
}

// Session parameters at connect

#[test]
fn session_parameters_of_the_url_and_the_configuration_go_together_in_the_order_of_their_names() {
    let (url, server) = serve(|peer| {
        let expected = Connect {
            parameters: vec![
                SessionParameter::new("a", "1"),
                SessionParameter::optional("kit.p", "x"),
                SessionParameter::new("Slow_Query_Threshold", "250ms"),
            ],
            ..Connect::new("shop", "sa", "pw")
        };
        let (opcode, body) = peer.read().unwrap();
        assert_eq!((opcode, body), (CONNECT_WITH_SESSION_PARAMETERS, connect_body(1, &expected).unwrap()));
        peer.connect_ok(1);
        peer.drain();
    });
    // The configuration replaces the URL's value of a name, as it replaces the URL's database.
    let config = config(&format!("{url}?set.slow_query_threshold=1s&set.a=1"))
        .with_optional_session_parameter("kit.p", "x")
        .with_session_parameter("Slow_Query_Threshold", "250ms");
    Connection::connect_with(&config).unwrap().close().unwrap();
    server.join().unwrap();
}

#[test]
fn session_parameters_no_server_takes_are_refused_before_a_socket_opens() {
    // Nothing listens on the port, so an attempt to connect would fail with the connection's failure.
    let config = config("tcp://app:secret@127.0.0.1:1/shop");
    let long = ["b", "c", "d", "e"]
        .into_iter()
        .fold(config.clone(), |c, name| c.with_session_parameter(name, "v".repeat(4096)));
    let many = (0..65).fold(config.clone(), |c, i| c.with_session_parameter(format!("p{i}"), "x"));
    for refused in [config.with_session_parameter("a-b", "x"), long, many] {
        let failure = Connection::connect_with(&refused).unwrap_err();
        assert!(matches!(failure, Error::Refused(_)), "{failure}");
        let failure = Pool::with_config(PoolConfig::new(refused)).unwrap_err();
        assert!(matches!(failure, Error::Refused(_)), "{failure}");
    }
}

// The features a connection asks for

#[test]
fn a_connection_asks_for_every_feature_it_reads_and_for_none_where_a_server_of_the_first_releases_refuses_them() {
    let (url, server) = serve(|peer| {
        for (id, features) in [(1, Features::READ), (2, Features::NONE)] {
            let expected = Connect { features, ..Connect::new("shop", "sa", "pw") };
            assert_eq!(peer.expect(CONNECT), connect_body(id, &expected).unwrap());
            if id == 1 {
                peer.error(id, USER, "MALFORMED_REQUEST");
            } else {
                peer.connect_ok(id);
            }
        }
        let (id, _) = peer.statement();
        peer.mql_ok(id, Some(1));
        peer.drain();
    });
    let conn = Connection::connect_with(&config(&url)).unwrap();
    assert_eq!(conn.execute("INSERT").unwrap().affected_count(), Some(1));
    conn.close().unwrap();
    server.join().unwrap();
}

#[test]
fn what_stops_a_cancelled_statement_without_an_outcome_is_its_cancellation() {
    type Stop = fn(&mut Peer, u32);
    let stops: [(&str, Stop); 4] = [
        ("STATEMENT_DRAINED", |peer, id| peer.error(id, TRANSIENT, "STATEMENT_DRAINED")),
        ("CATALOG_PUBLICATION_RETRY", |peer, id| peer.error(id, TRANSIENT, "CATALOG_PUBLICATION_RETRY")),
        ("SESSION_ENDED", |peer, _| peer.end_session()),
        ("SESSION_TERMINATED", |peer, _| peer.terminate()),
    ];
    for (code, stop) in stops {
        let (url, server) = serve(move |peer| {
            peer.accept_connect();
            let (id, _) = peer.statement();
            peer.expect(CANCEL);
            stop(peer, id);
            peer.drain();
        });
        let conn = Connection::connect_with(&config(&url)).unwrap();
        let failure = conn.execute(Statement::new("INSERT").with_timeout(Duration::from_millis(20))).unwrap_err();
        let Error::Cancelled(cancelled) = &failure else { panic!("{code}: {failure}") };
        assert!(matches!(cancelled.reason(), CancelReason::Timeout(_)), "{code}");
        assert_eq!(failure.code(), Some(code));
        conn.close().unwrap();
        server.join().unwrap();
    }
}

#[test]
fn a_session_a_plugin_ended_names_its_reason_for_the_statement_it_met_and_every_later_one() {
    let (url, server) = serve(|peer| {
        peer.accept_connect();
        peer.statement();
        peer.end_session();
        peer.drain();
    });
    let conn = Connection::connect_with(&config(&url)).unwrap();
    for _ in 0..2 {
        let failure = conn.execute("INSERT").unwrap_err();
        let Error::SessionEnded(ended) = &failure else { panic!("{failure}") };
        assert_eq!(ended.reason, "MAINTENANCE");
        assert_eq!((failure.class(), failure.code()), (Some(ErrorClass::Transient), Some("SESSION_ENDED")));
        assert!(failure.is_retryable());
    }
    assert!(!conn.is_open());
    drop(conn);
    server.join().unwrap();
}

/// Ends the first connection's session in place of the answer to `met`, and answers every other statement.
fn ends_at(met: &'static str) -> impl Fn(usize, &mut Peer) + Send + Sync {
    move |index, peer| {
        peer.accept_connect();
        while let Some((opcode, body)) = peer.read() {
            if opcode != EXECUTE {
                continue;
            }
            let (id, mql) = support::statement_of(&body);
            if index == 0 && mql == met {
                peer.end_session();
                break;
            }
            match mql.as_str() {
                "BEGIN TRANSACTION" => peer.begun(id),
                "COMMIT" => peer.mql_ok(id, None),
                _ => peer.mql_ok_state(id, 0x01, Some(1)),
            }
        }
        peer.drain();
    }
}

#[test]
fn a_transaction_runs_again_on_a_new_connection_where_a_session_a_plugin_ended_met_it() {
    for (met, runs) in [("INSERT", 2), ("COMMIT", 2), ("BEGIN TRANSACTION", 1)] {
        let (url, server) = serve_each(2, ends_at(met));
        let pool = Pool::with_config(PoolConfig::new(config(&url))).unwrap();
        let options = TransactionOptions::default()
            .with_retry(RetryPolicy::default().with_initial_delay(Duration::from_millis(1)));
        let mut ran = 0;
        pool.transaction(options, |tx| {
            ran += 1;
            tx.execute("INSERT")
        })
        .unwrap();
        assert_eq!(ran, runs, "{met}");
        pool.close();
        server.join().unwrap();
    }
}

// Statement answers

/// A handler that records each answer it is told of, as text, and then panics.
fn recording(config: &Config) -> (Config, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let told = Arc::clone(&seen);
    let config = config.clone().with_statement_answered(move |answer| {
        let values: Vec<_> = answer.annotations.iter().map(|(name, value)| format!(" {name}={value:?}")).collect();
        told.lock().unwrap().push(format!("{} {}{}", answer.mql, answer.succeeded, values.concat()));
        std::panic::resume_unwind(Box::new("the handler failed"));
    });
    (config, seen)
}

#[test]
fn a_statements_answer_reaches_the_application_with_its_values_before_its_caller_sees_it_end() {
    let (url, server) = serve(|peer| {
        peer.accept_connect();
        let (id, _) = peer.statement();
        peer.schema(id);
        peer.annotated(id, "rows");
        peer.end(id, false);
        let (id, _) = peer.statement();
        peer.mql_ok(id, Some(1));
        let (id, _) = peer.statement();
        peer.annotated(id, "refused");
        peer.error(id, USER, "UNIQUE_VIOLATION");
        peer.drain();
    });
    let (config, seen) = recording(&config(&url));
    let conn = Connection::connect_with(&config).unwrap();
    conn.execute("FROM [A].[B]").unwrap();
    assert_eq!(*seen.lock().unwrap(), [r#"FROM [A].[B] true kit.note=Text("rows")"#]);
    conn.execute("INSERT 1").unwrap();
    assert_eq!(seen.lock().unwrap().last().unwrap(), "INSERT 1 true");
    conn.execute("INSERT 2").unwrap_err();
    assert_eq!(seen.lock().unwrap().last().unwrap(), r#"INSERT 2 false kit.note=Text("refused")"#);
    conn.close().unwrap();
    server.join().unwrap();
}

#[test]
fn every_statement_the_client_sends_is_told_once_and_never_a_reset_one_never_sent_or_one_never_answered() {
    let (url, server) = serve(|peer| {
        peer.accept_connect();
        while let Some((opcode, body)) = peer.read() {
            if opcode == RESET {
                peer.reset_ok(u32::from_le_bytes(body[..4].try_into().unwrap()));
                continue;
            }
            let (id, mql) = support::statement_of(&body);
            match mql.split(' ').next().unwrap() {
                "BEGIN" => peer.begun(id),
                "FAIL" => peer.error_state(id, 0x01, USER, "X"),
                "SUBSCRIBE" => peer.subscribed(id, "sub_1", 1),
                "UPDATE" => peer.mql_ok_state(id, 0x01, Some(1)),
                "DROP" => return,
                _ => peer.mql_ok(id, None),
            }
        }
    });
    let (config, seen) = recording(&config(&url));
    let conn = Connection::connect_with(&config).unwrap();
    conn.transaction(TransactionOptions::default(), |tx| tx.execute("UPDATE 1")).unwrap();
    conn.batch(["UPDATE 2", "FAIL"]).unwrap_err();
    conn.subscribe("SUBSCRIBE TO [A].[B]").unwrap().unsubscribe().unwrap();
    conn.reset().unwrap();
    conn.execute(Statement::new("NEVER").with_page(0, 0)).unwrap_err();
    conn.execute("DROP").unwrap_err();
    conn.execute("AFTER").unwrap_err();
    assert_eq!(
        *seen.lock().unwrap(),
        [
            "BEGIN TRANSACTION true",
            "UPDATE 1 true",
            "COMMIT true",
            "BEGIN TRANSACTION true",
            "UPDATE 2 true",
            "FAIL false",
            "ROLLBACK true",
            "SUBSCRIBE TO [A].[B] true",
            "UNSUBSCRIBE @subscription true",
        ]
    );
    server.join().unwrap();
}
