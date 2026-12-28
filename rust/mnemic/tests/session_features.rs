// SPDX-License-Identifier: Apache-2.0

//! What a connection asks its server for and gives it, against the scripted server: session parameters from the URL and
//! the configuration, the features whose answers it reads, and what it makes of those answers. The session decides each,
//! which both APIs share; what an API adds of its own is tested through both.

mod support;

use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use mnemic::blocking::{Connection, Pool};
use mnemic::protocol::{Connect, Features, connect_body};
use mnemic::{
    CancelReason, Config, Error, ErrorClass, PoolConfig, RequestOutcome, RetryPolicy, SessionParameter, Statement,
    TransactionOptions, Uuid,
};
use support::{CANCEL, CONNECT, CONNECT_WITH_SESSION_PARAMETERS, EXECUTE, Peer, RESET, serve, serve_each};

const USER: u8 = 0;
const TRANSIENT: u8 = 1;

fn config(url: &str) -> Config {
    Config::parse(url).unwrap().with_connect_timeout(Duration::from_secs(10))
}

/// The next statement, its body, its identifier and its text; a reset, such as a pool's, is answered meanwhile.
fn next_statement(peer: &mut Peer) -> Option<(Vec<u8>, u32, String)> {
    loop {
        let (opcode, body) = peer.read()?;
        if opcode == RESET {
            peer.reset_ok(u32::from_le_bytes(body[..4].try_into().unwrap()));
            continue;
        }
        let (id, mql) = support::statement_of(&body);
        return Some((body, id, mql));
    }
}

// Session parameters at connect

/// What a connection asks for: every feature the core reads, and that the server serves it itself, which the client chose.
const ASKED: Features = Features::READ.with(Features::SERVED_HERE);

#[test]
fn session_parameters_of_the_url_and_the_configuration_go_together_in_the_order_of_their_names() {
    let (url, server) = serve(|peer| {
        let expected = Connect {
            parameters: vec![
                SessionParameter::new("a", "1"),
                SessionParameter::optional("kit.p", "x"),
                SessionParameter::new("Slow_Query_Threshold", "250ms"),
            ],
            features: ASKED,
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
        for (id, features) in [(1, ASKED), (2, Features::NONE)] {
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
        assert!(!failure.is_retryable(), "{code}");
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
        while let Some((_, id, mql)) = next_statement(peer) {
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
        while let Some((_, id, mql)) = next_statement(peer) {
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

// A commit whose outcome the client cannot know

/// The flags and the named transaction of an `ExecuteMql`'s body.
fn asked(body: &[u8]) -> (u8, Option<Uuid>) {
    let at = if body[4] & 0x04 != 0 { 13 } else { 5 };
    let named = (body[4] & 0x10 != 0).then(|| Uuid::from_bytes(body[at..at + 16].try_into().unwrap()));
    (body[4], named)
}

fn asking(url: &str) -> Config {
    config(url).with_unknown_commit_outcomes(true)
}

/// Requires a failure to be the unknown outcome of a transaction's commit, and never one to retry.
fn unknown(failure: &Error, transaction: Uuid, class: ErrorClass, code: &str) -> Option<Error> {
    let Error::TransactionOutcomeUnknown(unknown) = failure else { panic!("{failure:?}") };
    assert_eq!(unknown.transaction_id(), transaction);
    assert_eq!((failure.class(), failure.code()), (Some(class), Some(code)));
    assert!(!failure.is_retryable());
    unknown.cause().cloned()
}

const TRANSACTION: Uuid = Uuid::from_bytes([1, 147, 242, 161, 123, 92, 125, 17, 142, 42, 145, 183, 196, 208, 95, 19]);

#[tokio::test(flavor = "multi_thread")]
async fn every_request_asks_for_its_commits_outcome_and_a_statement_on_its_own_names_its_transaction() {
    let (url, server) = serve(|peer| {
        peer.accept_connect();
        // The first is answered once the second arrived, which so was sent behind an unanswered request.
        let first = peer.expect(EXECUTE);
        let second = peer.expect(EXECUTE);
        let mut read = vec![asked(&first), asked(&second)];
        for body in [first, second] {
            peer.mql_ok(support::statement_of(&body).0, Some(1));
        }
        while let Some((body, id, mql)) = next_statement(peer) {
            read.push(asked(&body));
            match mql.split_once(' ').unwrap_or((&mql, "")) {
                ("BEGIN", _) => peer.begun(id),
                ("UPDATE", _) => peer.mql_ok_state(id, 0x01, Some(1)),
                // A statement after which the session holds a joined transaction, a migration or a setting.
                ("HOLD", state) => peer.mql_ok_state(id, state.parse().unwrap(), None),
                _ => peer.mql_ok(id, None),
            }
        }
        let flags: Vec<u8> = read.iter().map(|(flags, _)| *flags).collect();
        let own = [0x08; 6];
        assert_eq!(flags, [&[0x18, 0x08, 0x19, 0x18][..], &own, &[0x18, 0x08, 0x18, 0x08, 0x18, 0x18]].concat());
        assert_eq!(read[3].1, Some(TRANSACTION));
        let mut named: Vec<_> = read.iter().filter_map(|(_, named)| named.map(|t| *t.as_bytes())).collect();
        let count = named.len();
        named.sort_unstable();
        named.dedup();
        assert_eq!(named.len(), count, "each statement names a transaction of its own");
    });
    let conn = mnemic::Connection::connect_with(&asking(&url)).await.unwrap();
    let (first, second) = tokio::join!(conn.execute("INSERT 1"), conn.execute("INSERT 2"));
    first.and(second).unwrap();
    conn.execute(Statement::new("INSERT 3").with_total_count()).await.unwrap();
    conn.execute(Statement::new("INSERT 4").with_transaction_id(TRANSACTION)).await.unwrap();
    conn.transaction(TransactionOptions::default(), async |tx| tx.execute("UPDATE 5").await).await.unwrap();
    conn.batch(["UPDATE 6"]).await.unwrap();
    for state in ["HOLD 2", "HOLD 4", "HOLD 8"] {
        conn.execute(state).await.unwrap();
        conn.execute("INSERT 7").await.unwrap();
    }
    conn.close().await.unwrap();
    server.join().unwrap();
}

/// Reads one statement and ends the stream in place of its answer, giving the statement's flags and transaction.
fn drops_the_first(answer: impl Fn(&mut Peer, u32) + Send + 'static) -> (String, std::thread::JoinHandle<()>, Asked) {
    let seen: Asked = Arc::default();
    let sent = Arc::clone(&seen);
    let (url, server) = serve(move |peer| {
        peer.accept_connect();
        let body = peer.expect(EXECUTE);
        sent.lock().unwrap().push(asked(&body));
        answer(peer, support::statement_of(&body).0);
    });
    (url, server, seen)
}

type Asked = Arc<Mutex<Vec<(u8, Option<Uuid>)>>>;

#[test]
fn a_connection_that_does_not_ask_sets_no_flag_and_reports_its_own_failure() {
    let (url, server, seen) = drops_the_first(|_, _| {});
    let conn = Connection::connect_with(&config(&url)).unwrap();
    let failure = conn.execute("INSERT").unwrap_err();
    assert!(matches!(failure, Error::Connection(_)) && failure.outcome() == Some(RequestOutcome::Unknown), "{failure}");
    server.join().unwrap();
    assert_eq!(*seen.lock().unwrap(), [(0, None)]);
}

#[test]
fn a_statement_on_its_own_written_and_never_answered_is_of_unknown_outcome() {
    let sends: [fn(&Connection) -> Error; 2] =
        [|conn| conn.execute("INSERT").unwrap_err(), |conn| conn.query("INSERT").unwrap_err()];
    for send in sends {
        let (url, server, seen) = drops_the_first(|_, _| {});
        let failure = send(&Connection::connect_with(&asking(&url)).unwrap());
        server.join().unwrap();
        let named = seen.lock().unwrap()[0].1.unwrap();
        let cause = unknown(&failure, named, ErrorClass::Cancellation, "COMMIT_OUTCOME_UNKNOWN");
        assert!(matches!(cause, Some(Error::Connection(_))));
        assert_eq!(failure.outcome(), Some(RequestOutcome::Unknown));
        // Telemetry names the connection's failure, since the server answered nothing.
        assert_eq!(mnemic::telemetry::error_type(&failure), ("ConnectionFailed".into(), None));
    }
}

#[test]
fn a_cancelled_statement_never_answered_is_of_unknown_outcome() {
    let (url, server, seen) = drops_the_first(|peer, _| peer.drain());
    let conn = Connection::connect_with(&asking(&url).with_cancel_grace(Duration::from_millis(20))).unwrap();
    let failure = conn.execute(Statement::new("INSERT").with_timeout(Duration::from_millis(20))).unwrap_err();
    // A cancellation says that nothing took effect, which nothing tells here.
    let named = seen.lock().unwrap()[0].1.unwrap();
    unknown(&failure, named, ErrorClass::Cancellation, "COMMIT_OUTCOME_UNKNOWN");
    server.join().unwrap();
}

#[test]
fn a_statement_the_sessions_end_failed_is_never_of_unknown_outcome() {
    let (url, server, _) = drops_the_first(|peer, _| peer.end_session());
    let failure = Connection::connect_with(&asking(&url)).unwrap().execute("INSERT").unwrap_err();
    assert!(matches!(failure, Error::SessionEnded(_)), "{failure}");
    server.join().unwrap();
}

/// A statement whose rows broke off may have written, however they are read (`conventions.md#unknown-commit-outcomes`).
#[test]
fn rows_that_break_off_are_of_unknown_outcome_however_they_are_read() {
    for collected in [false, true] {
        let (url, server, _) = drops_the_first(Peer::schema);
        let conn = Connection::connect_with(&asking(&url)).unwrap();
        let failure = if collected {
            conn.execute("FROM [A].[B]").unwrap_err()
        } else {
            conn.query("FROM [A].[B]").and_then(Iterator::collect::<mnemic::Result<Vec<_>>>).unwrap_err()
        };
        assert!(matches!(failure, Error::TransactionOutcomeUnknown(_)), "{failure}");
        server.join().unwrap();
    }
}

#[test]
fn an_error_the_server_marked_names_the_transaction_it_left_in_doubt() {
    for (class, code, cancelled) in
        [(ErrorClass::Transient, "WAL_FLUSH_FAILED", false), (ErrorClass::Cancellation, "COMMIT_OUTCOME_UNKNOWN", true)]
    {
        let (url, server, seen) = drops_the_first(move |peer, id| {
            if cancelled {
                peer.expect(CANCEL);
            }
            peer.error_in_doubt(id, class.as_byte(), code, TRANSACTION);
            peer.drain();
        });
        let conn = Connection::connect_with(&config(&url)).unwrap();
        let mut statement = Statement::new("INSERT").with_commit_outcome();
        if cancelled {
            statement = statement.with_timeout(Duration::from_millis(20));
        }
        let failure = conn.execute(statement).unwrap_err();
        assert!(unknown(&failure, TRANSACTION, class, code).is_none(), "{code}");
        assert_eq!(mnemic::telemetry::error_type(&failure).1.as_deref(), Some(code));
        conn.close().unwrap();
        server.join().unwrap();
        assert_eq!(*seen.lock().unwrap(), [(0x08, None)]);
    }
}

/// Begins the transaction `TRANSACTION` and answers its `COMMIT` as in doubt, or ends the stream in place of it.
fn commit_in_doubt(answered: bool) -> impl Fn(&mut Peer) + Send + 'static {
    move |peer| {
        peer.accept_connect();
        while let Some((_, id, mql)) = next_statement(peer) {
            match mql.as_str() {
                "BEGIN TRANSACTION" => peer.begun_as(id, TRANSACTION),
                "COMMIT" if answered => {
                    peer.error(id, ErrorClass::Cancellation.as_byte(), "COMMIT_OUTCOME_UNKNOWN");
                    // Nothing follows: neither a second COMMIT nor another attempt.
                    assert_eq!(peer.read(), None);
                }
                "COMMIT" => return,
                _ => peer.mql_ok_state(id, 0x01, Some(1)),
            }
        }
    }
}

/// Requires what the `COMMIT` of a transaction failed with, by whether its server answered and its connection asks.
fn commit_failed(failure: &Error, answered: bool, asks: bool) {
    if answered || asks {
        let cause = unknown(failure, TRANSACTION, ErrorClass::Cancellation, "COMMIT_OUTCOME_UNKNOWN");
        assert_eq!(cause.is_none(), answered);
    } else {
        assert!(!matches!(failure, Error::TransactionOutcomeUnknown(_)), "{failure}");
        assert_eq!(failure.outcome(), Some(RequestOutcome::Unknown));
    }
}

const IN_DOUBT: [(bool, bool); 4] = [(true, false), (true, true), (false, true), (false, false)];

#[test]
fn a_commit_in_doubt_names_its_transaction() {
    let commits: [fn(&Connection) -> Error; 3] = [
        |conn| conn.begin().unwrap().commit().unwrap_err(),
        |conn| conn.transaction(TransactionOptions::default(), |tx| tx.execute("INSERT")).unwrap_err(),
        |conn| conn.batch(["INSERT"]).unwrap_err(),
    ];
    for commit in commits {
        for (answered, asks) in IN_DOUBT {
            let (url, server) = serve(commit_in_doubt(answered));
            let conn = Connection::connect_with(&config(&url).with_unknown_commit_outcomes(asks)).unwrap();
            commit_failed(&commit(&conn), answered, asks);
            drop(conn);
            server.join().unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn async_a_commit_in_doubt_names_its_transaction() {
    for how in 0..3 {
        for (answered, asks) in IN_DOUBT {
            let (url, server) = serve(commit_in_doubt(answered));
            let config = config(&url).with_unknown_commit_outcomes(asks);
            let conn = mnemic::Connection::connect_with(&config).await.unwrap();
            let failure = match how {
                0 => conn.begin().await.unwrap().commit().await.unwrap_err(),
                1 => conn
                    .transaction(TransactionOptions::default(), async |tx| tx.execute("INSERT").await)
                    .await
                    .unwrap_err(),
                _ => conn.batch(["INSERT"]).await.unwrap_err(),
            };
            commit_failed(&failure, answered, asks);
            drop(conn);
            server.join().unwrap();
        }
    }
}

#[test]
fn a_begin_never_answered_is_of_no_unknown_outcome_and_its_transaction_runs_again() {
    let (url, server) = serve_each(2, |index, peer| {
        peer.accept_connect();
        while let Some((_, id, mql)) = next_statement(peer) {
            match mql.as_str() {
                "BEGIN TRANSACTION" if index == 0 => return,
                "BEGIN TRANSACTION" => peer.begun(id),
                "COMMIT" => peer.mql_ok(id, None),
                _ => peer.mql_ok_state(id, 0x01, Some(1)),
            }
        }
    });
    let pool = Pool::with_config(PoolConfig::new(asking(&url))).unwrap();
    let options =
        TransactionOptions::default().with_retry(RetryPolicy::default().with_initial_delay(Duration::from_millis(1)));
    pool.transaction(options, |tx| tx.execute("INSERT")).unwrap();
    pool.close();
    server.join().unwrap();
}

/// A handler of statement answers that uses its connection, or blocks, holds up no caller past its timeout.
#[test]
fn a_handler_that_uses_its_connection_or_blocks_holds_no_caller_past_its_timeout() {
    for blocks in [false, true] {
        let (url, server) = serve(|peer| {
            peer.accept_connect();
            while let Some((_, id, _)) = next_statement(peer) {
                peer.mql_ok(id, Some(0));
            }
        });
        let slot: Arc<OnceLock<Connection>> = Arc::default();
        let refused = Arc::new(Mutex::new(Vec::new()));
        let (inside, said) = (Arc::clone(&slot), Arc::clone(&refused));
        let (release, released) = std::sync::mpsc::channel::<()>();
        let released = Mutex::new(released);
        let handler = move |answer: &mnemic::StatementAnswer| {
            if answer.mql != "INSERT A" {
                return;
            }
            if blocks {
                // Until the caller stopped waiting for it.
                released.lock().expect("no panic").recv_timeout(Duration::from_secs(60)).ok();
            } else {
                let connection = inside.get().expect("the connection is open");
                assert!(connection.is_open());
                said.lock().expect("no panic").push(connection.execute("INSERT B").map(drop));
            }
        };
        let config = config(&url).with_statement_answered(handler).with_cancel_grace(Duration::from_millis(500));
        let connection = Connection::connect_with(&config).unwrap();
        assert!(slot.set(connection.clone()).is_ok());
        let (tell, told) = std::sync::mpsc::channel();
        let caller = connection.clone();
        std::thread::spawn(move || {
            let timeout = Duration::from_secs(2);
            tell.send(caller.execute(Statement::new("INSERT A").with_timeout(timeout)).map(drop)).ok();
        });
        told.recv_timeout(Duration::from_secs(30)).expect("the caller waits past its timeout").expect("its answer");
        release.send(()).ok();
        if !blocks {
            let refused = refused.lock().expect("no panic");
            assert!(matches!(&refused[..], [Err(Error::Refused(_))]), "{refused:?}");
            connection.execute("INSERT C").expect("the connection goes on");
        }
        connection.close().unwrap();
        server.join().unwrap();
    }
}
