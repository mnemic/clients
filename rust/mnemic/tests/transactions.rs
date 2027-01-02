// SPDX-License-Identifier: Apache-2.0

//! Transactions and batches against the scripted server, through both APIs (`conventions.md#retrying-transactions`,
//! `requests.md#pipelining-and-transactions`): a transaction function commits, runs again by the class of its first
//! failed statement, first by the order the statements were sent, so a query's rows that fail before a later statement
//! decide however late the work reads them or whether it reads them at all, and an error a dropped query is answered
//! with decides in place of its cancellation, and without one by the class of the work's own failure, never after a
//! written and unanswered
//! `COMMIT`, rolls back on the work's failure only while the session holds the transaction, reports a retryable error
//! after which the session ended, since a connection has no other to run it on, and stops when a `ROLLBACK` is
//! answered with an error, a `COMMIT` that never ran included, but not when one is lost with its connection; a handle commits only after every statement succeeded and rolls back when
//! dropped, while a statement dropped before it was written keeps nothing from committing; a batch follows the recipe,
//! stops at its first failure and sends nothing when empty.

mod support;

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Waker};
use std::time::Duration;

use mnemic::TransactionOptions;
use mnemic::{BatchStep, Config, Error, ErrorClass, PoolConfig, RequestOutcome, RetryPolicy, ServerError};
use support::{CANCEL, EXECUTE, Peer, serve, serve_each, statement_of};

const CONFLICT: u8 = 2;
const RESOURCE_PRESSURE: u8 = 5;
const TRANSIENT: u8 = 1;
const USER: u8 = 0;
const VALIDATION: u8 = 4;
const IN_TRANSACTION: u8 = 0x01;

fn config(url: &str) -> Config {
    Config::parse(url).unwrap().with_connect_timeout(Duration::from_secs(10))
}

fn fast() -> TransactionOptions {
    TransactionOptions::default().with_retry(RetryPolicy::default().with_initial_delay(Duration::from_millis(1)))
}

/// Expects a statement of this text and returns its identifier.
fn expect(peer: &mut Peer, text: &str) -> u32 {
    let (id, got) = peer.statement();
    assert_eq!(got, text);
    id
}

/// One attempt of an update whose `COMMIT` meets a conflict, then one that commits.
fn conflict_then_commit(peer: &mut Peer) {
    peer.accept_connect();
    for conflict in [true, false] {
        let id = expect(peer, "BEGIN TRANSACTION");
        peer.begun(id);
        let id = expect(peer, "UPDATE [Shop].[Orders] SET ([Qty]: 2)");
        peer.mql_ok_state(id, IN_TRANSACTION, Some(1));
        let id = expect(peer, "COMMIT");
        if conflict {
            peer.error_state(id, 0, CONFLICT, "TX_CONFLICT_FWW");
        } else {
            peer.mql_ok(id, None);
        }
    }
    peer.drain();
}

#[tokio::test(flavor = "multi_thread")]
async fn async_a_conflicted_commit_runs_the_function_again() {
    let (url, server) = serve(conflict_then_commit);
    let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
    let runs = AtomicUsize::new(0);
    let affected = conn
        .transaction(fast(), async |tx| -> mnemic::Result<Option<i64>> {
            runs.fetch_add(1, Ordering::Relaxed);
            Ok(tx.execute("UPDATE [Shop].[Orders] SET ([Qty]: 2)").await?.affected_count())
        })
        .await
        .unwrap();
    assert_eq!((affected, runs.load(Ordering::Relaxed)), (Some(1), 2));
    conn.close().await.unwrap();
    server.join().unwrap();
}

#[test]
fn blocking_a_conflicted_commit_runs_the_function_again() {
    let (url, server) = serve(conflict_then_commit);
    let conn = mnemic::blocking::Connection::connect_with(&config(&url)).unwrap();
    let mut runs = 0;
    let affected = conn
        .transaction(fast(), |tx| -> mnemic::Result<Option<i64>> {
            runs += 1;
            Ok(tx.execute("UPDATE [Shop].[Orders] SET ([Qty]: 2)")?.affected_count())
        })
        .unwrap();
    assert_eq!((affected, runs), (Some(1), 2));
    conn.close().unwrap();
    server.join().unwrap();
}

/// What a run changed of the values its closure owns is not there for the next one.
#[tokio::test(flavor = "multi_thread")]
async fn each_run_begins_with_the_values_the_closure_was_given() {
    let (url, server) = serve(conflict_then_commit);
    let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
    let mut left = vec!["UPDATE [Shop].[Orders] SET ([Qty]: 2)"];
    let work = async move |tx: &mnemic::Transaction<'_>| -> mnemic::Result<usize> {
        tx.execute(left.pop().expect("a run before took it")).await?;
        Ok(left.len())
    };
    assert_eq!(conn.transaction(fast(), work).await.unwrap(), 0);
    conn.close().await.unwrap();
    server.join().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_first_failed_statement_decides_whatever_the_work_returned() {
    let (url, server) = serve(|peer| {
        peer.accept_connect();
        // A conflict the work turns into its own error runs again; a user error does not.
        for (class, code) in [(CONFLICT, "TX_CONFLICT_FWW"), (USER, "UNIQUE_VIOLATION")] {
            let id = expect(peer, "BEGIN TRANSACTION");
            peer.begun(id);
            let id = expect(peer, "INSERT INTO [Shop].[Orders] ([Id]: 1)");
            peer.error_state(id, IN_TRANSACTION, class, code);
            let id = expect(peer, "ROLLBACK");
            peer.mql_ok(id, None);
        }
        peer.drain();
    });
    let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
    let runs = AtomicUsize::new(0);
    let failure = conn
        .transaction(fast(), async |tx| -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            runs.fetch_add(1, Ordering::Relaxed);
            if tx.execute("INSERT INTO [Shop].[Orders] ([Id]: 1)").await.is_err() {
                return Err("the order exists".into());
            }
            Ok(())
        })
        .await
        .unwrap_err();
    assert_eq!((failure.to_string().as_str(), runs.load(Ordering::Relaxed)), ("the order exists", 2));
    conn.close().await.unwrap();
    server.join().unwrap();
}

/// Two attempts of a query and an update written behind it. In the first, the query's rows end in a conflict, which
/// the server answers once the update arrived, and the update then fails as the aborted transaction's statement; the
/// second commits. The query was sent first, so its conflict decides the first attempt, however late the work reads
/// it, and runs it again.
fn rows_fail_before_a_later_statement(peer: &mut Peer) {
    peer.accept_connect();
    for first in [true, false] {
        let id = expect(peer, "BEGIN TRANSACTION");
        peer.begun(id);
        let query = expect(peer, "FROM [Shop].[Orders]");
        peer.schema(query);
        peer.row(query, &support::order_row(1, "pen", 2));
        let update = expect(peer, "UPDATE [Shop].[Orders] SET ([Qty]: 2)");
        if first {
            peer.error_state(query, IN_TRANSACTION, CONFLICT, "TX_CONFLICT_FWW");
            peer.error_state(update, IN_TRANSACTION, USER, "TX_ABORTED");
            let id = expect(peer, "ROLLBACK");
            peer.mql_ok(id, None);
        } else {
            peer.end_state(query, IN_TRANSACTION, false);
            peer.mql_ok_state(update, IN_TRANSACTION, Some(1));
            let id = expect(peer, "COMMIT");
            peer.mql_ok(id, None);
        }
    }
    peer.drain();
}

/// How the work meets the query's failure: by reading its rows after the update failed, or never, returning the
/// update's failure while the rows are still unread.
const ROWS_READ_AFTER: [bool; 2] = [true, false];

#[tokio::test(flavor = "multi_thread")]
async fn async_a_querys_rows_failure_read_after_a_later_statements_decides_by_sending_order() {
    for read_after in ROWS_READ_AFTER {
        let (url, server) = serve(rows_fail_before_a_later_statement);
        let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
        let runs = AtomicUsize::new(0);
        let result = conn
            .transaction(fast(), async |tx| -> mnemic::Result<()> {
                runs.fetch_add(1, Ordering::Relaxed);
                let mut rows = tx.query("FROM [Shop].[Orders]").await?;
                let updated = tx.execute("UPDATE [Shop].[Orders] SET ([Qty]: 2)").await;
                if !read_after {
                    updated?;
                }
                while let Some(row) = rows.next().await {
                    row?;
                }
                Ok(())
            })
            .await;
        assert_eq!(runs.load(Ordering::Relaxed), 2, "read after {read_after}: {result:?}");
        result.unwrap();
        conn.close().await.unwrap();
        server.join().unwrap();
    }
}

#[test]
fn blocking_a_querys_rows_failure_read_after_a_later_statements_decides_by_sending_order() {
    for read_after in ROWS_READ_AFTER {
        let (url, server) = serve(rows_fail_before_a_later_statement);
        let conn = mnemic::blocking::Connection::connect_with(&config(&url)).unwrap();
        let mut runs = 0;
        let result = conn.transaction(fast(), |tx| -> mnemic::Result<()> {
            runs += 1;
            let mut rows = tx.query("FROM [Shop].[Orders]")?;
            let updated = tx.execute("UPDATE [Shop].[Orders] SET ([Qty]: 2)");
            if !read_after {
                updated?;
            }
            for row in rows.by_ref() {
                row?;
            }
            Ok(())
        });
        assert_eq!(runs, 2, "read after {read_after}: {result:?}");
        result.unwrap();
        conn.close().unwrap();
        server.join().unwrap();
    }
}

/// One attempt of a query whose rows the work drops before their end, before it fails of its own. The query, cancelled, is
/// answered with the conflict it had already met, which runs nothing again: its caller stopped it.
fn dropped_rows_answered_with_a_conflict(peer: &mut Peer) {
    peer.accept_connect();
    let id = expect(peer, "BEGIN TRANSACTION");
    peer.begun(id);
    let query = expect(peer, "FROM [Shop].[Orders]");
    peer.schema(query);
    let cancelled = peer.expect(CANCEL);
    assert_eq!(u32::from_le_bytes(cancelled[..4].try_into().unwrap()), query);
    peer.error_state(query, IN_TRANSACTION, CONFLICT, "TX_CONFLICT_FWW");
    let id = expect(peer, "ROLLBACK");
    peer.mql_ok(id, None);
    peer.drain();
}

#[tokio::test(flavor = "multi_thread")]
async fn async_the_error_a_dropped_query_is_answered_with_runs_nothing_again() {
    let (url, server) = serve(dropped_rows_answered_with_a_conflict);
    let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
    let runs = AtomicUsize::new(0);
    let failed = conn
        .transaction(fast(), async |tx| -> mnemic::Result<()> {
            runs.fetch_add(1, Ordering::Relaxed);
            drop(tx.query("FROM [Shop].[Orders]").await?);
            Err(Error::Server(server_error_of(USER, "UNIQUE_VIOLATION")))
        })
        .await;
    assert_eq!(runs.load(Ordering::Relaxed), 1, "{failed:?}");
    assert_eq!(failed.unwrap_err().code(), Some("UNIQUE_VIOLATION"));
    conn.close().await.unwrap();
    server.join().unwrap();
}

#[test]
fn blocking_the_error_a_dropped_query_is_answered_with_runs_nothing_again() {
    let (url, server) = serve(dropped_rows_answered_with_a_conflict);
    let conn = mnemic::blocking::Connection::connect_with(&config(&url)).unwrap();
    let mut runs = 0;
    let failed = conn.transaction(fast(), |tx| -> mnemic::Result<()> {
        runs += 1;
        drop(tx.query("FROM [Shop].[Orders]")?);
        Err(Error::Server(server_error_of(USER, "UNIQUE_VIOLATION")))
    });
    assert_eq!(runs, 1, "{failed:?}");
    assert_eq!(failed.unwrap_err().code(), Some("UNIQUE_VIOLATION"));
    conn.close().unwrap();
    server.join().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_written_commit_without_its_answer_never_runs_again() {
    let (url, server) = serve(|peer| {
        peer.accept_connect();
        let id = expect(peer, "BEGIN TRANSACTION");
        peer.begun(id);
        expect(peer, "COMMIT");
    });
    let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
    let runs = AtomicUsize::new(0);
    let failure = conn
        .transaction(fast(), async |_tx| -> mnemic::Result<()> {
            runs.fetch_add(1, Ordering::Relaxed);
            Ok(())
        })
        .await
        .unwrap_err();
    assert_eq!(failure.outcome(), Some(RequestOutcome::Unknown), "{failure}");
    assert_eq!(runs.load(Ordering::Relaxed), 1);
    server.join().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_rollback_stops_and_closes_the_connection() {
    let (url, server) = serve(|peer| {
        peer.accept_connect();
        let id = expect(peer, "BEGIN TRANSACTION");
        peer.begun(id);
        let id = expect(peer, "ROLLBACK");
        peer.error_state(id, IN_TRANSACTION, 9, "INTERNAL_ERROR");
        peer.drain();
    });
    let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
    let failure = conn
        .transaction(fast(), async |_tx| -> mnemic::Result<()> { Err(Error::Server(server_error())) })
        .await
        .unwrap_err();
    let Error::RollbackFailed(failed) = &failure else {
        panic!("a failed ROLLBACK is reported with the attempt's failure: {failure:?}");
    };
    assert_eq!(failed.rollback().code(), Some("INTERNAL_ERROR"));
    assert!(failed.failure().to_string().contains("TX_CONFLICT_FWW"), "{failure}");
    assert_reads_the_attempt(&failure, "TX_CONFLICT_FWW", ErrorClass::Conflict);
    assert!(!conn.is_open(), "a failed ROLLBACK closes the connection");
    server.join().unwrap();
}

/// A server error to return from the work, as one a statement could have failed with.
fn server_error() -> mnemic::ServerError {
    server_error_of(CONFLICT, "TX_CONFLICT_FWW")
}

/// A server error of this class and code, as one a statement on another connection could have failed with.
fn server_error_of(class: u8, code: &str) -> mnemic::ServerError {
    let mut body = 7u32.to_le_bytes().to_vec();
    body.push(0);
    body.extend_from_slice(&7u16.to_le_bytes());
    body.extend_from_slice(b"refused");
    body.push(class);
    body.push(u8::try_from(code.len()).unwrap());
    body.extend_from_slice(code.as_bytes());
    mnemic::protocol::ErrorFrame::parse(&body, false).unwrap().to_error()
}

/// The classes of an error the work returns of its own, with no statement failed, and how many runs it makes: one of
/// a retryable class runs it again, any other ends the call.
const OWN_FAILURES: [(u8, &str, usize); 5] = [
    (TRANSIENT, "BUSY", 2),
    (CONFLICT, "TX_CONFLICT_FWW", 2),
    (RESOURCE_PRESSURE, "MEMORY_BUDGET_EXCEEDED", 2),
    (USER, "UNIQUE_VIOLATION", 1),
    (VALIDATION, "CHECK_VIOLATION", 1),
];

/// `runs` attempts on one connection whose work fails of its own before sending anything, each rolled back, the
/// second, when there is one, committing.
fn own_failure_then_commit(peer: &mut Peer, runs: usize) {
    peer.accept_connect();
    let id = expect(peer, "BEGIN TRANSACTION");
    peer.begun(id);
    let id = expect(peer, "ROLLBACK");
    peer.mql_ok(id, None);
    if runs == 2 {
        let id = expect(peer, "BEGIN TRANSACTION");
        peer.begun(id);
        let id = expect(peer, "COMMIT");
        peer.mql_ok(id, None);
    }
    peer.drain();
}

#[tokio::test(flavor = "multi_thread")]
async fn async_the_works_own_failure_decides_by_its_class() {
    for (class, code, expected) in OWN_FAILURES {
        let (url, server) = serve(move |peer| own_failure_then_commit(peer, expected));
        let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
        let runs = AtomicUsize::new(0);
        let result = conn
            .transaction(fast(), async |_tx| -> mnemic::Result<()> {
                if runs.fetch_add(1, Ordering::Relaxed) == 0 {
                    return Err(Error::Server(server_error_of(class, code)));
                }
                Ok(())
            })
            .await;
        assert_eq!(runs.load(Ordering::Relaxed), expected, "{code}: {result:?}");
        match expected {
            2 => result.unwrap(),
            _ => assert_eq!(result.unwrap_err().code(), Some(code)),
        }
        conn.close().await.unwrap();
        server.join().unwrap();
    }
}

#[test]
fn blocking_the_works_own_failure_decides_by_its_class() {
    for (class, code, expected) in OWN_FAILURES {
        let (url, server) = serve(move |peer| own_failure_then_commit(peer, expected));
        let conn = mnemic::blocking::Connection::connect_with(&config(&url)).unwrap();
        let mut runs = 0;
        let result = conn.transaction(fast(), |_tx| -> mnemic::Result<()> {
            runs += 1;
            if runs == 1 {
                return Err(Error::Server(server_error_of(class, code)));
            }
            Ok(())
        });
        assert_eq!(runs, expected, "{code}: {result:?}");
        match expected {
            2 => result.unwrap(),
            _ => assert_eq!(result.unwrap_err().code(), Some(code)),
        }
        conn.close().unwrap();
        server.join().unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_handle_commits_only_after_every_statement_succeeded_and_rolls_back_when_dropped() {
    let (url, server) = serve(|peer| {
        peer.accept_connect();
        let id = expect(peer, "BEGIN TRANSACTION");
        peer.begun(id);
        let id = expect(peer, "INSERT INTO [Shop].[Orders] ([Id]: 1)");
        peer.error_state(id, IN_TRANSACTION, USER, "UNIQUE_VIOLATION");
        // The caller handled the failure and commits: the client rolls back instead.
        let id = expect(peer, "ROLLBACK");
        peer.mql_ok(id, None);
        let id = expect(peer, "BEGIN TRANSACTION");
        peer.begun(id);
        // Dropped while open.
        let id = expect(peer, "ROLLBACK");
        peer.mql_ok(id, None);
        peer.drain();
    });
    let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
    let tx = conn.begin().await.unwrap();
    assert!(tx.id().is_some());
    assert!(tx.execute("INSERT INTO [Shop].[Orders] ([Id]: 1)").await.is_err());
    assert_eq!(tx.commit().await.unwrap_err().code(), Some("UNIQUE_VIOLATION"));
    drop(conn.begin().await.unwrap());
    conn.ping().await.unwrap();
    conn.close().await.unwrap();
    server.join().unwrap();
}

const NEXT: &str = "INSERT INTO [Shop].[Orders] ([Id]: 9)";

/// Answers every statement before `last`, which it runs and does not answer until the client gave up on it. Behind the
/// `CancelRequest` it wants a `ROLLBACK`, before the next statement of the connection, which would run in the transaction otherwise.
fn given_up_at(last: &'static str, reached: tokio::sync::oneshot::Sender<()>) -> impl FnOnce(&mut Peer) + Send {
    move |peer| {
        peer.accept_connect();
        let held = loop {
            match peer.statement() {
                (id, text) if text == last => break id,
                (id, text) if text == "BEGIN TRANSACTION" => peer.begun(id),
                (id, text) if text == "BAD" => peer.error_state(id, IN_TRANSACTION, USER, "UNIQUE_VIOLATION"),
                (id, _) => peer.mql_ok_state(id, IN_TRANSACTION, Some(1)),
            }
        };
        reached.send(()).unwrap();
        assert_eq!(peer.expect(CANCEL), held.to_le_bytes());
        let rollback = expect(peer, "ROLLBACK");
        let next = expect(peer, NEXT);
        if last == "BEGIN TRANSACTION" {
            peer.begun(held);
            peer.mql_ok(rollback, None);
        } else {
            peer.mql_ok(held, None);
            peer.error(rollback, USER, "INVALID_TRANSACTION_STATE");
        }
        peer.mql_ok(next, Some(1));
        peer.drain();
    }
}

type Call = for<'a> fn(&'a mnemic::Connection) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>>;

/// Every call of the client's own that waits for a `BEGIN`, a `COMMIT` or a `ROLLBACK`, and which of them.
const WAITS: [(&str, &str, Call); 9] = [
    ("begin", "BEGIN TRANSACTION", |conn| Box::pin(async { drop(conn.begin().await) })),
    ("transaction", "BEGIN TRANSACTION", |conn| {
        Box::pin(async { drop(conn.transaction(fast(), async |tx| tx.execute("INSERT").await.map(drop)).await) })
    }),
    ("batch", "BEGIN TRANSACTION", |conn| Box::pin(async { drop(conn.batch(["INSERT"]).await) })),
    ("begin", "COMMIT", |conn| Box::pin(async { drop(conn.begin().await.unwrap().commit().await) })),
    ("transaction", "COMMIT", |conn| {
        Box::pin(async { drop(conn.transaction(fast(), async |tx| tx.execute("INSERT").await.map(drop)).await) })
    }),
    ("batch", "COMMIT", |conn| Box::pin(async { drop(conn.batch(["INSERT"]).await) })),
    ("begin", "ROLLBACK", |conn| Box::pin(async { drop(conn.begin().await.unwrap().rollback().await) })),
    ("transaction", "ROLLBACK", |conn| {
        Box::pin(async { drop(conn.transaction(fast(), async |tx| tx.execute("BAD").await.map(drop)).await) })
    }),
    ("batch", "ROLLBACK", |conn| Box::pin(async { drop(conn.batch(["BAD"]).await) })),
];

#[tokio::test(flavor = "multi_thread")]
async fn a_call_dropped_at_a_statement_of_the_clients_own_leaves_no_transaction_open() {
    let mut wrong = Vec::new();
    for (call, last, run) in WAITS {
        let (reached, wait) = tokio::sync::oneshot::channel();
        let (url, server) = serve(given_up_at(last, reached));
        let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
        tokio::select! {
            biased;
            () = run(&conn) => panic!("{call} ended before it was dropped at its {last}"),
            reached = wait => reached.unwrap(),
        }
        let next = conn.execute(NEXT).await.map(|outcome| outcome.session_state());
        drop(conn.close().await);
        if server.join().is_err() || !matches!(next, Ok(state) if !state.contains(mnemic::SessionState::TRANSACTION)) {
            wrong.push((call, last));
        }
    }
    assert!(wrong.is_empty(), "the next statement ran in the transaction that was left open by {wrong:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_batch_dropped_at_a_begin_that_begins_nothing_rolls_nothing_back() {
    // The application's own transaction is open, so the server refuses the batch's BEGIN: a ROLLBACK would end the other one.
    let (reached, wait) = tokio::sync::oneshot::channel();
    let (url, server) = serve(move |peer| {
        peer.accept_connect();
        let id = expect(peer, "BEGIN TRANSACTION");
        peer.begun(id);
        let first = expect(peer, "INSERT 1");
        let refused = expect(peer, "BEGIN TRANSACTION");
        reached.send(()).unwrap();
        assert_eq!(peer.expect(CANCEL), refused.to_le_bytes());
        let second = expect(peer, "INSERT 2");
        peer.mql_ok_state(first, IN_TRANSACTION, Some(1));
        peer.error_state(refused, IN_TRANSACTION, USER, "INVALID_TRANSACTION_STATE");
        peer.mql_ok_state(second, IN_TRANSACTION, Some(1));
        let id = expect(peer, "COMMIT");
        peer.mql_ok(id, None);
        peer.drain();
    });
    let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
    let tx = conn.begin().await.unwrap();
    let mut first = Box::pin(tx.execute("INSERT 1"));
    assert!(first.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_pending());
    tokio::select! {
        biased;
        result = conn.batch(["INSERT 3"]) => panic!("{result:?}"),
        reached = wait => reached.unwrap(),
    }
    tx.execute("INSERT 2").await.unwrap();
    first.await.unwrap();
    tx.commit().await.unwrap();
    conn.close().await.unwrap();
    server.join().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_batch_dropped_before_its_begin_was_written_sends_nothing() {
    const WINDOW: usize = 64;
    let (dropped, wait_for_drop) = std::sync::mpsc::channel::<()>();
    let (url, server) = serve(move |peer| {
        peer.accept_connect();
        let ids: Vec<u32> = (0..WINDOW).map(|_| expect(peer, "INSERT 1")).collect();
        wait_for_drop.recv().unwrap();
        for id in ids {
            peer.mql_ok(id, Some(1));
        }
        let id = expect(peer, NEXT);
        peer.mql_ok(id, Some(1));
        peer.drain();
    });
    let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
    let mut cx = Context::from_waker(Waker::noop());
    let mut written: Vec<_> = (0..WINDOW).map(|_| Box::pin(conn.execute("INSERT 1"))).collect();
    for statement in &mut written {
        assert!(statement.as_mut().poll(&mut cx).is_pending());
    }
    let mut waiting = Box::pin(conn.batch(["INSERT 2"]));
    assert!(waiting.as_mut().poll(&mut cx).is_pending());
    drop(waiting);
    dropped.send(()).unwrap();
    for statement in written {
        statement.await.unwrap();
    }
    conn.execute(NEXT).await.unwrap();
    conn.close().await.unwrap();
    server.join().unwrap();
}

/// A server with one session, whose rows it keeps, and which answers nothing from the first `held` statement on until the client gives
/// up on a statement, which `runs` all the same or not at all. `busy` has it refuse the held one, a `BEGIN`.
struct Shared {
    held: &'static str,
    busy: bool,
    runs: bool,
    stored: Arc<Mutex<Vec<String>>>,
    /// The rows of the transaction the session holds, which a failed statement makes abort-only.
    open: Option<Vec<String>>,
    aborted: bool,
}

impl Shared {
    fn serve(mut self, reached: tokio::sync::oneshot::Sender<()>) -> (String, std::thread::JoinHandle<()>) {
        serve(move |peer| {
            peer.accept_connect();
            let (mut waiting, mut holds, mut reached) = (Vec::new(), None, Some(reached));
            while let Some((opcode, body)) = peer.read() {
                let given_up = (opcode == CANCEL).then(|| u32::from_le_bytes(body[..4].try_into().unwrap()));
                if opcode == EXECUTE {
                    let (id, text) = statement_of(&body);
                    if text == self.held && reached.is_some() {
                        holds = Some(id);
                        reached.take().unwrap().send(()).unwrap();
                    }
                    waiting.push((id, text));
                }
                if holds.is_none() || given_up.is_some() {
                    for (id, text) in waiting.drain(..) {
                        self.run(peer, id, &text, holds == Some(id), given_up == Some(id));
                    }
                    holds = None;
                }
            }
        })
    }

    fn run(&mut self, peer: &mut Peer, id: u32, text: &str, held: bool, given_up: bool) {
        let refusal = match (text, &mut self.open) {
            _ if given_up && !self.runs => Some((ErrorClass::Cancellation.as_byte(), "CANCELLED")),
            _ if held && self.busy => Some((TRANSIENT, "BUSY")),
            ("BEGIN TRANSACTION", None) => {
                self.open = Some(Vec::new());
                return peer.begun(id);
            }
            ("COMMIT" | "ROLLBACK", None) | ("BEGIN TRANSACTION", Some(_)) => Some((USER, "INVALID_TRANSACTION_STATE")),
            ("COMMIT" | "ROLLBACK", open) => {
                let rows = open.take().unwrap();
                let aborted = std::mem::take(&mut self.aborted);
                if text == "COMMIT" && !aborted {
                    self.stored.lock().unwrap().extend(rows);
                }
                (text == "COMMIT" && aborted).then_some((USER, "TX_ABORTED"))
            }
            (_, Some(_)) if self.aborted => Some((USER, "TX_ABORTED")),
            ("BAD", _) => Some((USER, "UNIQUE_VIOLATION")),
            (row, Some(rows)) => {
                rows.push(row.to_owned());
                None
            }
            (row, None) => {
                self.stored.lock().unwrap().push(row.to_owned());
                None
            }
        };
        self.aborted |= refusal.is_some() && text != "BEGIN TRANSACTION" && self.open.is_some();
        let state = if self.open.is_some() { IN_TRANSACTION } else { 0 };
        match refusal {
            Some((class, code)) => peer.error_state(id, state, class, code),
            None => peer.mql_ok_state(id, state, Some(1)),
        }
    }
}

type Begin<'a> = Pin<Box<dyn Future<Output = mnemic::Result<mnemic::Transaction<'static>>> + Send + 'a>>;

/// Goes on with a transaction whose `BEGIN` was sent, and tells whether it was told that it committed.
async fn goes_on(begin: Begin<'_>, rows: [&str; 2]) -> bool {
    let Ok(tx) = begin.await else { return false };
    for row in rows {
        drop(tx.execute(row).await);
    }
    tx.commit().await.is_ok()
}

fn sent<F: Future + ?Sized>(call: &mut Pin<Box<F>>) {
    assert!(call.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_pending());
}

/// Whether what the server stored is what the tasks were told: the transaction's rows when it committed, and the next statement's.
async fn is_true(
    conn: mnemic::Connection,
    committed: bool,
    server: std::thread::JoinHandle<()>,
    stored: &Mutex<Vec<String>>,
) -> bool {
    let next = conn.execute(NEXT).await.is_ok();
    drop(conn.close().await);
    server.join().unwrap();
    let stored = stored.lock().unwrap();
    let has = |row: &str| stored.iter().any(|stored| stored == row);
    has("INSERT 2") == committed && has("INSERT 3") == committed && has(NEXT) == next
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_dropped_before_another_tasks_begin_was_answered_ends_no_transaction_silently() {
    let mut wrong = Vec::new();
    for (call, last, run) in WAITS {
        for runs in [true, false] {
            let stored = Arc::default();
            let (reached, wait) = tokio::sync::oneshot::channel();
            let server =
                Shared { held: last, busy: false, runs, stored: Arc::clone(&stored), open: None, aborted: false };
            let (url, server) = server.serve(reached);
            let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
            let mut begin: Begin<'_> = Box::pin(conn.begin());
            tokio::select! {
                biased;
                () = run(&conn) => panic!("{call} ended before it was dropped at its {last}"),
                () = async { wait.await.unwrap(); sent(&mut begin); } => (),
            }
            let committed = goes_on(begin, ["INSERT 2", "INSERT 3"]).await;
            if !is_true(conn, committed, server, &stored).await {
                wrong.push((call, last, runs));
            }
        }
    }
    assert!(wrong.is_empty(), "another task was told what is not so behind {wrong:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_dropped_at_a_begin_behind_another_tasks_begin_leaves_nothing_open() {
    let mut wrong = Vec::new();
    for (call, _, run) in WAITS.into_iter().filter(|(_, last, _)| *last == "BEGIN TRANSACTION") {
        for (busy, runs) in [(false, true), (false, false), (true, true), (true, false)] {
            let stored = Arc::default();
            let (reached, wait) = tokio::sync::oneshot::channel();
            let server = Shared {
                held: "BEGIN TRANSACTION",
                busy,
                runs,
                stored: Arc::clone(&stored),
                open: None,
                aborted: false,
            };
            let (url, server) = server.serve(reached);
            let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
            let mut begin: Begin<'_> = Box::pin(conn.begin());
            sent(&mut begin);
            wait.await.unwrap();
            let mut dropped = run(&conn);
            sent(&mut dropped);
            drop(dropped);
            let committed = goes_on(begin, ["INSERT 2", "INSERT 3"]).await;
            if !is_true(conn, committed, server, &stored).await {
                wrong.push((call, busy, runs));
            }
        }
    }
    assert!(wrong.is_empty(), "another task was told what is not so behind {wrong:?}");
}

/// The session surely holds the other task's transaction, so the server refuses the `BEGIN` and there is nothing to take back.
#[tokio::test(flavor = "multi_thread")]
async fn a_call_dropped_at_a_begin_in_another_tasks_transaction_leaves_it_alone() {
    for (call, _, run) in WAITS.into_iter().filter(|(_, last, _)| *last == "BEGIN TRANSACTION") {
        let stored = Arc::default();
        let (reached, wait) = tokio::sync::oneshot::channel();
        let server = Shared {
            held: "INSERT 2",
            busy: false,
            runs: true,
            stored: Arc::clone(&stored),
            open: None,
            aborted: false,
        };
        let (url, server) = server.serve(reached);
        let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
        let tx = conn.begin().await.unwrap();
        let mut first = Box::pin(tx.execute("INSERT 2"));
        sent(&mut first);
        wait.await.unwrap();
        let mut dropped = run(&conn);
        sent(&mut dropped);
        drop(dropped);
        first.await.unwrap();
        tx.execute("INSERT 3").await.unwrap();
        tx.commit().await.unwrap();
        assert!(is_true(conn, true, server, &stored).await, "{call}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_commit_leaves_the_transaction_begun_behind_it_alone() {
    for batch in [false, true] {
        let (reached, wait) = tokio::sync::oneshot::channel();
        let (go_on, asked) = std::sync::mpsc::channel::<()>();
        let (url, server) = serve(move |peer| {
            peer.accept_connect();
            let id = expect(peer, "BEGIN TRANSACTION");
            peer.begun(id);
            let id = expect(peer, "INSERT 1");
            peer.mql_ok_state(id, IN_TRANSACTION, Some(1));
            let commit = expect(peer, "COMMIT");
            reached.send(()).unwrap();
            let begin = expect(peer, "BEGIN TRANSACTION");
            asked.recv().unwrap();
            peer.error_state(commit, 0, CONFLICT, "TX_CONFLICT_FWW");
            peer.begun(begin);
            let id = expect(peer, "INSERT 2");
            peer.mql_ok_state(id, IN_TRANSACTION, Some(1));
            let id = expect(peer, "COMMIT");
            peer.mql_ok(id, None);
            peer.drain();
        });
        let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
        let mut refused: Pin<Box<dyn Future<Output = mnemic::Result<()>> + Send>> = if batch {
            Box::pin(async { conn.batch(["INSERT 1"]).await.map(drop) })
        } else {
            Box::pin(async {
                let tx = conn.begin().await?;
                tx.execute("INSERT 1").await?;
                tx.commit().await
            })
        };
        let mut begin: Begin<'_> = Box::pin(conn.begin());
        tokio::select! {
            biased;
            _ = refused.as_mut() => panic!("the COMMIT was answered too early"),
            () = async { wait.await.unwrap(); sent(&mut begin); } => (),
        }
        // The answer to the BEGIN is read before the refused call goes on.
        go_on.send(()).unwrap();
        let tx = begin.await.unwrap();
        assert!(refused.await.is_err());
        tx.execute("INSERT 2").await.unwrap();
        tx.commit().await.unwrap();
        conn.close().await.unwrap();
        server.join().unwrap();
    }
}

/// The next statement `text`, past what cancels others.
fn next(peer: &mut Peer, text: &str) -> u32 {
    loop {
        let (opcode, body) = peer.read().expect("the client closed the connection");
        if opcode == EXECUTE {
            let (id, got) = statement_of(&body);
            assert_eq!(got, text);
            return id;
        }
        assert_eq!(opcode, CANCEL);
    }
}

/// How a batch whose own `COMMIT` stands in front of another call's `BEGIN` goes on.
struct Behind {
    list: &'static [&'static str],
    /// Whether the server refuses that `COMMIT`.
    refused: bool,
    /// Whether the batch's next statement is sent before the other call's `BEGIN` is answered.
    early: bool,
    succeeds: bool,
}

const BEGINS_AGAIN: [&str; 4] = ["INSERT 1", "COMMIT", "BEGIN TRANSACTION", "INSERT 3"];

static ENDS_ITSELF: [Behind; 4] = [
    Behind { list: &["INSERT 1", "COMMIT"], refused: false, early: false, succeeds: true },
    Behind { list: &["INSERT 1", "COMMIT", "INSERT 3"], refused: false, early: false, succeeds: true },
    Behind { list: &["INSERT 1", "COMMIT", "BAD"], refused: false, early: false, succeeds: false },
    Behind { list: &["INSERT 1", "COMMIT", "INSERT 3"], refused: true, early: false, succeeds: false },
];

static BEGIN_IS_REFUSED: [Behind; 2] = [
    Behind { list: &BEGINS_AGAIN, refused: false, early: false, succeeds: false },
    Behind { list: &BEGINS_AGAIN, refused: false, early: true, succeeds: false },
];

/// Lists that stop at their fourth statement, in the other call's transaction: refused, or cancelled and never answered.
static GOES_ON: [Behind; 2] = [
    Behind {
        list: &["INSERT 1", "COMMIT", "INSERT 3", "BAD", "INSERT 4"],
        refused: false,
        early: false,
        succeeds: false,
    },
    Behind {
        list: &["INSERT 1", "COMMIT", "INSERT 3", "WAIT", "INSERT 4"],
        refused: false,
        early: false,
        succeeds: false,
    },
];

impl Behind {
    /// Whether the batch stops at a statement no answer comes to, which costs the connection.
    fn is_lost(&self) -> bool {
        self.list.contains(&"WAIT")
    }

    fn statements(&self) -> impl Iterator<Item = mnemic::Statement> {
        self.list.iter().map(|&text| {
            let statement = mnemic::Statement::new(text);
            if text == "WAIT" { statement.with_timeout(Duration::from_millis(50)) } else { statement }
        })
    }

    fn check(&self, batch: mnemic::Result<Vec<mnemic::Outcome>>) {
        assert_eq!(batch.is_ok(), self.succeeds, "{:?}: {batch:?}", self.list);
        if self.is_lost() {
            let Err(Error::Batch(batch)) = batch else { panic!("{batch:?}") };
            assert_eq!((batch.step(), batch.outcomes().len()), (BatchStep::Statement(3), 3));
            let lost = batch.error();
            assert!(matches!(lost, Error::Connection(_)), "the other call may have saved it: {lost:?}");
            assert_eq!(lost.outcome(), Some(RequestOutcome::Unknown));
        }
    }

    /// A server that takes nothing between the batch and the other call's `INSERT 2` and `COMMIT`, no `COMMIT` or `ROLLBACK`
    /// of the batch's clean-up above all, and nothing behind the statement the batch stops at.
    fn serve(&'static self, reached: impl FnOnce() + Send + 'static) -> (String, std::thread::JoinHandle<()>) {
        serve(move |peer| {
            peer.accept_connect();
            let id = next(peer, "BEGIN TRANSACTION");
            peer.begun(id);
            let id = next(peer, "INSERT 1");
            peer.mql_ok_state(id, IN_TRANSACTION, Some(1));
            let commit = next(peer, "COMMIT");
            reached();
            let begin = next(peer, "BEGIN TRANSACTION");
            if self.refused {
                peer.error_state(commit, 0, CONFLICT, "TX_CONFLICT_FWW");
            } else {
                peer.mql_ok(commit, None);
            }
            let mut early = self.early.then(|| next(peer, self.list[2]));
            peer.begun(begin);
            for &text in self.list.iter().skip(2).filter(|_| !self.refused) {
                let id = early.take().unwrap_or_else(|| next(peer, text));
                match text {
                    "BAD" => peer.error_state(id, IN_TRANSACTION, USER, "UNKNOWN_OBJECT"),
                    "BEGIN TRANSACTION" => peer.error_state(id, IN_TRANSACTION, USER, "INVALID_TRANSACTION_STATE"),
                    "WAIT" => {
                        assert_eq!(peer.expect(CANCEL)[..4], id.to_le_bytes());
                        assert!(peer.read().is_none(), "the client sent more than the cancel");
                        return;
                    }
                    _ => {
                        peer.mql_ok_state(id, IN_TRANSACTION, Some(1));
                        continue;
                    }
                }
                break;
            }
            let id = next(peer, "INSERT 2");
            peer.mql_ok_state(id, IN_TRANSACTION, Some(1));
            let id = next(peer, "COMMIT");
            peer.mql_ok(id, None);
            peer.drain();
        })
    }
}

const GRACE: Duration = Duration::from_millis(200);

async fn leaves_what_is_behind_alone(cases: &'static [Behind]) {
    for case in cases {
        let (reached, wait) = tokio::sync::oneshot::channel();
        let (url, server) = case.serve(move || reached.send(()).unwrap());
        let conn = mnemic::Connection::connect_with(&config(&url).with_cancel_grace(GRACE)).await.unwrap();
        let mut batch = Box::pin(conn.batch(case.statements()));
        tokio::select! {
            biased;
            _ = batch.as_mut() => panic!("the COMMIT was answered too early"),
            wait = wait => wait.unwrap(),
        }
        let (batch, tx) = tokio::join!(batch, conn.begin());
        case.check(batch);
        let tx = tx.unwrap();
        if !case.is_lost() {
            tx.execute("INSERT 2").await.unwrap();
            tx.commit().await.unwrap();
            conn.close().await.unwrap();
        }
        server.join().unwrap();
    }
}

fn blocking_leaves_what_is_behind_alone(cases: &'static [Behind]) {
    for case in cases {
        let (reached, wait) = std::sync::mpsc::channel();
        let (url, server) = case.serve(move || reached.send(()).unwrap());
        let conn = mnemic::blocking::Connection::connect_with(&config(&url).with_cancel_grace(GRACE)).unwrap();
        std::thread::scope(|scope| {
            let batch = scope.spawn(|| conn.batch(case.statements()));
            wait.recv().unwrap();
            let tx = conn.begin().unwrap();
            case.check(batch.join().unwrap());
            if !case.is_lost() {
                tx.execute("INSERT 2").unwrap();
                tx.commit().unwrap();
                conn.close().unwrap();
            }
        });
        server.join().unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_batch_that_ended_itself_leaves_the_transaction_begun_behind_it_alone() {
    leaves_what_is_behind_alone(&ENDS_ITSELF).await;
}

#[test]
fn blocking_a_batch_that_ended_itself_leaves_the_transaction_begun_behind_it_alone() {
    blocking_leaves_what_is_behind_alone(&ENDS_ITSELF);
}

/// The other call may end its transaction at any time, and what the server ran behind the failure would then be saved.
#[tokio::test(flavor = "multi_thread")]
async fn a_batch_in_the_transaction_of_another_call_sends_nothing_behind_a_failure() {
    leaves_what_is_behind_alone(&GOES_ON).await;
}

#[test]
fn blocking_a_batch_in_the_transaction_of_another_call_sends_nothing_behind_a_failure() {
    blocking_leaves_what_is_behind_alone(&GOES_ON);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_batch_whose_begin_is_refused_leaves_the_transaction_in_its_way_alone() {
    leaves_what_is_behind_alone(&BEGIN_IS_REFUSED).await;
}

#[test]
fn blocking_a_batch_whose_begin_is_refused_leaves_the_transaction_in_its_way_alone() {
    blocking_leaves_what_is_behind_alone(&BEGIN_IS_REFUSED);
}

/// The session surely holds the other task's transaction, so nothing of the batch is open.
#[tokio::test]
async fn a_batch_dropped_at_a_begin_that_is_refused_leaves_the_transaction_in_its_way_alone() {
    let (reached, wait) = tokio::sync::oneshot::channel();
    let (url, server) = BEGIN_IS_REFUSED[0].serve(move || reached.send(()).unwrap());
    let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
    let mut batch = Box::pin(conn.batch(BEGINS_AGAIN));
    tokio::select! {
        biased;
        _ = batch.as_mut() => panic!("the COMMIT was answered too early"),
        wait = wait => wait.unwrap(),
    }
    // Both answers are read before the batch goes on.
    let tx = conn.begin().await.unwrap();
    sent(&mut batch);
    drop(batch);
    tx.execute("INSERT 2").await.unwrap();
    tx.commit().await.unwrap();
    conn.close().await.unwrap();
    server.join().unwrap();
}

/// Nobody reads that the batch's second `BEGIN` succeeded, and its transaction ends all the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_batch_dropped_at_a_begin_that_succeeded_leaves_nothing_open() {
    let (reached, wait) = tokio::sync::oneshot::channel();
    let (go_on, asked) = std::sync::mpsc::channel::<()>();
    let (url, server) = serve(move |peer| {
        peer.accept_connect();
        let id = next(peer, "BEGIN TRANSACTION");
        peer.begun(id);
        let id = next(peer, "INSERT 1");
        peer.mql_ok_state(id, IN_TRANSACTION, Some(1));
        let id = next(peer, "COMMIT");
        peer.mql_ok(id, None);
        let id = next(peer, "BEGIN TRANSACTION");
        reached.send(()).unwrap();
        asked.recv().unwrap();
        peer.begun(id);
        for text in ["ROLLBACK", NEXT] {
            let id = next(peer, text);
            peer.mql_ok(id, None);
        }
        peer.drain();
    });
    let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
    let mut batch = Box::pin(conn.batch(BEGINS_AGAIN));
    tokio::select! {
        biased;
        _ = batch.as_mut() => panic!("the BEGIN was answered too early"),
        wait = wait => wait.unwrap(),
    }
    go_on.send(()).unwrap();
    while !conn.session_state().contains(mnemic::SessionState::TRANSACTION) {
        tokio::task::yield_now().await;
    }
    drop(batch);
    conn.execute(NEXT).await.unwrap();
    conn.close().await.unwrap();
    server.join().unwrap();
}

/// Behind the `ROLLBACK` of a call given up on the session holds nothing, and nobody waits for the answers in front of it.
#[tokio::test(flavor = "multi_thread")]
async fn a_task_that_gives_up_again_and_again_keeps_its_connection() {
    let (reached, wait) = tokio::sync::oneshot::channel();
    let (url, server) = serve(move |peer| {
        peer.accept_connect();
        let id = next(peer, "BEGIN TRANSACTION");
        peer.begun(id);
        let insert = next(peer, "INSERT 1");
        reached.send(()).unwrap();
        let sent = ["ROLLBACK", "BEGIN TRANSACTION", "ROLLBACK", "BEGIN TRANSACTION", "ROLLBACK", NEXT];
        let sent = sent.map(|text| (text, next(peer, text)));
        peer.error_state(insert, IN_TRANSACTION, ErrorClass::Cancellation.as_byte(), "CANCELLED");
        for (text, id) in sent {
            if text == "BEGIN TRANSACTION" { peer.begun(id) } else { peer.mql_ok(id, None) }
        }
        peer.drain();
    });
    let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
    tokio::select! {
        biased;
        _ = conn.batch(["INSERT 1"]) => panic!("the statement was answered too early"),
        wait = wait => wait.unwrap(),
    }
    let mut again = Box::pin(conn.batch(["INSERT 2"]));
    sent(&mut again);
    drop(again);
    let mut again = Box::pin(conn.begin());
    sent(&mut again);
    drop(again);
    conn.execute(NEXT).await.unwrap();
    conn.close().await.unwrap();
    server.join().unwrap();
}

/// The cancel may keep that `COMMIT` from running, and then the transaction it was to end is in the way of the `BEGIN`.
#[tokio::test(flavor = "multi_thread")]
async fn a_begin_dropped_behind_a_commit_nobody_waits_for_closes_the_connection() {
    let (url, server) = serve(|peer| {
        peer.accept_connect();
        let id = next(peer, "BEGIN TRANSACTION");
        peer.begun(id);
        peer.drain();
    });
    let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
    conn.execute("BEGIN TRANSACTION").await.unwrap();
    let mut commit = Box::pin(conn.execute("COMMIT"));
    sent(&mut commit);
    drop(commit);
    let mut begin = Box::pin(conn.begin());
    sent(&mut begin);
    drop(begin);
    assert!(conn.execute(NEXT).await.is_err());
    drop(conn);
    server.join().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rollback_goes_out_behind_another_tasks_begin_the_server_refused() {
    let (url, server) = serve(|peer| {
        peer.accept_connect();
        let id = expect(peer, "BEGIN TRANSACTION");
        peer.begun(id);
        let id = expect(peer, "BEGIN TRANSACTION");
        peer.error_state(id, IN_TRANSACTION, USER, "INVALID_TRANSACTION_STATE");
        for (statement, state) in [("ROLLBACK", 0), (NEXT, 0)] {
            let id = expect(peer, statement);
            peer.mql_ok_state(id, state, None);
        }
        peer.drain();
    });
    let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
    let tx = conn.begin().await.unwrap();
    assert!(conn.begin().await.is_err());
    drop(tx);
    conn.execute(NEXT).await.unwrap();
    conn.close().await.unwrap();
    server.join().unwrap();
}

/// A batch of two statements: both are written before either is answered, and `COMMIT` follows their answers.
fn recipe(peer: &mut Peer) {
    peer.accept_connect();
    let id = expect(peer, "BEGIN TRANSACTION ISOLATION SERIALIZABLE");
    peer.begun(id);
    let first = expect(peer, "INSERT INTO [Shop].[Orders] ([Id]: 1)");
    let second = expect(peer, "INSERT INTO [Shop].[Orders] ([Id]: 2)");
    peer.mql_ok_state(first, IN_TRANSACTION, Some(1));
    peer.mql_ok_state(second, IN_TRANSACTION, Some(1));
    let id = expect(peer, "COMMIT");
    peer.mql_ok(id, None);
    peer.drain();
}

#[tokio::test(flavor = "multi_thread")]
async fn async_a_batch_follows_the_recipe() {
    let (url, server) = serve(recipe);
    let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
    let outcomes = conn
        .batch_with(
            ["INSERT INTO [Shop].[Orders] ([Id]: 1)", "INSERT INTO [Shop].[Orders] ([Id]: 2)"],
            mnemic::Isolation::Serializable,
        )
        .await
        .unwrap();
    assert_eq!(outcomes.iter().map(mnemic::Outcome::affected_count).collect::<Vec<_>>(), [Some(1), Some(1)]);
    assert!(conn.batch(Vec::<&str>::new()).await.unwrap().is_empty());
    conn.close().await.unwrap();
    server.join().unwrap();
}

#[test]
fn blocking_a_batch_follows_the_recipe() {
    let (url, server) = serve(recipe);
    let conn = mnemic::blocking::Connection::connect_with(&config(&url)).unwrap();
    let outcomes = conn
        .batch_with(
            ["INSERT INTO [Shop].[Orders] ([Id]: 1)", "INSERT INTO [Shop].[Orders] ([Id]: 2)"],
            mnemic::Isolation::Serializable,
        )
        .unwrap();
    assert_eq!(outcomes.len(), 2);
    assert!(conn.batch(Vec::<&str>::new()).unwrap().is_empty());
    conn.close().unwrap();
    server.join().unwrap();
}

/// A batch of three whose second statement fails: the third is cancelled and the transaction rolled back.
fn stops_at_the_first_failure(peer: &mut Peer) {
    peer.accept_connect();
    let id = expect(peer, "BEGIN TRANSACTION");
    peer.begun(id);
    let ids: Vec<u32> = (1..=3).map(|n| expect(peer, &format!("INSERT INTO [Shop].[Orders] ([Id]: {n})"))).collect();
    peer.mql_ok_state(ids[0], IN_TRANSACTION, Some(1));
    peer.error_state(ids[1], IN_TRANSACTION, USER, "UNIQUE_VIOLATION");
    let cancelled = peer.expect(CANCEL);
    assert_eq!(u32::from_le_bytes(cancelled[..4].try_into().unwrap()), ids[2]);
    let rollback = expect(peer, "ROLLBACK");
    peer.error_state(ids[2], IN_TRANSACTION, 3, "CANCELLED");
    peer.mql_ok(rollback, None);
    peer.drain();
}

#[tokio::test(flavor = "multi_thread")]
async fn async_a_batch_stops_at_its_first_failure() {
    let (url, server) = serve(stops_at_the_first_failure);
    let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
    let statements: Vec<String> = (1..=3).map(|n| format!("INSERT INTO [Shop].[Orders] ([Id]: {n})")).collect();
    let failure = conn.batch(statements).await.unwrap_err();
    let Error::Batch(batch) = &failure else {
        panic!("a batch failure names its step: {failure:?}");
    };
    assert_eq!((batch.step(), batch.outcomes().len()), (BatchStep::Statement(1), 1));
    assert_eq!(failure.code(), Some("UNIQUE_VIOLATION"));
    conn.ping().await.unwrap();
    conn.close().await.unwrap();
    server.join().unwrap();
}

#[test]
fn blocking_a_batch_stops_at_its_first_failure() {
    let (url, server) = serve(stops_at_the_first_failure);
    let conn = mnemic::blocking::Connection::connect_with(&config(&url)).unwrap();
    let statements: Vec<String> = (1..=3).map(|n| format!("INSERT INTO [Shop].[Orders] ([Id]: {n})")).collect();
    let failure = conn.batch(statements).unwrap_err();
    assert!(matches!(&failure, Error::Batch(b) if b.step() == BatchStep::Statement(1)), "{failure:?}");
    conn.close().unwrap();
    server.join().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_batch_refuses_a_statement_before_sending_anything() {
    let seen = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&seen);
    let (url, server) = serve(move |peer| {
        peer.accept_connect();
        while let Some((opcode, _)) = peer.read() {
            if opcode == EXECUTE {
                counted.fetch_add(1, Ordering::Relaxed);
            }
        }
    });
    let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
    let bad = mnemic::Statement::new("INSERT INTO [Shop].[Orders] ([V]: @v)").bind("v", &vec![f32::NAN]);
    let failure = conn.batch([mnemic::Statement::new("FROM [Shop].[Orders]"), bad]).await.unwrap_err();
    assert!(matches!(&failure, Error::Batch(b) if b.step() == BatchStep::Statement(1)), "{failure:?}");
    conn.close().await.unwrap();
    server.join().unwrap();
    assert_eq!(seen.load(Ordering::Relaxed), 0, "nothing of a refused batch is sent");
}

/// Counts the statements that arrive, answering each, so that one the client should not have sent holds nothing up.
fn counting(seen: &Arc<AtomicUsize>) -> impl FnOnce(&mut Peer) + Send + 'static {
    let counted = Arc::clone(seen);
    move |peer| {
        peer.accept_connect();
        while let Some((opcode, body)) = peer.read() {
            if opcode == EXECUTE {
                counted.fetch_add(1, Ordering::Relaxed);
                let id = u32::from_le_bytes(body[..4].try_into().unwrap());
                peer.mql_ok_state(id, IN_TRANSACTION, None);
            }
        }
    }
}

/// A batch whose third statement no frame can hold, and that it was refused there with nothing sent.
fn too_long() -> [String; 3] {
    ["INSERT 1".to_owned(), "INSERT 2".to_owned(), format!("INSERT '{}'", "x".repeat(16 << 20))]
}

fn assert_too_long(failure: &Error, seen: &AtomicUsize) {
    let Error::Batch(failed) = failure else { panic!("{failure:?}") };
    assert!(matches!(failed.error(), Error::Refused(_)), "{:?}", failed.error());
    assert_eq!((failed.step(), failed.outcomes().len()), (BatchStep::Statement(2), 0));
    assert_eq!(seen.load(Ordering::Relaxed), 0, "nothing of a refused batch is sent, so nothing is waited for");
}

#[tokio::test(flavor = "multi_thread")]
async fn async_a_batch_with_a_statement_too_long_for_a_frame_sends_nothing() {
    let seen = Arc::new(AtomicUsize::new(0));
    let (url, server) = serve(counting(&seen));
    let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
    let failure = conn.batch(too_long()).await.unwrap_err();
    conn.close().await.unwrap();
    server.join().unwrap();
    assert_too_long(&failure, &seen);
}

#[test]
fn blocking_a_batch_with_a_statement_too_long_for_a_frame_sends_nothing() {
    let seen = Arc::new(AtomicUsize::new(0));
    let (url, server) = serve(counting(&seen));
    let conn = mnemic::blocking::Connection::connect_with(&config(&url)).unwrap();
    let failure = conn.batch(too_long()).unwrap_err();
    conn.close().unwrap();
    server.join().unwrap();
    assert_too_long(&failure, &seen);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_the_work_catches_decides_nothing() {
    let (url, server) = serve(|peer| {
        peer.accept_connect();
        let id = expect(peer, "BEGIN TRANSACTION");
        peer.begun(id);
        let id = expect(peer, "COMMIT");
        peer.mql_ok(id, None);
        peer.drain();
    });
    let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
    conn.transaction(fast(), async |tx| -> mnemic::Result<()> {
        let bad = mnemic::Statement::new("INSERT INTO [Shop].[Orders] ([V]: @v)").bind("v", &vec![f32::NAN]);
        assert!(matches!(tx.execute(bad).await, Err(Error::Refused(_))));
        Ok(())
    })
    .await
    .unwrap();
    conn.close().await.unwrap();
    server.join().unwrap();
}

/// One attempt whose statement meets a conflict and whose session the server ends right after it: no `ROLLBACK`
/// follows, since the session's end rolled the transaction back, and nothing runs again on the ended connection.
fn conflict_then_session_end(peer: &mut Peer) {
    peer.accept_connect();
    let id = expect(peer, "BEGIN TRANSACTION");
    peer.begun(id);
    let id = expect(peer, "UPDATE [Shop].[Orders] SET ([Qty]: 2)");
    peer.error_then_terminate(id, IN_TRANSACTION, CONFLICT, "TX_CONFLICT_FWW");
    assert!(peer.read().is_none(), "nothing is sent once the session ended");
}

#[tokio::test(flavor = "multi_thread")]
async fn async_a_retryable_error_the_session_ended_after_is_reported_without_a_rollback() {
    for caught in [true, false] {
        let (url, server) = serve(conflict_then_session_end);
        let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
        let runs = AtomicUsize::new(0);
        let failure = conn
            .transaction(fast(), async |tx| -> mnemic::Result<()> {
                runs.fetch_add(1, Ordering::Relaxed);
                match (caught, tx.execute("UPDATE [Shop].[Orders] SET ([Qty]: 2)").await) {
                    (false, Err(e)) => Err(e),
                    _ => Ok(()),
                }
            })
            .await
            .unwrap_err();
        assert_eq!(failure.code(), Some("TX_CONFLICT_FWW"), "caught {caught}: {failure:?}");
        assert_eq!(runs.load(Ordering::Relaxed), 1);
        conn.close().await.unwrap();
        server.join().unwrap();
    }
}

#[test]
fn blocking_a_retryable_error_the_session_ended_after_is_reported_without_a_rollback() {
    for caught in [true, false] {
        let (url, server) = serve(conflict_then_session_end);
        let conn = mnemic::blocking::Connection::connect_with(&config(&url)).unwrap();
        let mut runs = 0;
        let failure = conn
            .transaction(fast(), |tx| -> mnemic::Result<()> {
                runs += 1;
                match (caught, tx.execute("UPDATE [Shop].[Orders] SET ([Qty]: 2)")) {
                    (false, Err(e)) => Err(e),
                    _ => Ok(()),
                }
            })
            .unwrap_err();
        assert_eq!(failure.code(), Some("TX_CONFLICT_FWW"), "caught {caught}: {failure:?}");
        assert_eq!(runs, 1);
        conn.close().unwrap();
        server.join().unwrap();
    }
}

/// How the connection of a `ROLLBACK` ends before its answer: the end of the stream, or a notice.
#[derive(Clone, Copy, Debug)]
enum Lost {
    Stream,
    Terminated,
    Ended,
}

impl Lost {
    fn code(self) -> Option<&'static str> {
        match self {
            Self::Stream => None,
            Self::Terminated => Some("SESSION_TERMINATED"),
            Self::Ended => Some("SESSION_ENDED"),
        }
    }
}

/// The first attempt meets a conflict, and the connection ends before its `ROLLBACK` is answered.
fn conflict_then_lost_rollback(peer: &mut Peer, lost: Lost) {
    peer.accept_connect();
    let id = expect(peer, "BEGIN TRANSACTION");
    peer.begun(id);
    let id = expect(peer, "UPDATE [Shop].[Orders] SET ([Qty]: 2)");
    peer.error_state(id, IN_TRANSACTION, CONFLICT, "TX_CONFLICT_FWW");
    expect(peer, "ROLLBACK");
    match lost {
        Lost::Stream => return,
        Lost::Terminated => peer.terminate(),
        Lost::Ended => peer.end_session(),
    }
    peer.drain();
}

/// An attempt that commits.
fn update_then_commit(peer: &mut Peer) {
    peer.accept_connect();
    let id = expect(peer, "BEGIN TRANSACTION");
    peer.begun(id);
    let id = expect(peer, "UPDATE [Shop].[Orders] SET ([Qty]: 2)");
    peer.mql_ok_state(id, IN_TRANSACTION, Some(1));
    let id = expect(peer, "COMMIT");
    peer.mql_ok(id, None);
    // The pool takes its connection back.
    peer.accept_reset();
    peer.drain();
}

/// The end of a connection rolls its transaction back whether the `ROLLBACK` ran or not, so a pool's function runs again on
/// another connection to its only server, and a connection's own function fails with what ended its attempt
/// (`conventions.md#retrying-transactions`). A transaction begun by hand reports the `ROLLBACK`.
#[tokio::test(flavor = "multi_thread")]
async fn async_a_rollback_lost_with_its_connection_is_no_failed_one() {
    for lost in [Lost::Stream, Lost::Terminated, Lost::Ended] {
        let (url, server) = serve_each(2, move |nth, peer| match nth {
            0 => conflict_then_lost_rollback(peer, lost),
            _ => update_then_commit(peer),
        });
        let pool = mnemic::Pool::with_config(PoolConfig::new(config(&url))).unwrap();
        let runs = AtomicUsize::new(0);
        let ran = pool.transaction(fast(), async |tx| {
            runs.fetch_add(1, Ordering::Relaxed);
            tx.execute("UPDATE [Shop].[Orders] SET ([Qty]: 2)").await.map(drop)
        });
        ran.await.unwrap_or_else(|e| panic!("{lost:?}: {e}"));
        assert_eq!(runs.load(Ordering::Relaxed), 2, "{lost:?}");
        pool.close().await;
        server.join().unwrap();

        let (url, server) = serve(move |peer| conflict_then_lost_rollback(peer, lost));
        let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
        let ran =
            conn.transaction(fast(), async |tx| tx.execute("UPDATE [Shop].[Orders] SET ([Qty]: 2)").await.map(drop));
        let failure = ran.await.unwrap_err();
        assert!(matches!(&failure, Error::Server(e) if e.code() == "TX_CONFLICT_FWW"), "{lost:?}: {failure:?}");
        server.join().unwrap();

        let (url, server) = serve(move |peer| conflict_then_lost_rollback(peer, lost));
        let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
        let tx = conn.begin().await.unwrap();
        tx.execute("UPDATE [Shop].[Orders] SET ([Qty]: 2)").await.unwrap_err();
        let failure = tx.commit().await.unwrap_err();
        assert!(
            matches!(&failure, Error::RollbackFailed(both) if both.rollback().code() == lost.code()),
            "{failure:?}"
        );
        server.join().unwrap();
    }
}

#[test]
fn blocking_a_rollback_lost_with_its_connection_is_no_failed_one() {
    for lost in [Lost::Stream, Lost::Terminated, Lost::Ended] {
        let (url, server) = serve_each(2, move |nth, peer| match nth {
            0 => conflict_then_lost_rollback(peer, lost),
            _ => update_then_commit(peer),
        });
        let pool = mnemic::blocking::Pool::with_config(PoolConfig::new(config(&url))).unwrap();
        let mut runs = 0;
        let ran = pool.transaction(fast(), |tx| {
            runs += 1;
            tx.execute("UPDATE [Shop].[Orders] SET ([Qty]: 2)").map(drop)
        });
        ran.unwrap_or_else(|e| panic!("{lost:?}: {e}"));
        assert_eq!(runs, 2, "{lost:?}");
        pool.close();
        server.join().unwrap();

        let (url, server) = serve(move |peer| conflict_then_lost_rollback(peer, lost));
        let conn = mnemic::blocking::Connection::connect_with(&config(&url)).unwrap();
        let ran = conn.transaction(fast(), |tx| tx.execute("UPDATE [Shop].[Orders] SET ([Qty]: 2)").map(drop));
        let failure = ran.unwrap_err();
        assert!(matches!(&failure, Error::Server(e) if e.code() == "TX_CONFLICT_FWW"), "{lost:?}: {failure:?}");
        server.join().unwrap();

        let (url, server) = serve(move |peer| conflict_then_lost_rollback(peer, lost));
        let conn = mnemic::blocking::Connection::connect_with(&config(&url)).unwrap();
        let tx = conn.begin().unwrap();
        tx.execute("UPDATE [Shop].[Orders] SET ([Qty]: 2)").unwrap_err();
        let failure = tx.commit().unwrap_err();
        assert!(
            matches!(&failure, Error::RollbackFailed(both) if both.rollback().code() == lost.code()),
            "{failure:?}"
        );
        server.join().unwrap();
    }
}

/// A `COMMIT` that never ran, refused with the transaction still held, and the `ROLLBACK` that follows it failing.
fn commit_never_ran_then_rollback_fails(peer: &mut Peer) {
    peer.accept_connect();
    let id = expect(peer, "BEGIN TRANSACTION");
    peer.begun(id);
    let id = expect(peer, "COMMIT");
    peer.error_state(id, IN_TRANSACTION, TRANSIENT, "BUSY");
    let id = expect(peer, "ROLLBACK");
    peer.error_state(id, IN_TRANSACTION, 9, "INTERNAL_ERROR");
    peer.drain();
}

fn assert_rollback_failed(failure: &Error) {
    let Error::RollbackFailed(failed) = failure else {
        panic!("a written ROLLBACK that failed stops the function: {failure:?}");
    };
    assert_eq!(failed.rollback().code(), Some("INTERNAL_ERROR"));
    assert!(failed.failure().to_string().contains("BUSY"), "{failure}");
    assert_reads_the_attempt(failure, "BUSY", ErrorClass::Transient);
}

/// A failed `ROLLBACK` reports the attempt's failure with the rollback's attached, the attempt's first
/// (`conventions.md#retrying-transactions`): its server error, code, class and retryability are the attempt's, as its
/// `error.type` is, never the rollback's.
fn assert_reads_the_attempt(failure: &Error, code: &str, class: ErrorClass) {
    assert_eq!(failure.server_error().map(ServerError::code), Some(code), "{failure:?}");
    assert_eq!((failure.code(), failure.class()), (Some(code), Some(class)), "{failure:?}");
    assert_eq!(failure.is_retryable(), class.is_retryable(), "{failure:?}");
    let (kind, status) = mnemic::telemetry::error_type(failure);
    assert_eq!((kind.as_ref(), status.as_deref()), (format!("{}/{code}", class.as_str()).as_str(), Some(code)));
}

#[tokio::test(flavor = "multi_thread")]
async fn async_a_failed_rollback_after_a_commit_that_never_ran_stops_and_closes_the_connection() {
    let (url, server) = serve(commit_never_ran_then_rollback_fails);
    let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
    let runs = AtomicUsize::new(0);
    let failure = conn
        .transaction(fast(), async |_tx| -> mnemic::Result<()> {
            runs.fetch_add(1, Ordering::Relaxed);
            Ok(())
        })
        .await
        .unwrap_err();
    assert_rollback_failed(&failure);
    assert_eq!(runs.load(Ordering::Relaxed), 1);
    assert!(!conn.is_open(), "a failed ROLLBACK closes the connection");
    server.join().unwrap();
}

#[test]
fn blocking_a_failed_rollback_after_a_commit_that_never_ran_stops_and_closes_the_connection() {
    let (url, server) = serve(commit_never_ran_then_rollback_fails);
    let conn = mnemic::blocking::Connection::connect_with(&config(&url)).unwrap();
    let mut runs = 0;
    let failure = conn
        .transaction(fast(), |_tx| -> mnemic::Result<()> {
            runs += 1;
            Ok(())
        })
        .unwrap_err();
    assert_rollback_failed(&failure);
    assert_eq!(runs, 1);
    assert!(!conn.is_open(), "a failed ROLLBACK closes the connection");
    server.join().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_statement_dropped_before_it_was_written_keeps_nothing_from_committing() {
    // The statements fill the pending window, so one more waits to be written: dropped there, it is withdrawn and
    // never reaches the server, and the transaction commits.
    const WINDOW: usize = 64;
    const UPDATE: &str = "UPDATE [Shop].[Orders] SET ([Qty]: 2)";
    let (dropped, wait_for_drop) = std::sync::mpsc::channel::<()>();
    let (url, server) = serve(move |peer| {
        peer.accept_connect();
        let id = expect(peer, "BEGIN TRANSACTION");
        peer.begun(id);
        let ids: Vec<u32> = (0..WINDOW).map(|_| expect(peer, UPDATE)).collect();
        wait_for_drop.recv().unwrap();
        for id in ids {
            peer.mql_ok_state(id, IN_TRANSACTION, Some(1));
        }
        let id = expect(peer, "COMMIT");
        peer.mql_ok(id, None);
        peer.drain();
    });
    let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
    conn.transaction(fast(), async |tx| -> mnemic::Result<()> {
        let mut cx = Context::from_waker(Waker::noop());
        let mut written: Vec<_> = (0..WINDOW).map(|_| Box::pin(tx.execute(UPDATE))).collect();
        for statement in &mut written {
            assert!(statement.as_mut().poll(&mut cx).is_pending());
        }
        let mut waiting = Box::pin(tx.execute(UPDATE));
        assert!(waiting.as_mut().poll(&mut cx).is_pending());
        drop(waiting);
        dropped.send(()).unwrap();
        for statement in written {
            statement.await?;
        }
        Ok(())
    })
    .await
    .unwrap();
    conn.close().await.unwrap();
    server.join().unwrap();
}

/// A session that runs what it reads, whatever is cancelled: each `BEGIN` begins another transaction, a later one after a
/// while, `BAD` is a read that fails and leaves the transaction as it was, `FAILS` a write that meets a conflict, every
/// `conflict`th `COMMIT` meets one too, and the `lost`th ends the connection, none of either for 0.
fn session(peer: &mut Peer, conflict: usize, lost: usize) {
    peer.accept_connect();
    let (mut state, mut begun, mut commits) = (0, 0, 0);
    while let Some((opcode, body)) = peer.read() {
        if opcode != EXECUTE {
            continue;
        }
        let (id, text) = support::statement_of(&body);
        match text.split(' ').next().unwrap() {
            "BEGIN" => {
                if begun > 0 {
                    std::thread::sleep(Duration::from_millis(20));
                }
                begun += 1;
                state = IN_TRANSACTION;
                peer.begun_as(id, transaction(begun));
            }
            "COMMIT" => {
                (state, commits) = (0, commits + 1);
                if commits == lost {
                    return;
                } else if conflict > 0 && commits % conflict == 0 {
                    peer.error_state(id, state, CONFLICT, "TX_CONFLICT_FWW");
                } else {
                    peer.mql_ok_state(id, state, None);
                }
            }
            "ROLLBACK" => {
                state = 0;
                peer.mql_ok_state(id, state, None);
            }
            "BAD" => peer.error_state(id, state, VALIDATION, "UNKNOWN_FIELD"),
            "FAILS" => peer.error_state(id, state, CONFLICT, "TX_CONFLICT_FWW"),
            _ => peer.mql_ok_state(id, state, Some(1)),
        }
    }
}

/// The identity of the `n`th transaction a [`session`] begins.
fn transaction(n: u8) -> mnemic::Uuid {
    mnemic::Uuid::from_bytes([n; 16])
}

/// A failed read leaves a transaction that a `COMMIT` behind it would commit, and a `BEGIN` behind that would leave open.
const BEHIND_A_FAILED_READ: [&str; 5] = ["INSERT", "BAD", "COMMIT", "BEGIN TRANSACTION", "INSERT"];

#[tokio::test]
async fn async_a_stopped_batch_leaves_no_transaction_open() {
    let (url, server) = serve(|peer| session(peer, 0, 0));
    let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
    let error = conn.batch(BEHIND_A_FAILED_READ).await.unwrap_err();
    assert!(matches!(&error, Error::Batch(batch) if batch.step() == BatchStep::Statement(1)), "{error:?}");
    let next = conn.execute("UPDATE").await.unwrap();
    assert!(next.session_state().is_empty(), "the next statement ran in {:?}", next.session_state());
    conn.close().await.unwrap();
    server.join().unwrap();
}

#[test]
fn blocking_a_stopped_batch_leaves_no_transaction_open() {
    let (url, server) = serve(|peer| session(peer, 0, 0));
    let conn = mnemic::blocking::Connection::connect_with(&config(&url)).unwrap();
    let error = conn.batch(BEHIND_A_FAILED_READ).unwrap_err();
    assert!(matches!(&error, Error::Batch(batch) if batch.step() == BatchStep::Statement(1)), "{error:?}");
    let next = conn.execute("UPDATE").unwrap();
    assert!(next.session_state().is_empty(), "the next statement ran in {:?}", next.session_state());
    conn.close().unwrap();
    server.join().unwrap();
}

/// Batches that meet a conflict, with the `COMMIT` that meets it, how many outcomes stand before it, and whether something
/// of the batch is saved by then.
const CONFLICTS: [(&[&str], usize, usize, bool); 7] = [
    (&["INSERT", "COMMIT", "FAILS"], 0, 2, true),
    (&["INSERT", "COMMIT", "BEGIN TRANSACTION", "FAILS"], 0, 3, true),
    (&["INSERT", "COMMIT", "BEGIN TRANSACTION", "INSERT"], 2, 4, true),
    (&["INSERT", "ROLLBACK", "INSERT", "FAILS"], 0, 3, true),
    (&["INSERT", "COMMIT", "BEGIN TRANSACTION"], 1, 1, false),
    (&["INSERT", "ROLLBACK", "BEGIN TRANSACTION", "FAILS"], 0, 3, false),
    (&["INSERT", "FAILS"], 0, 1, false),
];

/// No test of the error says that the batch may run again once something of it is saved, and a transaction function whose
/// work ran it on another connection, `runs` times, ran it once.
fn assert_runs_again_only_when_nothing_is_saved(error: &Error, runs: usize, outcomes: usize, saved: bool) {
    let Error::Batch(batch) = error else { panic!("{error:?}") };
    let server = error.server_error().expect("the server's error");
    assert_eq!((batch.outcomes().len(), server.class()), (outcomes, ErrorClass::Conflict), "{error:?}");
    let retryable = [error.is_retryable(), batch.error().is_retryable(), server.is_retryable()];
    assert_eq!((retryable, runs == 1), ([!saved; 3], saved), "after {runs} runs: {error:?}");
}

#[tokio::test]
async fn async_a_batch_of_which_something_is_saved_never_runs_again() {
    for (batch, conflict, outcomes, saved) in CONFLICTS {
        let (url, server) = serve(move |peer| session(peer, conflict, 0));
        let (other, others) = serve(|peer| session(peer, 0, 0));
        let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
        let function = mnemic::Connection::connect_with(&config(&other)).await.unwrap();
        let runs = AtomicUsize::new(0);
        let failed = function.transaction(fast(), async |_| {
            runs.fetch_add(1, Ordering::Relaxed);
            conn.batch(batch.iter().copied()).await
        });
        assert_runs_again_only_when_nothing_is_saved(&failed.await.unwrap_err(), runs.into_inner(), outcomes, saved);
        conn.close().await.unwrap();
        function.close().await.unwrap();
        server.join().unwrap();
        others.join().unwrap();
    }
}

#[test]
fn blocking_a_batch_of_which_something_is_saved_never_runs_again() {
    for (batch, conflict, outcomes, saved) in CONFLICTS {
        let (url, server) = serve(move |peer| session(peer, conflict, 0));
        let (other, others) = serve(|peer| session(peer, 0, 0));
        let conn = mnemic::blocking::Connection::connect_with(&config(&url)).unwrap();
        let function = mnemic::blocking::Connection::connect_with(&config(&other)).unwrap();
        let mut runs = 0;
        let failed = function.transaction(fast(), |_| {
            runs += 1;
            conn.batch(batch.iter().copied())
        });
        assert_runs_again_only_when_nothing_is_saved(&failed.unwrap_err(), runs, outcomes, saved);
        conn.close().unwrap();
        function.close().unwrap();
        server.join().unwrap();
        others.join().unwrap();
    }
}

/// Statements of a transaction by hand whose `COMMIT` then gets no answer, which of their `COMMIT`s that is, and the
/// transaction it was sent into, if any.
const BY_HAND: [(&[&str], usize, Option<u8>); 4] = [
    (&["INSERT"], 1, Some(1)),
    (&["INSERT", "COMMIT", "BEGIN TRANSACTION", "INSERT"], 2, Some(2)),
    (&["ROLLBACK", "BEGIN TRANSACTION"], 1, Some(2)),
    (&["INSERT", "COMMIT"], 2, None),
];

fn assert_names(error: &Error, sent_into: Option<u8>) {
    match (error, sent_into) {
        (Error::TransactionOutcomeUnknown(unknown), Some(n)) => assert_eq!(unknown.transaction_id(), transaction(n)),
        (Error::Connection(_), None) => {}
        _ => panic!("a COMMIT sent into {sent_into:?} failed with {error:?}"),
    }
}

#[tokio::test]
async fn async_a_commit_by_hand_names_the_transaction_it_was_sent_into() {
    for (statements, lost, sent_into) in BY_HAND {
        let (url, server) = serve(move |peer| session(peer, 0, lost));
        let conn = mnemic::Connection::connect_with(&config(&url).with_unknown_commit_outcomes(true)).await.unwrap();
        let tx = conn.begin().await.unwrap();
        for statement in statements {
            tx.execute(*statement).await.unwrap();
        }
        assert_names(&tx.commit().await.unwrap_err(), sent_into);
        server.join().unwrap();
    }
}

#[test]
fn blocking_a_commit_by_hand_names_the_transaction_it_was_sent_into() {
    for (statements, lost, sent_into) in BY_HAND {
        let (url, server) = serve(move |peer| session(peer, 0, lost));
        let conn =
            mnemic::blocking::Connection::connect_with(&config(&url).with_unknown_commit_outcomes(true)).unwrap();
        let tx = conn.begin().unwrap();
        for statement in statements {
            tx.execute(*statement).unwrap();
        }
        assert_names(&tx.commit().unwrap_err(), sent_into);
        server.join().unwrap();
    }
}
