// SPDX-License-Identifier: Apache-2.0

//! What no trace and no scenario of the conformance kit shows, against the same scripted servers in both APIs.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicU16, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

use mnemic_kit::{Json, json, str_of};

use super::scenarios::{Async, Blocking, Client, NO_ANSWER, Placed, Play, lock, outcome};
use crate::address::Reads;
use crate::config::{Config, DEFAULT_CANCEL_GRACE, DEFAULT_SELECT_TIMEOUT};
use crate::error::Error;
use crate::known::TransactionOutcome;
use crate::pool_state::{DEFAULT_SETTLE_TIMEOUT, GroupTimers, PoolConfig};
use crate::statement::Statement;
use crate::telemetry::{Operation, OperationRecord, PoolInfo, PoolRecord, PoolStatsSource, Telemetry};
use crate::transaction::{RetryPolicy, TransactionOptions};
use crate::{ErrorClass, ServerError, Uuid};

const MIB: usize = 1024 * 1024;

/// The times of the kit's scenarios are a few milliseconds, which a machine that is busy with other tests does not keep: the
/// scenarios hold this alone, and the tests that need the processors share it.
static PROCESSORS: RwLock<()> = RwLock::new(());

pub(super) fn heavy() -> RwLockReadGuard<'static, ()> {
    PROCESSORS.read().unwrap_or_else(PoisonError::into_inner)
}

pub(super) fn undisturbed() -> RwLockWriteGuard<'static, ()> {
    PROCESSORS.write().unwrap_or_else(PoisonError::into_inner)
}

macro_rules! in_both {
    ($($(#[$doc:meta])* $name:ident)*) => {$(
        mod $name {
            use super::*;

            $(#[$doc])*
            #[test]
            fn in_the_async_api() {
                let _heavy = heavy();
                super::$name::<Async>();
            }

            $(#[$doc])*
            #[test]
            fn in_the_blocking_api() {
                let _heavy = heavy();
                super::$name::<Blocking>();
            }
        }
    )*};
}

in_both! {
    a_failure_from_elsewhere_saves_nothing_twice
    a_function_that_committed_itself_never_runs_again
    a_write_that_may_have_happened_is_never_forgotten
    a_position_told_with_a_doubt_does_not_end_it
    a_write_through_a_direct_pool_is_never_forgotten
    a_question_whose_answer_is_lost_is_put_again
    a_question_that_finds_no_server_any_more_names_its_transaction
    a_commit_asked_about_when_the_pool_closes_stays_unknown
    only_a_connection_whose_silence_counts_has_little_unsent
    a_streamed_write_whose_answer_is_lost_has_an_unknown_outcome
    a_batch_is_sent_again_until_its_commit_is_written
    a_batch_that_commits_itself_is_not_sent_again
    what_a_failed_batch_saved_is_never_forgotten
    what_a_batch_given_up_may_save_is_never_forgotten
    a_batch_whose_time_ran_out_is_not_sent_again
    a_commit_behind_a_query_given_up_is_never_written
    a_current_answer_right_after_a_lost_write_ends_the_doubt
    an_address_that_leads_to_another_server_keeps_no_call_busy
    a_statement_that_takes_long_to_send_is_not_cut_off
    a_connection_given_back_wakes_a_call_that_waits_to_open_one
    closing_ends_every_call_that_waits_for_a_place
    a_call_refused_in_a_full_pool_keeps_its_own_reason
    a_lease_for_reading_goes_where_it_is_told
    a_callback_that_panics_is_called_again
    the_timers_go_on_after_a_panic
    no_text_shows_the_password
    a_write_behind_a_commit_of_the_functions_own_is_never_forgotten
    a_write_behind_a_begin_the_server_refuses_is_never_forgotten
    rows_of_a_write_dropped_early_are_never_forgotten
    a_server_that_ends_each_session_is_not_stormed
    a_server_that_answers_nothing_is_found_out_while_more_is_sent
    a_server_that_takes_no_byte_is_found_out
    a_pause_ends_with_the_pool
    a_function_whose_pool_closes_says_so
    an_opening_the_pool_ends_is_no_failure
    a_question_ends_with_its_time
    a_batch_that_may_still_be_open_is_not_sent_again
    a_call_that_finds_no_server_names_what_ended_its_attempt
    a_function_fails_with_the_error_it_made_itself
    a_transaction_function_ends_with_its_time
    a_time_that_ends_between_two_runs_begins_no_other
    a_long_write_goes_through_though_another_server_took_over
    #[cfg(unix)]
    an_answer_that_comes_while_the_process_stands_still_is_read
    a_function_that_may_run_once_never_runs_again
    a_pool_tells_what_its_calls_meet
}

/// Starts the servers of a test that looks at no time: its client has the times of an application, which a busy machine
/// keeps.
pub(super) fn started(scenario: &Json) -> Arc<Play> {
    let mut kit = mnemic_kit::read("groups.json");
    let timers = GroupTimers::default();
    let ms = |time: Duration| u64::try_from(time.as_millis()).unwrap();
    kit["times"] = json!({
        "heartbeatMs": timers.rules.heartbeat,
        "checkGapMs": timers.rules.check_gap,
        "downFirstMs": timers.rules.down_first,
        "downMostMs": timers.rules.down_most,
        "refusedMs": timers.rules.refused,
        "pongMs": ms(timers.silence),
        "shortPongMs": ms(timers.short_silence),
        "checkMs": ms(timers.check),
        "signInMs": ms(timers.sign_in),
        "selectMs": ms(DEFAULT_SELECT_TIMEOUT),
        "settleMs": ms(DEFAULT_SETTLE_TIMEOUT),
        "graceMs": ms(DEFAULT_CANCEL_GRACE),
    });
    played(kit, scenario)
}

/// The same for a test that waits for one of the times to pass: they are the short ones of the kit.
pub(super) fn started_with_short_times(scenario: &Json) -> Arc<Play> {
    played(mnemic_kit::read("groups.json"), scenario)
}

fn played(mut kit: Json, scenario: &Json) -> Arc<Play> {
    // The byte after the request's id says that the session holds a transaction.
    let frame = str_of(&kit["frames"]["Transient/BUSY, nothing in doubt"]).to_owned();
    kit["frames"][BUSY_INSIDE] = format!("{}01{}", &frame[..18], &frame[20..]).into();
    Play::new(Arc::new(kit), scenario.clone())
}

/// A refusal of a statement whose transaction is still there.
const BUSY_INSIDE: &str = "Transient/BUSY, in the transaction";

pub(super) fn writes() -> Json {
    json!({"epoch": 7, "flags": ["writes", "reads", "staleReads", "outcomes"]})
}

pub(super) fn only_reads() -> Json {
    json!({"epoch": 7, "flags": ["reads", "staleReads"], "writable": "a"})
}

pub(super) fn stale(text: &str) -> Statement {
    Statement::new(text).with_reads(Reads::ReadOnly).with_staleness(Duration::from_secs(5))
}

/// Waits until the condition holds, for at most half a minute: a busy machine takes its time.
pub(super) fn until(what: &str, holds: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(30);
    while !holds() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// A function that fails with an error of another server runs again as its class says, since that failure ends the attempt
/// (`conventions.md#retrying-transactions`): each run is rolled back before the next, and none commits. Five attempts are
/// for a conflict, and a change has its time.
fn a_failure_from_elsewhere_saves_nothing_twice<C: Client>() {
    let elsewhere = [
        (ErrorClass::Transient, "BUSY", None),
        (ErrorClass::Conflict, "WRITE_CONFLICT", Some(5)),
        (ErrorClass::User, "INVALID_STATEMENT", Some(1)),
    ];
    for (class, code, runs) in elsewhere {
        let play = started(&json!({"url": "tcp://app:secret@{a}/shop", "servers": {"a": {"tells": writes()}}}));
        let client = C::open(play.config());
        let began = Instant::now();
        let given = client
            .transaction_failing(&["WORK"], &|| Error::Server(ServerError::new(class, code, "another server's", None)));
        assert_eq!(outcome(given.error.as_ref()), format!("{}/{code}", class.as_str()));
        match runs {
            Some(runs) => assert_eq!(given.runs, runs, "{code}"),
            None => assert!(began.elapsed() >= Duration::from_secs(2) && given.runs > 1, "{} runs", given.runs),
        }
        client.close();
        assert_eq!(play.statements(), ["BEGIN", "WORK", "ROLLBACK"].repeat(given.runs), "{code}");
    }
}

/// A function that sent a `COMMIT` of its own saved its work, whatever it fails with afterwards.
fn a_function_that_committed_itself_never_runs_again<C: Client>() {
    let play = started(&json!({"url": "tcp://app:secret@{a}/shop", "servers": {"a": {"tells": writes()}}}));
    let client = C::open(play.config());
    let given = client.transaction_failing(&["WORK", "COMMIT"], &|| {
        Error::Server(ServerError::new(ErrorClass::Transient, "BUSY", "another server's", None))
    });
    assert_eq!((given.runs, outcome(given.error.as_ref()).as_str()), (1, "Transient/BUSY"));
    client.close();
    assert_eq!(play.received("a"), ["BEGIN", "WORK", "COMMIT"]);
}

/// Whoever sent a write that ended without an answer, the next declared read asks for current data.
fn a_write_that_may_have_happened_is_never_forgotten<C: Client>() {
    let lost = json!(["(close)"]);
    let first = json!(["position 7, current", "done"]);
    let ways: [(&str, Json, Vec<Statement>); 8] = [
        ("lost", json!({"WORK": [first, lost]}), vec!["WORK".into()]),
        ("lost beside its transaction", json!({"WORK": first, "GRANT": lost}), vec!["BEGIN".into(), "GRANT".into()]),
        (
            "in doubt beside its transaction",
            json!({"WORK": first, "GRANT": ["Transient/BUSY, in doubt"]}),
            vec!["BEGIN".into(), "GRANT".into()],
        ),
        (
            "cancelled",
            json!({"WORK": [first, []]}),
            vec![Statement::new("WORK").with_timeout(Duration::from_millis(100))],
        ),
        ("in doubt", json!({"WORK": [first, ["Transient/BUSY, in doubt"]]}), vec!["WORK".into()]),
        (
            "a COMMIT as text",
            json!({"WORK": [first, ["done"]], "COMMIT": lost}),
            vec!["BEGIN".into(), "WORK".into(), "COMMIT".into()],
        ),
        ("without a position", json!({"WORK": [first, ["done"]]}), vec!["WORK".into()]),
        ("unknown", json!({"WORK": [first, ["Cancellation/COMMIT_OUTCOME_UNKNOWN"]]}), vec!["WORK".into()]),
    ];
    for (way, answers, statements) in ways {
        let play = started(&json!({
            "url": "tcp://app:secret@{a}/shop",
            "servers": {"a": {"tells": writes(), "answers": answers}, "b": {"tells": only_reads()}}
        }));
        let client = C::open(play.config());
        assert!(client.execute(Statement::new("WORK"), None).error.is_none());
        assert!(client.query(stale("ROWS"), Duration::ZERO).error.is_none());
        client.on_a_lease(statements);
        let read = client.query(stale("ROWS"), Duration::ZERO);
        assert_eq!(outcome(read.error.as_ref()), "success", "{way}");
        client.close();
        assert_eq!(play.declared("b"), [Some((5000, 7)), Some((0, -1))], "{way}");
    }
}

/// A kind of work, the statement of it whose answer the test is about, and how it is run.
type Work<C> = (&'static str, &'static str, fn(&C));

/// The answer tells a position and then that its outcome is in doubt, or breaks off. Nobody can be sure of that write, so the
/// next read asks for current data, whatever kind of work it was.
fn a_position_told_with_a_doubt_does_not_end_it<C: Client>() {
    let ways: [Work<C>; 6] = [
        ("a statement", "INSERT", |client| drop(client.execute("INSERT".into(), None))),
        ("a statement on a lease", "INSERT", |client| client.on_a_lease(vec!["INSERT".into()])),
        ("a COMMIT on a lease", "COMMIT", |client| {
            client.on_a_lease(vec!["BEGIN".into(), "INSERT".into(), "COMMIT".into()]);
        }),
        ("a batch", "COMMIT", |client| assert!(client.batch(&["INSERT"]).is_err())),
        ("a batch with a COMMIT of its own", "COMMIT", |client| assert!(client.batch(&["INSERT", "COMMIT"]).is_err())),
        ("a transaction function", "COMMIT", |client| {
            assert!(client.transaction(&["INSERT".to_owned()], None).error.is_some());
        }),
    ];
    for end in ["Transient/BUSY, in doubt", "Cancellation/COMMIT_OUTCOME_UNKNOWN", "(close)"] {
        for (way, last, work) in ways {
            let refused = json!(["User/INVALID_STATEMENT, nothing in doubt"]);
            let mut answers = json!({"WORK": ["position 7, current", "done"], "SHOW": refused});
            answers[last] = json!(["position 9, current", end]);
            let play = started(&json!({
                "url": "tcp://app:secret@{a}/shop",
                "servers": {"a": {"tells": writes(), "answers": answers}, "b": {"tells": only_reads()}}
            }));
            let client = C::open(play.config());
            assert!(client.execute("WORK".into(), None).error.is_none());
            work(&client);
            assert!(client.query(stale("ROWS"), Duration::ZERO).error.is_none());
            client.close();
            assert_eq!(play.declared("b"), [Some((0, -1))], "{way}, {end}: {}", play.seen());
        }
    }
}

/// The same with `direct`, where the pool follows no group and still reads what it wrote.
fn a_write_through_a_direct_pool_is_never_forgotten<C: Client>() {
    let first = json!(["position 7, current", "done"]);
    for (way, second) in [("lost", json!(["(close)"])), ("without a position", json!(["done"]))] {
        let play = started(&json!({
            "url": "tcp://app:secret@{a}/shop?direct=true",
            "servers": {"a": {"tells": writes(), "answers": {"WORK": [first, second]}}}
        }));
        let client = C::open(play.config());
        assert!(client.execute(Statement::new("WORK"), None).error.is_none());
        assert!(client.query(stale("ROWS"), Duration::ZERO).error.is_none());
        client.execute(Statement::new("WORK"), None);
        assert!(client.query(stale("ROWS"), Duration::ZERO).error.is_none(), "{way}");
        client.close();
        assert_eq!(play.declared("a"), [None, Some((5000, 7)), None, Some((0, -1))], "{way}");
    }
}

/// Whether the error names the transaction, and that the pool is closed where it was.
fn names(error: &Error, transaction: Option<Uuid>, closed: bool) -> bool {
    let Error::TransactionOutcomeUnknown(unknown) = error else {
        return false;
    };
    transaction.is_none_or(|id| unknown.transaction_id() == id)
        && error.to_string().contains("pool was closed") == closed
}

/// No server is left to ask, or the pool closes, before the question was put or while its answer is awaited: the application
/// learns that the outcome of its transaction is unknown, at once when the pool closes.
fn a_question_that_finds_no_server_any_more_names_its_transaction<C: Client>() {
    let asked: Uuid = "0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13".parse().unwrap();
    for (signs_in, answer, closes) in [
        (1, json!(["(close)"]), false),
        (1, json!(["(close)"]), true),
        (1, json!([{"waitMs": 20_000}, "running"]), true),
        (0, json!([]), true),
    ] {
        let play = started_with_short_times(&json!({
            "url": "tcp://app:secret@{a}/shop",
            "asksItself": true,
            "signsIn": signs_in,
            "servers": {"a": {"tells": writes(), "answers": {"SHOW": answer}}}
        }));
        let client = C::open(play.config());
        let (error, took) = std::thread::scope(|scope| {
            let answer = scope.spawn(|| client.outcome_of(asked, None).expect_err("nobody answered"));
            until("the call begins to ask", || {
                play.sessions("a") > 0 && (signs_in == 0 || !play.received("a").is_empty())
            });
            let began = Instant::now();
            if closes {
                client.start_close();
            }
            (answer.join().unwrap(), began.elapsed())
        });
        assert!(names(&error, Some(asked), closes), "{signs_in} {closes}: {error:?}");
        assert!(!closes || took < Duration::from_secs(10), "{signs_in}: the call ended after {took:?}");
        client.close();
        // A pool that was closed before has nobody to ask, and the call asked nothing.
    }
}

/// The application has to learn which transaction may have committed, which "the pool is closed" alone would not tell.
fn a_commit_asked_about_when_the_pool_closes_stays_unknown<C: Client>() {
    let unanswered = json!([{"waitMs": 20_000}, "running"]);
    for answer in [json!(["schema of an outcome", "running", "end of rows"]), unanswered] {
        let play = started(&json!({
            "url": "tcp://app:secret@{a}/shop",
            "servers": {"a": {"tells": writes(), "answers": {"COMMIT": ["(close)"], "SHOW": answer}}}
        }));
        let client = C::open(play.config());
        let (given, took) = std::thread::scope(|scope| {
            let call = scope.spawn(|| client.transaction(&["WORK".to_owned()], None));
            until("the question arrives", || play.received("a").iter().any(|word| word == "SHOW"));
            let began = Instant::now();
            client.start_close();
            (call.join().unwrap(), began.elapsed())
        });
        client.close();
        let error = given.error.expect("nobody knows what became of it");
        assert!(names(&error, None, true) && given.runs == 1, "{} runs: {error:?}", given.runs);
        assert!(took < Duration::from_secs(10), "the call ended after {took:?}");
    }
}

/// Bounding what the system holds slows a long way down, so only a connection pays for it whose silence is counted.
fn only_a_connection_whose_silence_counts_has_little_unsent<C: Client>() {
    for (tells, query, bounded) in [(writes(), "", true), (Json::Null, "", false), (writes(), "?direct=true", false)] {
        let play = started(&json!({
            "url": format!("tcp://app:secret@{{a}}/shop{query}"), "servers": {"a": {"tells": tells}}
        }));
        let client = C::open(play.config());
        let lease = client.hold();
        assert!(client.runs_on(&lease, "WORK").error.is_none());
        assert_eq!(client.has_little_unsent(&lease), bounded, "{tells} {query}");
        client.give_back(lease);
        client.close();
    }
}

/// A question changes nothing: it is put again, names the transaction asked about when it stays without an answer, and
/// loses no write.
fn a_question_whose_answer_is_lost_is_put_again<C: Client>() {
    let asked: Uuid = "0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13".parse().unwrap();
    let committed = json!(["schema of an outcome", "committed", "end of rows"]);
    for (answers, times) in [(json!([["(close)"], ["Transient/BUSY"], committed]), 3), (json!(["(close)"]), 0)] {
        let play = started_with_short_times(&json!({
            "url": "tcp://app:secret@{a}/shop",
            "asksItself": true,
            "servers": {
                "a": {"tells": writes(), "answers": {"WORK": ["position 7, current", "done"], "SHOW": answers}},
                "b": {"tells": only_reads()}
            }
        }));
        let client = C::open(play.config());
        assert!(client.execute(Statement::new("WORK"), None).error.is_none());
        let began = Instant::now();
        let answer = client.outcome_of(asked, None);
        assert!(began.elapsed() < Duration::from_secs(30), "{:?}", began.elapsed());
        let questions = |play: &Play| play.received("a").iter().filter(|word| *word == "SHOW").count();
        if times > 0 {
            assert!(matches!(answer, Ok(TransactionOutcome::Committed(_))), "{answer:?}");
            assert_eq!(questions(&play), times);
        } else {
            let error = answer.expect_err("nobody answered");
            let Error::TransactionOutcomeUnknown(unknown) = &error else {
                panic!("{error:?}");
            };
            assert_eq!(unknown.transaction_id(), asked);
            assert!(questions(&play) > 1);
        }
        assert!(client.query(stale("ROWS"), Duration::ZERO).error.is_none());
        client.close();
        assert_eq!(play.declared("b").last(), Some(&Some((5000, 7))), "the question counted as a lost write");
    }
}

fn a_streamed_write_whose_answer_is_lost_has_an_unknown_outcome<C: Client>() {
    for (answer, rows) in [(json!(["(close)"]), 0), (json!(["schema", "row", "(close)"]), 1)] {
        let play = started(&json!({
            "url": "tcp://app:secret@{a}/shop",
            "servers": {"a": {"tells": writes(), "answers": {"WORK": answer}}}
        }));
        let client = C::open(play.config());
        let given = client.query(Statement::new("WORK"), Duration::ZERO);
        assert_eq!((outcome(given.error.as_ref()).as_str(), given.rows), ("unknown", rows));
        client.close();
        assert_eq!(play.received("a"), ["WORK"]);
    }
}

fn a_batch_is_sent_again_until_its_commit_is_written<C: Client>() {
    let cases = [
        (json!({"INSERT": [["(close)"], ["done"]]}), "success", 2),
        (json!({"INSERT": [["Transient/BUSY, nothing in doubt"], ["done"]]}), "success", 2),
        (json!({"COMMIT": ["(close)"]}), "unknown", 1),
    ];
    for (answers, want, times) in cases {
        let play = started(&json!({
            "url": "tcp://app:secret@{a}/shop",
            "servers": {"a": {"tells": writes(), "answers": answers}}
        }));
        let client = C::open(play.config());
        let given = client.batch(&["INSERT"]);
        assert_eq!(outcome(given.err().as_ref()), want, "{answers}");
        client.close();
        assert_eq!(play.received("a").iter().filter(|word| *word == "INSERT").count(), times, "{answers}");
    }
}

/// Whether it is the failure of the connection under a `COMMIT` of a batch that names no transaction.
fn is_in_doubt(error: &Error) -> bool {
    let text = error.to_string();
    matches!(error, Error::Connection(_))
        && text.contains("outcome of the commit is unknown")
        && text.contains("apply it twice")
}

/// A `COMMIT` among the statements of a batch may have taken effect, so what follows it is no reason to send it again. It is
/// one behind white space and comments too, in any case.
fn a_batch_that_commits_itself_is_not_sent_again<C: Client>() {
    let committed = json!(["position 7, current", "done, no transaction"]);
    let cases = [
        (committed.clone(), json!(["(close)"]), 7, false),
        (committed, json!(["Transient/BUSY, nothing in doubt"]), 7, false),
        // Nobody knows whether this one took effect. No transaction is named, since the one it ended says nothing of the rest.
        (json!(["(close)"]), json!(["done"]), -1, true),
    ];
    let written = ["COMMIT", "\r\n\t/*one/*in*/another*/--line\ncommit"];
    for (commit, (first, then, position, doubt)) in
        written.iter().flat_map(|commit| cases.iter().map(move |case| (*commit, case)))
    {
        let position = *position;
        let answers = json!({commit: first, "UPDATE": then});
        let play = started(&json!({
            "url": "tcp://app:secret@{a}/shop",
            "servers": {"a": {"tells": writes(), "answers": answers}, "b": {"tells": only_reads()}}
        }));
        let client = C::open(play.config());
        let error = client.batch(&["INSERT", commit, "BEGIN", "UPDATE"]).expect_err("it failed");
        assert_eq!(is_in_doubt(&error), *doubt, "{answers}: {error:?}");
        assert_eq!(matches!(error, Error::Batch(_)), !doubt, "{answers}: {error:?}");
        assert!(client.query(stale("ROWS"), Duration::ZERO).error.is_none());
        client.close();
        assert_eq!(play.received("a").iter().filter(|word| *word == "INSERT").count(), 1, "{answers}");
        let age = if position == 7 { 5000 } else { 0 };
        assert_eq!(play.declared("b"), [Some((age, position))], "{answers}");
    }
}

/// A batch, the server's answers to its statements, and what the next read may be sent with.
type FailedBatch<'a> = (&'a [&'a str], Json, &'a [(u32, i64)]);

/// Runs each batch on the pool and on a lease and reads from another server after it.
fn read_after_each<C: Client>(batches: &[FailedBatch<'_>], on: &[bool], cancel: Option<Duration>) {
    for ((batch, answers, want), lease) in batches.iter().flat_map(|batch| on.iter().map(move |on| (batch, *on))) {
        let play = started(&json!({
            "url": "tcp://app:secret@{a}/shop",
            "times": if cancel.is_some() { json!({"graceMs": 300}) } else { json!({}) },
            "servers": {"a": {"tells": writes(), "answers": answers}, "b": {"tells": only_reads()}}
        }));
        let client = C::open(play.config());
        let what = format!("{batch:?} {answers}, on a lease: {lease}");
        let statements = batch.iter().map(|text| Statement::new(*text)).collect();
        assert!(client.batch_on(lease, statements, cancel).is_err(), "{what}");
        assert!(client.query(stale("ROWS"), Duration::ZERO).error.is_none());
        client.close();
        let read = play.declared("b");
        assert!(matches!(read[..], [Some(read)] if want.contains(&read)), "{what}: {read:?} {}", play.seen());
        assert!(play.received("a").iter().filter(|word| *word == batch[0]).count() < 2, "{what}");
    }
}

/// The next read names the position an answer told, asks for current data, or is as old as it asks to be.
const KNOWN: &[(u32, i64)] = &[(5000, 7)];
const UNKNOWN: &[(u32, i64)] = &[(0, -1)];
const NOTHING: &[(u32, i64)] = &[(5000, -1)];

/// A batch fails behind a `COMMIT` or a `ROLLBACK` of its own, or behind a statement that commits beside its transaction, so a
/// part of it may be saved, whoever ran it.
fn what_a_failed_batch_saved_is_never_forgotten<C: Client>() {
    let (told, untold) = (json!(["position 7, current", "done, no transaction"]), json!(["done, no transaction"]));
    let (told_inside, inside) = (json!(["position 7, current", "done, in the transaction"]), json!(["done"]));
    let (lost, refused) = (json!(["(close)"]), json!(["User/INVALID_STATEMENT, nothing in doubt"]));
    let (busy, in_doubt) = (json!(["Transient/BUSY, nothing in doubt"]), json!(["Transient/BUSY, in doubt"]));
    let (behind_commit, next) = (["INSERT", "COMMIT", "UPDATE"], ["INSERT", "COMMIT", "BEGIN", "UPDATE"]);
    let (behind_rollback, behind_grant) = (["ROLLBACK", "INSERT", "UPDATE"], ["INSERT", "GRANT", "UPDATE"]);
    let batches: &[FailedBatch<'_>] = &[
        // The UPDATE commits by itself.
        (&behind_commit, json!({"COMMIT": told, "UPDATE": refused}), KNOWN),
        (&behind_commit, json!({"COMMIT": told, "UPDATE": busy}), KNOWN),
        (&behind_commit, json!({"COMMIT": told, "UPDATE": lost}), UNKNOWN),
        (&behind_commit, json!({"COMMIT": told, "UPDATE": in_doubt}), UNKNOWN),
        (&behind_commit, json!({"COMMIT": untold, "UPDATE": refused}), UNKNOWN),
        (&behind_commit, json!({"COMMIT": lost, "UPDATE": untold}), UNKNOWN),
        (&behind_commit, json!({"COMMIT": in_doubt, "UPDATE": untold}), UNKNOWN),
        // What stands before the COMMIT is refused, so nothing behind it is written.
        (&behind_commit, json!({"INSERT": refused, "COMMIT": untold, "UPDATE": untold}), NOTHING),
        // The UPDATE runs in a transaction of its own, which the end of the session takes back.
        (&next, json!({"COMMIT": told, "UPDATE": refused}), KNOWN),
        (&next, json!({"COMMIT": told, "UPDATE": lost}), KNOWN),
        // The last COMMIT is the client's.
        (&next, json!({"COMMIT": [told, refused], "UPDATE": inside}), KNOWN),
        (&next, json!({"COMMIT": [told, lost], "UPDATE": inside}), UNKNOWN),
        (&behind_rollback, json!({"INSERT": told, "UPDATE": refused}), KNOWN),
        (&behind_rollback, json!({"INSERT": told, "UPDATE": lost}), UNKNOWN),
        (&behind_rollback, json!({"INSERT": told, "UPDATE": in_doubt}), UNKNOWN),
        (&behind_rollback, json!({"INSERT": untold, "UPDATE": refused}), UNKNOWN),
        (&behind_rollback, json!({"INSERT": lost, "UPDATE": untold}), UNKNOWN),
        (&behind_rollback, json!({"INSERT": in_doubt, "UPDATE": untold}), UNKNOWN),
        // Outside a transaction too.
        (&behind_rollback, json!({"INSERT": refused, "UPDATE": untold}), NOTHING),
        (&behind_grant, json!({"GRANT": told_inside, "UPDATE": refused}), KNOWN),
        (&behind_grant, json!({"GRANT": told_inside, "UPDATE": lost}), KNOWN),
        (&behind_grant, json!({"GRANT": inside, "UPDATE": refused}), UNKNOWN),
        (&behind_grant, json!({"GRANT": inside, "UPDATE": lost}), UNKNOWN),
        (&behind_grant, json!({"GRANT": lost, "UPDATE": inside}), UNKNOWN),
        (&behind_grant, json!({"GRANT": in_doubt, "UPDATE": inside}), UNKNOWN),
        (&["INSERT", "UPDATE"], json!({"UPDATE": refused}), NOTHING),
    ];
    read_after_each::<C>(batches, &[false, true], None);
    // The pool would send this one again.
    read_after_each::<C>(&[(&["INSERT", "UPDATE"], json!({"UPDATE": lost}), NOTHING)], &[true], None);
}

/// The caller gives up on a batch while a statement of it is not answered.
fn what_a_batch_given_up_may_save_is_never_forgotten<C: Client>() {
    let told = json!(["position 7, current", "done, no transaction"]);
    let batches: &[FailedBatch<'_>] = &[
        (&["INSERT", "COMMIT", "UPDATE"], json!({"COMMIT": [], "UPDATE": []}), UNKNOWN),
        (&["INSERT", "COMMIT", "UPDATE"], json!({"COMMIT": told, "UPDATE": []}), UNKNOWN),
        (&["INSERT", "COMMIT", "BEGIN", "UPDATE"], json!({"COMMIT": told, "UPDATE": []}), KNOWN),
        (&["ROLLBACK", "INSERT"], json!({"INSERT": []}), UNKNOWN),
        (&["INSERT", "GRANT"], json!({"GRANT": []}), UNKNOWN),
        (&["INSERT", "UPDATE"], json!({"UPDATE": []}), NOTHING),
    ];
    read_after_each::<C>(batches, &[false, true], Some(Duration::from_millis(300)));
}

/// The caller stopped the work with the statement's timeout, whatever comes of the statement then, so only the caller starts it
/// again.
fn a_batch_whose_time_ran_out_is_not_sent_again<C: Client>() {
    let late = |answer: &str| json!([{"waitMs": 400}, answer]);
    let ends = [json!([]), late("(close)"), late("Transient/BUSY, nothing in doubt"), late("SessionTerminated")];
    for end in ends {
        let play = started(&json!({
            "url": "tcp://app:secret@{a}/shop",
            "times": {"graceMs": 1000},
            "servers": {"a": {"tells": writes(), "answers": {"INSERT": [end, ["done"]]}}}
        }));
        let client = C::open(play.config());
        let statement = Statement::new("INSERT").with_timeout(Duration::from_millis(200));
        assert!(client.batch_on(false, vec![statement], None).is_err(), "{end}: {}", play.seen());
        client.close();
        assert_eq!(play.received("a"), ["BEGIN", "INSERT"], "{end}");
    }
}

/// The rows of a query end early for its timeout, which aborts nothing, so a `COMMIT` behind it would commit what stands before.
fn a_commit_behind_a_query_given_up_is_never_written<C: Client>() {
    let play = started(&json!({
        "url": "tcp://app:secret@{a}/shop",
        "times": {"graceMs": 1000},
        "servers": {"a": {"tells": writes(), "answers": {"ROWS": ["schema", {"waitMs": 400}, "end of rows"], "COMMIT": []}}}
    }));
    let client = C::open(play.config());
    let query = Statement::new("ROWS").with_timeout(Duration::from_millis(200));
    let error = client.batch_on(false, vec![query, Statement::new("COMMIT")], None).expect_err("it was given up");
    client.close();
    let Error::Batch(batch) = &error else { panic!("{error:?}: {}", play.seen()) };
    assert!(
        matches!(batch.error(), Error::Cancelled(_)) && batch.step() == crate::BatchStep::Statement(0),
        "{error:?}"
    );
    // The end of the rows reported no transaction, so there is none to roll back.
    assert_eq!(play.received("a"), ["BEGIN", "ROWS"]);
}

/// The read has its connection already, so it is sent within the same millisecond as the client learned of the loss.
fn a_current_answer_right_after_a_lost_write_ends_the_doubt<C: Client>() {
    let answers = json!({"ROWS": ["schema", "row", "position 9, current", "end of rows"]});
    let play = started(&json!({
        "url": "tcp://app:secret@{a}/shop",
        "servers": {
            "a": {"tells": writes(), "answers": {"WORK": ["(close)"]}},
            "b": {"tells": only_reads(), "answers": answers}
        }
    }));
    let client = C::open(play.config());
    let read = || assert!(client.query(stale("ROWS"), Duration::ZERO).error.is_none());
    read();
    for _ in 0..10 {
        assert_eq!(outcome(client.execute(Statement::new("WORK"), None).error.as_ref()), "unknown");
        read();
        read();
    }
    client.close();
    let mut want = vec![Some((5000, -1))];
    want.extend([Some((0, -1)), Some((5000, 9))].repeat(10));
    assert_eq!(play.declared("b"), want);
}

/// Carries connections to one server after another, and no more bytes a second than it may.
struct Relay {
    port: u16,
    target: Arc<AtomicU16>,
    rate: Arc<AtomicU64>,
}

impl Relay {
    fn new(target: u16) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        socket2::SockRef::from(&listener).set_recv_buffer_size(64 * 1024).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (target, rate) = (Arc::new(AtomicU16::new(target)), Arc::new(AtomicU64::new(u64::MAX)));
        let (to, most) = (Arc::clone(&target), Arc::clone(&rate));
        std::thread::spawn(move || {
            for client in listener.incoming() {
                let (client, most) = (client.unwrap(), Arc::clone(&most));
                let server = TcpStream::connect(("127.0.0.1", to.load(Ordering::SeqCst))).unwrap();
                let (from_server, to_client) = (server.try_clone().unwrap(), client.try_clone().unwrap());
                std::thread::spawn(move || carry(from_server, to_client, None));
                std::thread::spawn(move || carry(client, server, Some(&most)));
            }
        });
        Self { port, target, rate }
    }
}

fn carry(mut from: TcpStream, mut to: TcpStream, rate: Option<&AtomicU64>) {
    let mut buffer = vec![0; 64 * 1024];
    while let Ok(n @ 1..) = from.read(&mut buffer) {
        if to.write_all(&buffer[..n]).is_err() {
            break;
        }
        let most = rate.map_or(u64::MAX, |rate| rate.load(Ordering::SeqCst));
        if most < u64::MAX {
            std::thread::sleep(Duration::from_micros(n as u64 * 1_000_000 / most));
        }
    }
    let _ = (from.shutdown(Shutdown::Both), to.shutdown(Shutdown::Both));
}

fn through(relay: &Relay, play: &Play) -> PoolConfig {
    play.config_for(&format!("tcp://app:secret@127.0.0.1:{}/shop", relay.port))
}

/// A balancer, a floating address or a name with several addresses leads elsewhere from one moment to the next.
fn an_address_that_leads_to_another_server_keeps_no_call_busy<C: Client>() {
    let play = started(&json!({
        "url": "", "servers": {"a": {"tells": writes()}, "b": {"tells": only_reads()}}
    }));
    let relay = Relay::new(play.port("a"));
    let client = C::open(through(&relay, &play));
    assert!(client.execute(Statement::new("WORK"), None).error.is_none());
    assert!(client.query(stale("ROWS"), Duration::ZERO).error.is_none());
    relay.target.store(play.port("b"), Ordering::SeqCst);
    let mut fastest = Duration::MAX;
    for _ in 0..10 {
        let began = Instant::now();
        let (write, read) = (client.execute(Statement::new("WORK"), None), client.query(stale("ROWS"), Duration::ZERO));
        assert_eq!((outcome(write.error.as_ref()), outcome(read.error.as_ref())), ("success".into(), "success".into()));
        fastest = fastest.min(began.elapsed());
    }
    assert!(fastest < Duration::from_secs(1), "{fastest:?}");
    client.close();
    assert_eq!((play.received("a").len(), play.received("b").len()), (11, 11));
}

/// The Ping waits behind the bytes of the statement, so the server can answer it only once they are there.
fn a_statement_that_takes_long_to_send_is_not_cut_off<C: Client>() {
    let play = started(&json!({"url": "", "servers": {"a": {"tells": writes()}}}));
    let relay = Relay::new(play.port("a"));
    let mut config = through(&relay, &play);
    config.timers.silence = Duration::from_secs(1);
    let client = C::open(config);
    assert!(client.execute(Statement::new("WORK"), None).error.is_none());
    relay.rate.store(4 * MIB as u64, Ordering::SeqCst);
    let began = Instant::now();
    let long = Statement::new("WORK").bind("long", &vec![0u8; 12 * MIB]);
    let given = client.execute(long, None);
    let took = began.elapsed();
    assert_eq!(outcome(given.error.as_ref()), "success", "after {took:?}");
    assert!(took > Duration::from_secs(2), "the relay is too fast to show anything: {took:?}");
    client.close();
}

/// Two calls open connections to a server that signs nobody in any more, and a third waits its turn: a connection that
/// comes back is the third's, at once.
fn a_connection_given_back_wakes_a_call_that_waits_to_open_one<C: Client>() {
    let play = started(&json!({
        "url": "tcp://app:secret@{a}/shop", "signsIn": 1, "servers": {"a": {"tells": writes()}}
    }));
    let client = C::open(play.config());
    let held = client.hold();
    std::thread::scope(|scope| {
        let calls: Vec<_> = (0..3)
            .map(|_| {
                let client = &client;
                scope.spawn(move || {
                    let given = client.execute(Statement::new("WORK"), None);
                    (outcome(given.error.as_ref()), Instant::now())
                })
            })
            .collect();
        until("two connections are being opened", || play.sessions("a") == 3);
        std::thread::sleep(Duration::from_millis(50));
        let returned = Instant::now();
        client.give_back(held);
        let ended: Vec<_> = calls.into_iter().map(|call| call.join().unwrap()).collect();
        let soon = |(outcome, at): &&(String, Instant)| {
            outcome == "success" && at.duration_since(returned) < Duration::from_secs(8)
        };
        assert!(ended.iter().any(|call| soon(&call)), "{ended:?}");
    });
    client.close();
}

/// Every call that waits for a place when the pool closes ends at once, with the error for a closed pool.
fn closing_ends_every_call_that_waits_for_a_place<C: Client>() {
    let play = started(&json!({"url": "tcp://app:secret@{a}/shop", "servers": {"a": {"tells": writes()}}}));
    for round in 0..C::ROUNDS {
        let client = C::open(play.config().with_max_connections(1));
        let held = client.hold();
        let (waiting, wrong) = (AtomicUsize::new(0), Mutex::new(Vec::new()));
        let closed = Mutex::new(Instant::now());
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    waiting.fetch_add(1, Ordering::SeqCst);
                    for text in client.many(25) {
                        if text != "refused: the pool is closed" {
                            lock(&wrong).push(text);
                        }
                    }
                });
            }
            until("the calls wait", || waiting.load(Ordering::SeqCst) == 4);
            // Some calls wait already and some only come, another number of them in each round.
            std::thread::sleep(Duration::from_micros(200 * (round % 10)));
            *lock(&closed) = Instant::now();
            client.start_close();
        });
        let took = lock(&closed).elapsed();
        assert!(took < Duration::from_secs(8), "round {round}: {took:?}");
        assert_eq!(*lock(&wrong), Vec::<String>::new(), "round {round}");
        client.give_back(held);
        client.close();
    }
    assert!(play.is_quiet(), "a connection is open after the pool closed");
}

/// Only the end of its time in the queue is the pool's own size; what the servers told since is told.
fn a_call_refused_in_a_full_pool_keeps_its_own_reason<C: Client>() {
    let another = json!({"epoch": 7, "flags": ["writes", "reads", "staleReads", "outcomes"], "group": 2});
    for (tells, want) in [(only_reads(), "exhausted"), (another, "SERVERS_NOT_ONE_GROUP")] {
        let play = started(&json!({
            "url": "tcp://app:secret@{a},{b}/shop",
            "servers": {"a": {"tells": writes()}, "b": {"tells": tells, "watchAfterMs": 300}}
        }));
        let client = C::open(play.config().with_max_connections(1));
        let held = client.hold();
        let began = Instant::now();
        let error = client.execute(Statement::new("WORK"), None).error.expect("the only connection is leased");
        let text = if matches!(error, Error::PoolExhausted(_)) { "exhausted".into() } else { outcome(Some(&error)) };
        assert_eq!(text, want, "after {:?}: {}", began.elapsed(), play.seen());
        client.give_back(held);
        client.close();
    }
}

/// Also in a pool whose queries go to the server that takes writes.
fn a_lease_for_reading_goes_where_it_is_told<C: Client>() {
    let play = started(&json!({
        "url": "tcp://app:secret@{a}/shop", "servers": {"a": {"tells": writes()}, "b": {"tells": only_reads()}}
    }));
    let client = C::open(play.config());
    client.on_a_read_lease(Reads::ReadOnly, "ROWS");
    client.on_a_read_lease(Reads::Writable, "ROWS");
    client.close();
    assert_eq!((play.declared("b"), play.declared("a")), (vec![Some((0, -1))], vec![None]));
}

fn a_callback_that_panics_is_called_again<C: Client>() {
    let play = started(&json!({
        "url": "tcp://app:secret@{a}/shop", "servers": {"a": {"tells": writes()}, "b": {"tells": only_reads()}}
    }));
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let client = C::open(play.config().with_servers_changed(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        panic!("the application's own");
    }));
    assert!(client.execute(Statement::new("WORK"), None).error.is_none());
    until("nobody was told", || calls.load(Ordering::SeqCst) > 0);
    std::thread::sleep(Duration::from_millis(100));
    let before = calls.load(Ordering::SeqCst);
    play.change(&json!({"b": {"epoch": 8, "flags": ["writes", "reads"]}, "a": {"epoch": 8, "flags": ["reads"], "writable": "b"}}));
    until("nobody was told again", || calls.load(Ordering::SeqCst) > before);
    assert!(client.execute(Statement::new("WORK"), None).error.is_none());
    client.close();
}

/// A panic in the work behind the pool ends one round of it, and never silences the watches.
fn the_timers_go_on_after_a_panic<C: Client>() {
    let play =
        started_with_short_times(&json!({"url": "tcp://app:secret@{a}/shop", "servers": {"a": {"tells": writes()}}}));
    let client = C::open(play.config());
    assert!(client.execute(Statement::new("WORK"), None).error.is_none());
    let pings = || play.seen().matches("0x70").count();
    for _ in 0..3 {
        client.trip();
        until("the timers did not run", || !client.is_tripped());
        let before = pings();
        until("the watch asks its server no more", || pings() > before + 1);
    }
    client.close();
    assert!(play.is_quiet());
}

fn no_text_shows_the_password<C: Client>() {
    let no_writer = json!({"epoch": 7, "flags": ["reads", "staleReads"]});
    let cases = [
        ("NO_WRITABLE_SERVER", json!({"a": {"tells": no_writer}})),
        ("SERVERS_NOT_ONE_GROUP", json!({"a": {"tells": writes()}, "b": {"watchAfterMs": 300}})),
        (
            "User/AUTHENTICATION_FAILED",
            json!({"a": {"tells": writes(), "refuses": {"session": "User/AUTHENTICATION_FAILED", "watch": "User/AUTHENTICATION_FAILED"}}}),
        ),
    ];
    for (want, servers) in cases {
        let both =
            if servers.get("b").is_some() { "tcp://app:secret@{a},{b}/shop" } else { "tcp://app:secret@{a}/shop" };
        let play = started_with_short_times(&json!({"url": both, "servers": servers}));
        let config = play.config();
        let mut texts = format!("{config:?}");
        let client = C::open(config);
        // A server that takes writes gets its calls until the other address told of no group.
        let error = OnceLock::new();
        until(want, || client.execute(Statement::new("WORK"), None).error.is_some_and(|told| error.set(told).is_ok()));
        let error = error.into_inner().unwrap();
        assert_eq!(outcome(Some(&error)), want, "{error}");
        texts = [texts, format!("{error} {error:?}"), client.shown()].join(" ");
        client.close();
        assert!(!texts.contains("secret"), "{texts}");
        assert!(texts.contains("127.0.0.1"), "{texts}");
    }
}

/// A transaction function committed its work itself, so what it sends next commits alone.
fn a_write_behind_a_commit_of_the_functions_own_is_never_forgotten<C: Client>() {
    let play = started(&json!({
        "url": "tcp://app:secret@{a}/shop",
        "servers": {
            "a": {"tells": writes(), "answers": {"COMMIT": ["position 7, current", "done, no transaction"]}},
            "b": {"tells": only_reads()}
        }
    }));
    let client = C::open(play.config());
    client.transaction(&["COMMIT".into()], None);
    assert!(client.query(stale("ROWS"), Duration::ZERO).error.is_none());
    client.transaction(&["COMMIT".into(), "WORK".into()], None);
    assert!(client.query(stale("ROWS"), Duration::ZERO).error.is_none());
    client.close();
    assert_eq!(play.declared("b"), [Some((5000, 7)), Some((0, -1))]);
}

/// A write sent before the `BEGIN` in front of it is answered commits alone where the server refuses that `BEGIN`.
fn a_write_behind_a_begin_the_server_refuses_is_never_forgotten<C: Client>() {
    for asks in [false, true] {
        let play = started(&json!({
            "url": "tcp://app:secret@{a}/shop",
            "servers": {
                "a": {"tells": writes(), "answers": {
                    "BEGIN": [{"waitMs": 300}, "Transient/BUSY, nothing in doubt"],
                    "UPDATE": ["(close)"]
                }},
                "b": {"tells": only_reads()}
            }
        }));
        let mut config = play.config();
        config.config = config.config.clone().with_unknown_commit_outcomes(asks);
        let client = C::open(config);
        let lease = client.hold();
        std::thread::scope(|scope| {
            let begin = scope.spawn(|| client.runs_on(&lease, "BEGIN"));
            until("the BEGIN is on its way", || play.received("a") == ["BEGIN"]);
            assert!(client.runs_on(&lease, "UPDATE").error.is_some());
            assert!(begin.join().unwrap().error.is_some());
        });
        client.give_back(lease);
        assert!(client.query(stale("ROWS"), Duration::ZERO).error.is_none());
        client.close();
        assert_eq!(play.received("a"), ["BEGIN", "UPDATE"]);
        assert_eq!(play.declared("b"), [Some((0, -1))], "it asks for outcomes: {asks}, {}", play.seen());
    }
}

fn rows_of_a_write_dropped_early_are_never_forgotten<C: Client>() {
    let play = started(&json!({
        "url": "tcp://app:secret@{a}/shop",
        "servers": {
            "a": {"tells": writes(), "answers": {"WORK": ["schema", "row", {"waitMs": 200}, "end of rows"]}},
            "b": {"tells": only_reads()}
        }
    }));
    let client = C::open(play.config());
    assert_eq!(client.leave_after(Statement::new("WORK"), 1).rows, 1);
    assert!(client.query(stale("ROWS"), Duration::ZERO).error.is_none());
    client.close();
    assert_eq!(play.declared("b"), [Some((0, -1))]);
}

/// A server may accept a session and end it at once. The calls that wait for one that lives do not storm it: a session that
/// ended has the server checked, which keeps its gap, and calls that find each connection ended pause ever longer.
fn a_server_that_ends_each_session_is_not_stormed<C: Client>() {
    for ends in ["with a notice", "without one"] {
        let play = started_with_short_times(&json!({
            "url": "tcp://app:secret@{a}/shop", "servers": {"a": {"tells": writes(), "endsSessions": ends}}
        }));
        let config = play.config();
        let gap = Duration::from_millis(config.timers.rules.check_gap);
        let client = C::open(config);
        let began = Instant::now();
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| assert!(client.execute(Statement::new("WORK"), None).error.is_some()));
            }
        });
        let (took, sessions) = (began.elapsed(), play.sessions("a"));
        client.close();
        assert!(took < Duration::from_secs(30), "{took:?}");
        // Two connections at most are opened to a server at once.
        let most = 40 + 2 * usize::try_from(took.as_millis() / gap.as_millis()).unwrap();
        assert!(sessions <= most, "{ends}: {sessions} sessions in {took:?}");
    }
}

/// Only what waits in front of the Ping shows that the connection lives, and not what the application sends after it.
fn a_server_that_answers_nothing_is_found_out_while_more_is_sent<C: Client>() {
    let play = started_with_short_times(&json!({
        "url": "tcp://app:secret@{a}/shop",
        "servers": {"a": {"tells": writes(), "answers": {"WORK": ["(deaf)"], "MORE": []}}}
    }));
    let client = C::open(play.config());
    let lease = client.hold();
    let ended = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        let work = scope.spawn(|| {
            let began = Instant::now();
            let given = client.runs_on(&lease, "WORK");
            ended.store(1, Ordering::SeqCst);
            (outcome(given.error.as_ref()), began.elapsed())
        });
        until("the statement is there", || play.received("a").len() == 1);
        for _ in 0..1000 {
            if ended.load(Ordering::SeqCst) > 0 {
                break;
            }
            scope.spawn(|| client.runs_on(&lease, "MORE"));
            std::thread::sleep(Duration::from_millis(40));
        }
        let (outcome, took) = work.join().unwrap();
        assert_eq!(outcome, "unknown");
        assert!(took < Duration::from_secs(20), "{took:?}");
    });
    client.give_back(lease);
    client.close();
}

/// The bytes of a statement stop on their way, so its Ping never leaves.
fn a_server_that_takes_no_byte_is_found_out<C: Client>() {
    let play = started_with_short_times(&json!({"url": "", "servers": {"a": {"tells": writes()}}}));
    let relay = Relay::new(play.port("a"));
    let client = C::open(through(&relay, &play));
    assert!(client.execute(Statement::new("WORK"), None).error.is_none());
    relay.rate.store(1, Ordering::SeqCst);
    let began = Instant::now();
    let given = client.execute(Statement::new("WORK").bind("long", &vec![0u8; 12 * MIB]), None);
    let took = began.elapsed();
    assert_eq!(outcome(given.error.as_ref()), "unknown", "after {took:?}");
    assert!(took < Duration::from_secs(30), "{took:?}");
    client.close();
}

/// A call that rests before its next attempt does not outlive its pool, and says that the pool closed.
fn a_pause_ends_with_the_pool<C: Client>() {
    let play = started_with_short_times(&json!({
        "url": "tcp://app:secret@{a}/shop",
        "servers": {"a": {"tells": writes(), "answers": {"WORK": ["Transient/BUSY, nothing in doubt"]}}}
    }));
    let mut config = play.config();
    (config.timers.rules.pause_first, config.timers.rules.pause_most) = (60_000, 60_000);
    let client = C::open(config);
    let closed = Mutex::new(Instant::now());
    std::thread::scope(|scope| {
        let calls = scope.spawn(|| client.many(25));
        until("the calls ran once", || play.received("a").len() >= 25);
        std::thread::sleep(Duration::from_millis(100));
        *lock(&closed) = Instant::now();
        client.start_close();
        assert_eq!(calls.join().unwrap(), vec!["refused: the pool is closed"; 25]);
    });
    let took = lock(&closed).elapsed();
    assert!(took < Duration::from_secs(30), "{took:?}");
    client.close();
}

/// The pool closes while an attempt runs that would be followed by another.
fn a_function_whose_pool_closes_says_so<C: Client>() {
    let busy = json!([{"waitMs": 200}, "Transient/BUSY, nothing in doubt"]);
    let play = started(&json!({
        "url": "tcp://app:secret@{a}/shop", "servers": {"a": {"tells": writes(), "answers": {"WORK": busy}}}
    }));
    let client = C::open(play.config());
    std::thread::scope(|scope| {
        let call = scope.spawn(|| client.transaction(&["WORK".into()], None));
        until("the function runs", || play.received("a").iter().any(|word| word == "WORK"));
        client.start_close();
        let given = call.join().unwrap();
        assert_eq!((given.runs, outcome(given.error.as_ref()).as_str()), (1, "refused: the pool is closed"));
    });
    client.close();
}

/// The pool ends the opening of a call as its server becomes `Suspect`, and the server is `Up` again before the call goes on
/// (`server-groups.md#events`). Whatever came of the opening, the call takes no notice of it: it opens another connection to
/// the same server, and nobody is held to have failed.
fn an_opening_the_pool_ends_is_no_failure<C: Client>() {
    for first in [Some(NO_ANSWER), Some("User/AUTHENTICATION_FAILED"), Some("Transient/BUSY"), None] {
        let play = started(&json!({
            "url": "tcp://app:secret@{a}/shop",
            "servers": {"a": {"tells": writes(), "refuses": {"session": [null, first, null]}}}
        }));
        let client = C::open(play.config());
        // The client watches the server from then on, and the next call needs a connection of its own.
        let held = client.hold();
        until("the first watch", || play.watches("a") == 1 && client.writable().is_some());
        let ends = Arc::clone(&play);
        client.when_opening_is_over(Box::new(move |all_up| {
            if first != Some(NO_ANSWER) {
                ends.end_connections("a");
            }
            until("the server is up again", || ends.watches("a") > 1 && all_up());
        }));
        let given = std::thread::scope(|scope| {
            let call = scope.spawn(|| client.execute(Statement::new("WORK"), None));
            if first == Some(NO_ANSWER) {
                until("the call opens a connection", || play.sessions("a") == 2);
                play.end_connections("a");
            }
            call.join().unwrap()
        });
        assert_eq!(outcome(given.error.as_ref()), "success", "{first:?}: {:?}", given.error);
        assert_eq!((play.sessions("a"), play.received("a")), (3, vec!["WORK".to_owned()]), "{first:?}");
        client.give_back(held);
        client.close();
        assert!(play.is_quiet(), "{first:?}: a connection is open after the pool closed");
    }
}

/// The settling time alone bounds the questions about a `COMMIT`, also while an answer is on its way or when that answer is
/// an error (`server-groups.md#a-lost-commit`).
fn a_question_ends_with_its_time<C: Client>() {
    let asked: Uuid = "0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13".parse().unwrap();
    for answer in [json!([]), json!(["Transient/BUSY, nothing in doubt"]), json!([{"waitMs": 10000}, "running"])] {
        let play = started_with_short_times(&json!({
            "url": "tcp://app:secret@{a}/shop",
            "asksItself": true,
            "servers": {"a": {"tells": writes(), "answers": {"COMMIT": ["(close)"], "SHOW": answer}}}
        }));
        let client = C::open(play.config());
        let (settle, late) = (Duration::from_secs(3), Duration::from_secs(8));
        let began = Instant::now();
        let given = client.transaction(&["WORK".to_owned()], None);
        let took = began.elapsed();
        assert!(names(given.error.as_ref().unwrap(), Some(asked), false), "{answer}: {:?}", given.error);
        assert_eq!(given.runs, 1);
        assert!(took + Duration::from_secs(1) > settle, "{answer}: it gave up after {took:?}");
        let began = Instant::now();
        let error = client.outcome_of(asked, None).expect_err("nobody answered");
        let again = began.elapsed();
        assert!(names(&error, Some(asked), false), "{answer}: {error:?}");
        assert!(again + Duration::from_secs(1) > settle, "{answer}: it gave up after {again:?}");
        if answer.to_string().contains("10000") {
            assert!(took < late && again < late, "it waited for the answer: {took:?}, {again:?}");
        }
        client.close();
    }
}

/// When its `ROLLBACK` is answered with an error, the session may hold the transaction still, so nothing runs again.
fn a_batch_that_may_still_be_open_is_not_sent_again<C: Client>() {
    let refused = json!(["User/INVALID_STATEMENT, nothing in doubt"]);
    for (rollback, times) in [(json!(["(close)"]), 2), (refused, 1)] {
        let play = started(&json!({
            "url": "tcp://app:secret@{a}/shop",
            "servers": {"a": {
                "tells": writes(),
                "answers": {"INSERT": [[BUSY_INSIDE], ["done"]], "ROLLBACK": rollback}
            }}
        }));
        let client = C::open(play.config());
        let ran = client.batch(&["INSERT"]);
        client.close();
        assert_eq!(play.received("a").iter().filter(|word| *word == "INSERT").count(), times, "{rollback}");
        if times == 2 {
            assert!(ran.is_ok(), "{ran:?}");
            continue;
        }
        let Err(Error::Batch(batch)) = ran else {
            panic!("the batch stopped at its statement: {ran:?}");
        };
        assert_eq!(batch.error().code(), Some("BUSY"));
        assert_eq!(batch.rollback().and_then(Error::code), Some("INVALID_STATEMENT"));
    }
}

/// The failure of the last attempt can be reached from the error that says that no server fits.
fn a_call_that_finds_no_server_names_what_ended_its_attempt<C: Client>() {
    let refuses = json!([{"push": {"epoch": 8, "flags": ["reads"]}}, "Transient/BUSY, nothing in doubt"]);
    let play = started_with_short_times(&json!({
        "url": "tcp://app:secret@{a}/shop",
        "servers": {"a": {"tells": writes(), "answers": {"WORK": refuses}}}
    }));
    let client = C::open(play.config());
    let error = client.execute(Statement::new("WORK"), None).error.expect("no server takes writes");
    let cause = std::error::Error::source(&error).and_then(|cause| cause.downcast_ref::<Error>());
    assert_eq!((outcome(Some(&error)).as_str(), outcome(cause).as_str()), ("NO_WRITABLE_SERVER", "Transient/BUSY"));
    client.close();
}

/// When the time ends while the call waits out a pause, it fails with what its last run returned, in the application's words.
fn a_function_fails_with_the_error_it_made_itself<C: Client>() {
    let play = started_with_short_times(&json!({
        "url": "tcp://app:secret@{a}/shop",
        "servers": {"a": {"tells": writes(), "answers": {"WORK": ["Transient/BUSY, nothing in doubt"]}}}
    }));
    let client = C::open(play.config());
    let Placed(place, error) = client.transaction_telling("WORK", "the kitchen").expect_err("the server refuses it");
    assert_eq!((place, outcome(Some(&error)).as_str()), ("the kitchen", "Transient/BUSY"));
    assert!(play.received("a").iter().filter(|word| *word == "WORK").count() > 1, "it ran once");
    client.close();
}

/// A limit on the whole call ends a statement of the function and the wait for the next attempt, and never a `COMMIT`.
fn a_transaction_function_ends_with_its_time<C: Client>() {
    let cases = [
        // As a statement is that is given up after a time of its own and never answered.
        (json!({"WORK": []}), "connection"),
        (json!({"WORK": ["Transient/BUSY, nothing in doubt"]}), "cancelled"),
        (json!({"COMMIT": [{"waitMs": 2_500}, "done, no transaction"]}), "success"),
    ];
    for (answers, want) in cases {
        let play = started(&json!({
            "url": "tcp://app:secret@{a}/shop", "servers": {"a": {"tells": writes(), "answers": answers}}
        }));
        let client = C::open(play.config());
        let options = TransactionOptions::default().with_timeout(Duration::from_millis(1_500));
        let began = Instant::now();
        let given = client.transaction_with(options, &["WORK".to_owned()], None);
        let took = began.elapsed();
        assert_eq!(outcome(given.error.as_ref()), want, "{answers}");
        assert!(given.runs >= 1 && took > Duration::from_millis(1_400), "{answers}: {} runs in {took:?}", given.runs);
        client.close();
    }
}

/// The time ends in the pause after a run that failed: the caller is told that, and not of the failure, and nothing more is
/// sent. A server alone, whose connection the next run would keep, and one of a group.
fn a_time_that_ends_between_two_runs_begins_no_other<C: Client>() {
    for (server, answer) in
        [(json!({}), "Transient/BUSY"), (json!({"tells": writes()}), "Conflict/WRITE_CONFLICT, nothing in doubt")]
    {
        let mut server = server;
        server["answers"] = json!({"WORK": [answer]});
        let play = started(&json!({"url": "tcp://app:secret@{a}/shop", "servers": {"a": server}}));
        let client = C::open(play.config());
        let minute = Duration::from_secs(60);
        let pauses = RetryPolicy::default().with_initial_delay(minute).with_max_delay(minute);
        let options = TransactionOptions::default().with_retry(pauses).with_timeout(Duration::from_millis(1_500));
        let given = client.transaction_with(options, &["WORK".to_owned()], None);
        assert_eq!(outcome(given.error.as_ref()), "cancelled", "{answer}");
        client.close();
        assert_eq!(play.received("a"), ["BEGIN", "WORK"].repeat(given.runs), "{answer}");
    }
}

/// What a long statement still needs to reach the server before a takeover is no silence of that server, whatever it says
/// meanwhile: the Ping that asks for a sign of life within the short time waits behind the statement.
fn a_long_write_goes_through_though_another_server_took_over<C: Client>() {
    let play = started(&json!({
        "url": "tcp://app:secret@{a}/shop",
        "times": {"shortPongMs": 1000},
        "servers": {"a": {"tells": writes(), "readsBytesPerSecond": 2 * MIB}, "b": {"tells": only_reads()}}
    }));
    let client = C::open(play.config());
    assert!(client.query(stale("ROWS"), Duration::ZERO).error.is_none());
    let began = Instant::now();
    let given = std::thread::scope(|scope| {
        let long = Statement::new("WORK").bind("long", &vec![0u8; 8 * MIB]);
        let call = scope.spawn(|| client.execute(long, None));
        until("the call opens a connection", || play.sessions("a") == 1);
        std::thread::sleep(Duration::from_millis(500));
        play.change(&json!({"b": {"epoch": 8, "flags": ["writes", "reads", "staleReads"]}}));
        until("the client follows the next server", || client.writable().as_deref() == Some("b"));
        std::thread::sleep(Duration::from_millis(200));
        play.change(&json!({"a": {"epoch": 8, "flags": ["reads", "staleReads"], "writable": "b"}}));
        call.join().unwrap()
    });
    let took = began.elapsed();
    assert_eq!(outcome(given.error.as_ref()), "success", "after {took:?}: {}", play.seen());
    assert!(took > Duration::from_secs(3), "the server reads too fast to show anything: {took:?}");
    client.close();
    assert_eq!(play.received("a"), ["WORK"]);
}

/// The client runs in a process of its own, which stands still for half a second in the last step of the silence it counts.
/// The answer comes meanwhile, before the time is over, so it waits in the socket when the process goes on.
#[cfg(unix)]
fn an_answer_that_comes_while_the_process_stands_still_is_read<C: Client>() {
    const URL: &str = "MNEMIC_STANDS_STILL_AT";
    // The Ping leaves this long after the statement, and its silence is counted from then on.
    let ping = Duration::from_millis(100);
    if let Ok(url) = std::env::var(URL) {
        let mut config = PoolConfig::new(Config::parse(&url).unwrap());
        config.timers.liveness = ping;
        assert_eq!(config.timers.silence, Duration::from_secs(5));
        let client = C::open(config);
        let given = client.execute(Statement::new("WORK"), None);
        assert_eq!(outcome(given.error.as_ref()), "success");
        client.close();
        return;
    }
    let play = started(&json!({
        "url": "",
        "servers": {"a": {"tells": writes(), "answers": {"WORK": ["(deaf)", {"waitMs": 4850}, "done"]}}}
    }));
    let test =
        format!("groups::faults::an_answer_that_comes_while_the_process_stands_still_is_read::in_the_{}_api", C::NAME);
    let process = std::process::Command::new(std::env::current_exe().unwrap())
        .args([&test, "--exact"])
        .env(URL, format!("tcp://app:secret@127.0.0.1:{}/shop", play.port("a")))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    until("the statement is there", || !play.received("a").is_empty());
    std::thread::sleep(ping + Duration::from_millis(4600));
    let script = format!("kill -STOP {0}; sleep 0.5; kill -CONT {0}", process.id());
    assert!(std::process::Command::new("sh").args(["-c", &script]).status().unwrap().success());
    let ran = process.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&ran.stdout);
    assert!(ran.status.success() && said.contains("1 passed"), "{said}{}", String::from_utf8_lossy(&ran.stderr));
}

/// With a number of attempts of 1, a function that ran never runs again, whatever ended it.
fn a_function_that_may_run_once_never_runs_again<C: Client>() {
    for code in ["Transient/BUSY", "Conflict/WRITE_CONFLICT"] {
        let play = started(&json!({
            "url": "tcp://app:secret@{a}/shop",
            "servers": {"a": {"tells": writes(), "answers": {"WORK": [format!("{code}, nothing in doubt")]}}}
        }));
        let client = C::open(play.config());
        let options = TransactionOptions::default().with_retry(RetryPolicy::default().with_max_attempts(1));
        let given = client.transaction_with(options, &["WORK".to_owned()], None);
        assert_eq!((given.runs, outcome(given.error.as_ref()).as_str()), (1, code));
        client.close();
    }
}

/// What a pool told of its calls and its servers.
#[derive(Clone, Default)]
struct Told(Arc<Mutex<Vec<String>>>);

impl Told {
    fn push(&self, what: &str) {
        lock(&self.0).push(what.to_owned());
    }

    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *lock(&self.0))
    }
}

impl Telemetry for Told {
    fn operation(&self, _: &Operation<'_>) -> Box<dyn OperationRecord> {
        Box::new(self.clone())
    }

    fn pool(&self, _: &PoolInfo, _: PoolStatsSource) -> Box<dyn PoolRecord> {
        Box::new(self.clone())
    }
}

impl OperationRecord for Told {
    fn end(self: Box<Self>, _: Option<&Error>) {}
}

impl PoolRecord for Told {
    fn connection_created(&self, _: Duration) {}
    fn lease_waited(&self, _: Duration) {}
    fn lease_used(&self, _: Duration) {}
    fn lease_timed_out(&self) {}
    fn server_waited(&self, waited: Duration, read: bool, found: bool) {
        assert!(found || waited >= Duration::from_secs(2), "none was found after {waited:?}");
        self.push(&format!("{} {}", if read { "read" } else { "write" }, if found { "found" } else { "found none" }));
    }
    fn server_moved(&self) {
        self.push("moved");
    }
    fn writable_changed(&self) {
        self.push("another takes writes");
    }
    fn outcome_unknown(&self) {
        self.push("unknown");
    }
}

/// The measures `mnemic.client.*` (`conventions.md#telemetry`): the wait of each attempt for a server, the moves to another,
/// the takeovers, and the calls of unknown outcome, those among them whose rows broke off after the first was handed out.
fn a_pool_tells_what_its_calls_meet<C: Client>() {
    let takeover = json!([
        {"change": {"b": {"epoch": 8, "flags": ["writes", "reads", "staleReads"]}}},
        {"push": {"epoch": 8, "flags": ["reads", "staleReads"], "writable": "b"}},
        "Transient/BUSY, nothing in doubt"
    ]);
    let play = started(&json!({
        "url": "tcp://app:secret@{a},{b}/shop",
        "servers": {
            "a": {"tells": writes(), "answers": {"WORK": takeover}},
            "b": {"tells": only_reads(), "answers": {
                "WORK": [["done"], ["(close)"]],
                "MORE": ["schema", "row", {"waitMs": 50}, "(close)"],
                "LAST": ["schema", "row", {"waitMs": 50}, "(close)"]
            }}
        }
    }));
    let told = Told::default();
    let mut config = play.config();
    config.config = config.config.with_telemetry(told.clone());
    let client = C::open(config);
    let run = |text: &str| outcome(client.execute(Statement::new(text), None).error.as_ref());
    assert_eq!(run("WORK"), "success");
    let mut first = told.take();
    first.sort();
    assert_eq!(first, ["another takes writes", "moved", "write found", "write found"]);
    assert_eq!(run("WORK"), "unknown");
    assert_eq!(told.take(), ["write found", "unknown"]);
    let read = client.query(stale("ROWS"), Duration::ZERO);
    assert_eq!((outcome(read.error.as_ref()).as_str(), told.take()), ("success", vec!["read found".to_owned()]));
    for text in ["MORE", "LAST"] {
        let given = client.query(Statement::new(text), Duration::ZERO);
        assert_eq!((outcome(given.error.as_ref()).as_str(), given.rows), ("unknown", 1), "{text}");
        assert_eq!(told.take(), ["write found", "unknown"], "{text}");
    }
    play.change(&json!({"b": {"epoch": 8, "flags": ["reads"]}}));
    until("the client knows of no server that takes writes", || client.writable().is_none());
    assert_eq!(run("WORK"), "NO_WRITABLE_SERVER");
    assert_eq!(told.take(), ["write found none"]);
    client.close();
    // With one server in no group there is none to choose.
    let play = started(&json!({
        "url": "tcp://app:secret@{a}/shop",
        "servers": {"a": {"answers": {"WORK": ["done"]}}}
    }));
    let mut config = play.config();
    config.config = config.config.with_telemetry(told.clone());
    let client = C::open(config);
    assert_eq!(outcome(client.execute(Statement::new("WORK"), None).error.as_ref()), "success");
    assert_eq!(told.take(), Vec::<String>::new());
    client.close();
}
