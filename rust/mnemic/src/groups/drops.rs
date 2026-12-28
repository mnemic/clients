// SPDX-License-Identifier: Apache-2.0

//! A future of the pool dropped at every place it waits leaves nothing behind: no place in a pool taken, no call the rules
//! still wait for, no transaction on a connection that goes back to the pool, and no write forgotten.

use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use mnemic_kit::{Json, json};

use super::faults::{heavy, only_reads, stale, started, started_with_short_times, until, writes};
use super::scenarios::{Play, outcome};
use crate::address::Reads;
use crate::statement::Statement;
use crate::transaction::TransactionOptions;
use crate::{Error, Pool, Transaction};

type Call = Pin<Box<dyn Future<Output = ()>>>;

/// When a future is dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Drops {
    /// As soon as it waits for the n-th time.
    Waiting,
    /// Once it was woken from its n-th wait, before it could take what it was woken for.
    Woken,
}

/// Polls a call until it waited `waits` times and drops it. Returns whether it completed before.
async fn dropped(mut call: Call, waits: usize, drops: Drops) -> bool {
    let mut left = waits;
    poll_fn(|cx| {
        if left == 0 {
            return Poll::Ready(false);
        }
        if call.as_mut().poll(cx).is_ready() {
            return Poll::Ready(true);
        }
        left -= 1;
        if left == 0 && drops == Drops::Waiting { Poll::Ready(false) } else { Poll::Pending }
    })
    .await
}

/// Drops the call at each of its waits, on a pool of its own with one place for each server, until it completes three times
/// in a row. Once the word `write` arrived at `a` this many `times`, something may have been saved.
fn at_every_wait(scenario: &Json, (write, times): (&str, usize), call: impl Fn(Pool) -> Call) {
    let _heavy = heavy();
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    for drops in [Drops::Waiting, Drops::Woken] {
        let (mut completed, mut waits) = (0, 0);
        while completed < 3 {
            waits += 1;
            assert!(waits < 200, "the call never completes");
            let play = started(scenario);
            let what = || format!("{drops:?} {waits}: {}", play.seen());
            runtime.block_on(async {
                let pool = Pool::with_config(play.config().with_max_connections(1)).unwrap();
                completed = if dropped(call(pool.clone()), waits, drops).await { completed + 1 } else { 0 };
                until(&format!("something is left, {}", what()), || pool.is_at_rest());
                let arrived = play.received("a").iter().filter(|word| *word == write).count() >= times;
                let read = pool.query(stale("ROWS")).await;
                assert_eq!(outcome(read.err().as_ref()), "success", "{}", what());
                if arrived {
                    let read = play.declared("b").last().copied().flatten().unwrap();
                    assert_ne!(read, (5000, -1), "the write is forgotten, {}", what());
                }
                let next = tokio::time::timeout(Duration::from_secs(30), pool.execute("NEXT")).await;
                let next = next.unwrap_or_else(|_| panic!("the place is taken, {}", what()));
                assert_eq!(outcome(next.err().as_ref()), "success", "{}", what());
                until(&format!("something is left behind the next call, {}", what()), || pool.is_at_rest());
                let closed = tokio::time::timeout(Duration::from_secs(30), pool.close()).await;
                assert!(closed.is_ok(), "the pool does not close, {}", what());
            });
            assert!(play.is_quiet(), "a connection is open after the pool closed, {}", what());
            assert_eq!(play.wrong(), Vec::<String>::new(), "{}", what());
        }
        assert!(waits > 4, "{drops:?}: the call waited only {waits} times, so little was tested");
    }
}

fn group(answers: &Json) -> Json {
    let mut answers = answers.clone();
    answers["NEXT"] = json!(["done"]);
    json!({
        "url": "tcp://app:secret@{a}/shop",
        "asksItself": true,
        "servers": {"a": {"tells": writes(), "answers": answers}, "b": {"tells": only_reads()}}
    })
}

#[test]
fn a_statement() {
    at_every_wait(&group(&json!({"WORK": [{"waitMs": 2}, "done"]})), ("WORK", 1), |pool| {
        Box::pin(async move { drop(pool.execute("WORK").await.unwrap()) })
    });
}

#[test]
fn a_statement_that_is_sent_again() {
    // The first answer says that nothing was saved.
    let answers = json!({"WORK": [["Transient/BUSY, nothing in doubt"], ["(close)"], ["done"]]});
    at_every_wait(&group(&answers), ("WORK", 2), |pool| Box::pin(async move { drop(pool.execute("WORK").await) }));
}

#[test]
fn a_query_and_its_rows() {
    let answers = json!({"WORK": ["schema", "row", {"waitMs": 2}, "row", "end of rows"]});
    at_every_wait(&group(&answers), ("WORK", 1), |pool| {
        Box::pin(async move {
            let mut rows = pool.query("WORK").await.unwrap();
            while let Some(row) = rows.next().await {
                row.unwrap();
            }
        })
    });
}

#[test]
fn a_lease() {
    at_every_wait(&group(&json!({})), ("COMMIT", 1), |pool| {
        Box::pin(async move {
            let lease = pool.acquire().await.unwrap();
            lease.execute("BEGIN").await.unwrap();
            lease.execute("WORK").await.unwrap();
            lease.release().await;
        })
    });
}

#[test]
fn a_transaction_begun_by_hand() {
    at_every_wait(&group(&json!({})), ("COMMIT", 1), |pool| {
        Box::pin(async move {
            let lease = pool.acquire().await.unwrap();
            let transaction = lease.begin().await.unwrap();
            transaction.execute("WORK").await.unwrap();
            transaction.commit().await.unwrap();
        })
    });
}

fn transaction(pool: Pool) -> Call {
    Box::pin(async move {
        let work = async |tx: &Transaction<'_>| {
            tx.execute("WORK").await?;
            tx.execute("WORK").await?;
            Ok::<_, Error>(())
        };
        drop(pool.transaction(TransactionOptions::default(), work).await);
    })
}

#[test]
fn a_transaction_function() {
    at_every_wait(&group(&json!({})), ("COMMIT", 1), transaction);
}

#[test]
fn a_transaction_function_that_asks_about_its_commit() {
    let answers = json!({
        "COMMIT": ["(close)"],
        "SHOW": [["(close)"], ["schema of an outcome", "running", "end of rows"], ["schema of an outcome", "committed", "end of rows"]]
    });
    at_every_wait(&group(&answers), ("COMMIT", 1), transaction);
}

/// The server refuses the first run, and the `ROLLBACK` after it is lost with its connection. The time the caller gave holds
/// for every wait of it, which the timer beside each of them must not outlive.
#[test]
fn a_transaction_function_with_a_time_that_runs_again() {
    let answers = json!({
        "WORK": [["Transient/BUSY, nothing in doubt"], [{"waitMs": 2}, "done"]],
        "ROLLBACK": ["(close)"]
    });
    at_every_wait(&group(&answers), ("COMMIT", 1), |pool| {
        Box::pin(async move {
            let options = TransactionOptions::default().with_timeout(Duration::from_secs(20));
            let work = async |tx: &Transaction<'_>| tx.execute("WORK").await.map(drop);
            pool.transaction(options, work).await.unwrap();
        })
    });
}

/// The answer to the `COMMIT` says itself that its outcome is in doubt, on a connection that goes on.
#[test]
fn a_transaction_function_whose_commit_is_answered_in_doubt() {
    let answers = json!({
        "COMMIT": ["Transient/BUSY, in doubt"],
        "SHOW": ["schema of an outcome", "committed", "end of rows"]
    });
    at_every_wait(&group(&answers), ("COMMIT", 1), transaction);
}

#[test]
fn a_batch() {
    at_every_wait(&group(&json!({})), ("COMMIT", 1), |pool| {
        Box::pin(async move { drop(pool.batch(["WORK", "WORK"]).await.unwrap()) })
    });
}

#[test]
fn a_question_about_a_transaction() {
    let answers = json!({"SHOW": [["(close)"], ["schema of an outcome", "committed", "end of rows"]]});
    at_every_wait(&group(&answers), ("COMMIT", 1), |pool| {
        Box::pin(async move {
            let id = "0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13".parse().unwrap();
            drop(pool.transaction_outcome(id, Some(Duration::from_secs(1))).await.unwrap());
        })
    });
}

/// One place, held by another call which gives it back while this one waits for it: a place handed to a call that is dropped
/// before it takes it goes to the next.
#[test]
fn a_call_that_waits_for_a_place() {
    at_every_wait(&group(&json!({"WORK": [{"waitMs": 3}, "done"]})), ("none", 1), |pool| {
        Box::pin(async move {
            let other = tokio::spawn({
                let pool = pool.clone();
                async move { drop(pool.execute("WORK").await) }
            });
            drop(pool.execute("WORK").await.unwrap());
            other.await.unwrap();
        })
    });
}

/// The pool closes at every wait of a call, which ends at once and leaves no connection open.
#[test]
fn a_pool_that_closes_ends_every_call_at_every_wait() {
    let _heavy = heavy();
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let answers = json!({"COMMIT": ["(close)"], "SHOW": ["schema of an outcome", "running", "end of rows"]});
    let mut waits = 0;
    let mut completed = false;
    while !completed && waits < 60 {
        waits += 1;
        let play = started_with_short_times(&group(&answers));
        runtime.block_on(async {
            let pool = Pool::with_config(play.config()).unwrap();
            let (mut call, mut left, closing) = (transaction(pool.clone()), waits, pool.clone());
            completed = poll_fn(|cx| {
                if call.as_mut().poll(cx).is_ready() {
                    return Poll::Ready(true);
                }
                left -= 1;
                if left == 0 { Poll::Ready(false) } else { Poll::Pending }
            })
            .await;
            let close = tokio::spawn(async move { closing.close().await });
            let end = tokio::time::timeout(Duration::from_secs(30), async {
                if !completed {
                    call.await;
                }
                close.await.unwrap();
            });
            assert!(end.await.is_ok(), "{waits}: the call or the close hangs: {}", play.seen());
        });
        assert!(play.is_quiet(), "{waits}: a connection is open after the pool closed: {}", play.seen());
    }
    assert!(waits > 10, "the call waited only {waits} times");
}

fn used(play: &Arc<Play>) -> (tokio::runtime::Runtime, Pool) {
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let pool = runtime.block_on(async {
        let pool = Pool::with_config(play.config()).unwrap();
        pool.execute("WORK").await.unwrap();
        pool.query(stale("ROWS")).await.unwrap();
        pool
    });
    (runtime, pool)
}

#[test]
fn the_watches_end_with_the_last_handle() {
    let _heavy = heavy();
    let play = started(&group(&json!({})));
    let (runtime, pool) = used(&play);
    let other = pool.clone();
    drop(pool);
    std::thread::sleep(Duration::from_millis(50));
    assert!(!play.is_quiet_now(), "a handle is left, and nothing watches the servers");
    let _inside = runtime.enter();
    drop(other);
    assert!(play.is_quiet(), "{}", play.seen());
}

#[test]
fn a_runtime_that_ends_first_takes_the_watches_with_it() {
    let _heavy = heavy();
    let play = started(&group(&json!({})));
    let (runtime, pool) = used(&play);
    runtime.shutdown_timeout(Duration::from_secs(1));
    assert!(play.is_quiet(), "{}", play.seen());
    // What is left of the pool works in another runtime or says that it cannot, and does not hang.
    let other = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let ended = other.block_on(async { tokio::time::timeout(Duration::from_secs(30), pool.execute("WORK")).await });
    assert!(ended.is_ok(), "a pool without its runtime hangs");
    drop(pool);
}

/// The end of the runtime ends the watches, which is a change of the servers that nobody can be told of any more.
#[test]
fn a_runtime_that_ends_first_leaves_nothing_to_tell() {
    let _heavy = heavy();
    for threads in [0, 2] {
        for panics in [false, true] {
            let play = started(&group(&json!({})));
            let config = play.config().with_servers_changed(|_| ());
            let ended = std::thread::spawn(move || {
                let mut builder = match threads {
                    0 => tokio::runtime::Builder::new_current_thread(),
                    _ => tokio::runtime::Builder::new_multi_thread(),
                };
                // The pool outlives the runtime, also when the thread that holds both unwinds.
                let pool;
                let runtime = builder.enable_all().build().unwrap();
                pool = runtime.block_on(async {
                    let pool = Pool::with_config(config).unwrap();
                    pool.execute("WORK").await.unwrap();
                    pool.query(stale("ROWS")).await.unwrap();
                    pool
                });
                assert!(!panics, "the application's own");
                drop(runtime);
                pool.servers().len()
            });
            assert_eq!(ended.join().ok(), (!panics).then_some(2));
            assert!(play.is_quiet(), "{}", play.seen());
        }
    }
}

/// What the application gives to `tokio::spawn`, and shares between its tasks.
#[test]
fn the_futures_of_a_pool_may_move_between_threads() {
    fn sent<T: Send>(_: T) {}
    fn shared<T: Send + Sync>() {}
    fn calls(pool: &Pool) {
        sent(pool.execute(Statement::new("WORK")));
        sent(pool.query("ROWS"));
        sent(pool.subscribe("SUBSCRIBE"));
        sent(pool.batch(["WORK"]));
        sent(pool.acquire());
        sent(pool.acquire_read(Reads::ReadOnly));
        sent(pool.transaction_outcome(crate::Uuid::NIL, None));
        sent(pool.close());
    }
    let _ = calls;
    shared::<Pool>();
    shared::<crate::Rows>();
    shared::<crate::Lease>();
    shared::<crate::Subscription>();
    shared::<crate::blocking::Pool>();
    shared::<crate::blocking::Rows>();
    shared::<crate::blocking::Lease>();
    shared::<crate::KnownServer>();
    shared::<Error>();
}
