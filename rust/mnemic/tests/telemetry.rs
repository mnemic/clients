// SPDX-License-Identifier: Apache-2.0

//! The telemetry hooks (`conventions.md#telemetry`): each operation named by its leading keyword as the statement
//! writes it, a batch of two or more as `BATCH` and their shared keyword with its size, a batch of one as its
//! statement and an empty one as `BATCH` of size 0; spans named by the operation and its target; and every failure
//! by the `error.type` vocabulary, from the paths that produce them.

mod support;

use std::borrow::Cow;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mnemic::telemetry::{
    Operation, OperationRecord, PoolInfo, PoolRecord, PoolStatsSource, Telemetry, batch_name, batch_text, error_type,
    leading_keyword,
};
use mnemic::{Config, Error, PoolConfig, Statement};
use support::serve;

#[test]
fn operations_are_named_by_their_leading_keyword_as_written() {
    for (text, name) in [
        ("FROM [Shop].[Orders]", Some("FROM")),
        ("  insert INTO [A].[B] ([Id]: 1)", Some("insert")),
        ("-- a comment\n\tBEGIN TRANSACTION", Some("BEGIN")),
        ("-- a comment a carriage return ends\rCOMMIT", Some("COMMIT")),
        ("/* outer /* inner */ still */Update [A].[B] SET ([N]: 1)", Some("Update")),
        ("/* /* */ FROM */ insert INTO [A].[B] ([Id]: 1)", Some("insert")),
        ("begin_work1", Some("begin_work")),
        ("SUBSCRIBE1 TO [A].[B]", Some("SUBSCRIBE")),
        ("\t\u{b}\u{c}\r\nLIST DATABASE", Some("LIST")),
        ("\u{3000}LIST DATABASE", None),
        ("\u{a0}FROM [A].[B]", None),
        ("\u{85}FROM [A].[B]", None),
        ("-- a line separator ends no comment\u{2028}FROM [A].[B]", None),
        ("1 FROM [A].[B]", None),
        ("(FROM [A].[B])", None),
        ("[FROM] x", None),
        ("-- FROM [A].[B]", None),
        ("/* never closed", None),
        ("", None),
    ] {
        assert_eq!(leading_keyword(text), name, "{text:?}");
    }
    let one = ["UPDATE [A].[B] SET ([N]: 1)"];
    assert_eq!(batch_name(&one), (Some(Cow::Borrowed("UPDATE")), None));
    let same = ["INSERT INTO [A].[B] ([Id]: 1)", "INSERT INTO [A].[B] ([Id]: 1)"];
    assert_eq!(batch_name(&same), (Some(Cow::Owned("BATCH INSERT".to_owned())), Some(2)));
    assert_eq!(batch_text(&same).as_deref(), Some("INSERT INTO [A].[B] ([Id]: 1)"));
    let mixed = ["INSERT INTO [A].[B] ([Id]: 1)", "insert INTO [A].[B] ([Id]: 2)"];
    assert_eq!(batch_name(&mixed), (Some(Cow::Borrowed("BATCH")), Some(2)));
    assert_eq!(batch_text(&mixed).as_deref(), Some("INSERT INTO [A].[B] ([Id]: 1); insert INTO [A].[B] ([Id]: 2)"));
    assert_eq!(batch_name(&[]), (Some(Cow::Borrowed("BATCH")), Some(0)));
    assert_eq!(batch_text(&[]), None);
}

#[test]
fn spans_are_named_by_the_operation_and_its_target() {
    let operation = |name: Option<&'static str>, namespace: Option<&'static str>, address: &'static str| Operation {
        name: name.map(Cow::Borrowed),
        batch_size: None,
        namespace,
        server_address: address,
        server_port: 5150,
        text: None,
    };
    assert_eq!(operation(Some("INSERT"), Some("shop"), "h").span_name(), "INSERT shop");
    assert_eq!(operation(Some("LIST"), None, "h").span_name(), "LIST h:5150");
    assert_eq!(operation(None, Some("shop"), "h").span_name(), "shop");
    assert_eq!(operation(None, None, "h").span_name(), "h:5150");
    assert_eq!(operation(None, None, "").span_name(), "mnemic");
}

/// An operation's span name, batch size, `error.type` and status code.
type Summary = (String, Option<usize>, Option<String>, Option<String>);

/// An operation as a test reads it back.
#[derive(Clone, Debug, PartialEq)]
struct Recorded {
    span: String,
    name: Option<String>,
    batch_size: Option<usize>,
    text: Option<String>,
    error_type: Option<String>,
    status_code: Option<String>,
}

#[derive(Default)]
struct Recorder {
    ops: Arc<Mutex<Vec<Recorded>>>,
    pool: Arc<Mutex<Vec<String>>>,
    stats: Arc<Mutex<Option<PoolStatsSource>>>,
}

struct Op {
    recorded: Recorded,
    ops: Arc<Mutex<Vec<Recorded>>>,
}

impl OperationRecord for Op {
    fn end(mut self: Box<Self>, error: Option<&Error>) {
        if let Some(error) = error {
            let (kind, code) = error_type(error);
            self.recorded.error_type = Some(kind.into_owned());
            self.recorded.status_code = code;
        }
        self.ops.lock().unwrap().push(self.recorded.clone());
    }
}

struct PoolOps(Arc<Mutex<Vec<String>>>);

impl PoolRecord for PoolOps {
    fn connection_created(&self, _: Duration) {
        self.0.lock().unwrap().push("created".into());
    }
    fn lease_waited(&self, _: Duration) {
        self.0.lock().unwrap().push("waited".into());
    }
    fn lease_used(&self, _: Duration) {
        self.0.lock().unwrap().push("used".into());
    }
    fn lease_timed_out(&self) {
        self.0.lock().unwrap().push("timed out".into());
    }
}

impl Telemetry for Recorder {
    fn operation(&self, operation: &Operation<'_>) -> Box<dyn OperationRecord> {
        Box::new(Op {
            recorded: Recorded {
                span: operation.span_name(),
                name: operation.name.as_deref().map(str::to_owned),
                batch_size: operation.batch_size,
                text: operation.text.as_deref().map(str::to_owned),
                error_type: None,
                status_code: None,
            },
            ops: Arc::clone(&self.ops),
        })
    }

    fn pool(&self, pool: &PoolInfo, stats: PoolStatsSource) -> Box<dyn PoolRecord> {
        self.pool.lock().unwrap().push(pool.name.clone());
        *self.stats.lock().unwrap() = Some(stats);
        Box::new(PoolOps(Arc::clone(&self.pool)))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn statements_and_batches_are_operations_and_failures_name_their_type() {
    let (url, server) = serve(|peer| {
        peer.accept_connect();
        let (id, _) = peer.statement();
        peer.mql_ok(id, Some(1));
        let (id, _) = peer.statement();
        peer.error(id, 2, "TX_CONFLICT_FWW");
        // A batch of two INSERTs.
        let (id, _) = peer.statement();
        peer.begun(id);
        let ids = [peer.statement().0, peer.statement().0];
        for id in ids {
            peer.mql_ok_state(id, 0x01, Some(1));
        }
        let (id, _) = peer.statement();
        peer.mql_ok(id, None);
        // A batch of one.
        let (id, _) = peer.statement();
        peer.begun(id);
        let (id, _) = peer.statement();
        peer.mql_ok_state(id, 0x01, Some(1));
        let (id, _) = peer.statement();
        peer.mql_ok(id, None);
        peer.drain();
    });
    let recorder = Recorder::default();
    let ops = Arc::clone(&recorder.ops);
    let conn = mnemic::Connection::connect_with(&Config::parse(&url).unwrap().with_telemetry(recorder)).await.unwrap();
    conn.execute("insert INTO [Shop].[Orders] ([Id]: @id)").await.unwrap();
    conn.execute("UPDATE [Shop].[Orders] SET ([Qty]: 1)").await.unwrap_err();
    conn.batch(["INSERT INTO [A].[B] ([Id]: 1)", "INSERT INTO [A].[B] ([Id]: 2)"]).await.unwrap();
    conn.batch(["DELETE FROM [A].[B]"]).await.unwrap();
    conn.batch(Vec::<&str>::new()).await.unwrap();
    let bad = Statement::new("FROM [A].[B] WHERE [V] = @v").bind("v", &vec![f32::NAN]);
    conn.execute(bad).await.unwrap_err();
    conn.close().await.unwrap();
    server.join().unwrap();

    let ops = ops.lock().unwrap().clone();
    let summary: Vec<Summary> =
        ops.iter().map(|o| (o.span.clone(), o.batch_size, o.error_type.clone(), o.status_code.clone())).collect();
    let row = |span: &str, size: Option<usize>, kind: Option<&str>, code: Option<&str>| {
        (span.to_owned(), size, kind.map(str::to_owned), code.map(str::to_owned))
    };
    assert_eq!(
        summary,
        [
            row("insert shop", None, None, None),
            row("UPDATE shop", None, Some("Conflict/TX_CONFLICT_FWW"), Some("TX_CONFLICT_FWW")),
            row("BATCH INSERT shop", Some(2), None, None),
            row("DELETE shop", None, None, None),
            row("BATCH shop", Some(0), None, None),
            row("FROM shop", None, Some("Refused"), None),
        ]
    );
    assert_eq!(ops[0].text.as_deref(), Some("insert INTO [Shop].[Orders] ([Id]: @id)"));
    assert_eq!(ops[2].text.as_deref(), Some("INSERT INTO [A].[B] ([Id]: 1); INSERT INTO [A].[B] ([Id]: 2)"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lapsed_grace_is_a_timeout_and_an_exhausted_pool_is_pool_exhausted() {
    let (url, server) = serve(|peer| {
        peer.accept_connect();
        peer.statement();
        peer.expect(support::CANCEL);
        peer.drain();
    });
    let recorder = Recorder::default();
    let ops = Arc::clone(&recorder.ops);
    let pool_ops = Arc::clone(&recorder.pool);
    let stats = Arc::clone(&recorder.stats);
    let config = Config::parse(&url).unwrap().with_cancel_grace(Duration::from_millis(100)).with_telemetry(recorder);
    let pool = mnemic::Pool::with_config(
        PoolConfig::new(config).with_max_connections(1).with_acquire_timeout(Duration::from_millis(50)),
    )
    .unwrap();
    let lease = pool.acquire().await.unwrap();
    let slow = Statement::new("FROM [A].[B]").with_timeout(Duration::from_millis(50));
    let failure = lease.execute(slow).await.unwrap_err();
    assert!(matches!(&failure, Error::Connection(c) if c.is_timeout()), "{failure:?}");
    let exhausted = pool.execute("FROM [A].[B]").await.unwrap_err();
    assert!(matches!(exhausted, Error::PoolExhausted(_)), "{exhausted:?}");
    let source = stats.lock().unwrap().clone().unwrap();
    assert_eq!(source().map(|s| (s.used, s.max)), Some((1, 1)), "the pool's metrics read its connections");
    lease.release().await;
    pool.close().await;
    assert_eq!(source().map(|s| (s.used, s.idle)), Some((0, 0)), "a closed pool that is held is not gone");
    drop(pool);
    assert_eq!(source(), None, "a pool that is gone reads as none");
    server.join().unwrap();

    let kinds: Vec<Option<String>> = ops.lock().unwrap().iter().map(|o| o.error_type.clone()).collect();
    assert_eq!(kinds, [Some("Timeout".to_owned()), Some("PoolExhausted".to_owned())]);
    let pool_ops = pool_ops.lock().unwrap().clone();
    assert_eq!(pool_ops[0], "127.0.0.1:".to_owned() + url.rsplit(':').next().unwrap());
    assert!(pool_ops.contains(&"created".to_owned()) && pool_ops.contains(&"timed out".to_owned()), "{pool_ops:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_statements_own_timeout_is_a_timeout_and_a_dropped_one_is_cancelled() {
    let (url, server) = serve(|peer| {
        peer.accept_connect();
        for _ in 0..2 {
            let (id, _) = peer.statement();
            peer.schema(id);
            peer.expect(support::CANCEL);
            peer.end(id, false);
        }
        peer.drain();
    });
    let recorder = Recorder::default();
    let ops = Arc::clone(&recorder.ops);
    let conn = mnemic::Connection::connect_with(&Config::parse(&url).unwrap().with_telemetry(recorder)).await.unwrap();
    let slow = Statement::new("FROM [A].[B]").with_timeout(Duration::from_millis(50));
    let failure = conn.execute(slow).await.unwrap_err();
    assert!(matches!(&failure, Error::Cancelled(_)), "{failure:?}");
    let rows = conn.query("FROM [A].[B]").await.unwrap();
    drop(rows);
    conn.ping().await.unwrap();
    conn.close().await.unwrap();
    server.join().unwrap();
    let kinds: Vec<Option<String>> = ops.lock().unwrap().iter().map(|o| o.error_type.clone()).collect();
    assert_eq!(kinds, [Some("Timeout".to_owned()), Some("Cancelled".to_owned())]);
}

/// How a connection ended before the statement [`a_statement_after_its_connection_ended_reports_that_end`] runs on it.
#[derive(Clone, Copy, Debug)]
enum End {
    /// The application closed it.
    Closed,
    /// The server's stream ended.
    StreamEnded,
    /// The client faulted it on a frame the protocol forbids.
    Faulted,
    /// A `SessionTerminated` notice, and the end of the stream behind it, as the server closes the connection.
    Terminated,
    /// A `SessionTerminated` notice, and the application's close before the stream ended.
    TerminatedThenClosed,
    /// A `SessionTerminated` notice, and a frame after it, which faults the connection.
    TerminatedThenFaulted,
    /// A cancelled statement's answer did not arrive within the cancellation grace, a bound of the client's.
    GraceLapsed,
    /// A cancelled statement's rows passed the bound held until its answer says what they are.
    HeldRowsPassed,
    /// The server refused a `ResetSession`.
    ResetRefused,
}

/// The server's side of each end.
fn ending(end: End, peer: &mut support::Peer) {
    peer.accept_connect();
    match end {
        End::Closed => {}
        End::StreamEnded => return,
        End::Faulted => peer.send(0x99, &[1, 0, 0, 0]),
        End::Terminated => {
            peer.terminate();
            return;
        }
        End::TerminatedThenClosed => peer.terminate(),
        End::TerminatedThenFaulted => peer.terminate_then(0x71, &[]),
        End::GraceLapsed => {
            peer.statement();
            peer.expect(support::CANCEL);
        }
        End::HeldRowsPassed => {
            let (id, _) = peer.statement();
            peer.schema(id);
            peer.expect(support::CANCEL);
            peer.row(id, &support::order_row(1, "a row past the bound", 1));
        }
        End::ResetRefused => {
            let body = peer.expect(support::RESET);
            peer.error(u32::from_le_bytes(body[..4].try_into().unwrap()), 0, "RESET_REFUSED");
        }
    }
    peer.drain();
}

/// Waits, within a bound, until the connection no longer serves requests.
async fn until_stopped(conn: &mnemic::Connection) {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while conn.is_open() {
        assert!(std::time::Instant::now() < deadline, "the connection still serves after its end");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// A statement the client refuses because its connection had already ended reports that end, whatever ended it
/// (`conventions.md#telemetry`): the notice's class and code after a `SessionTerminated`, whatever ended the connection
/// after it, a fault included, `ProtocolFault` after the client faulted it, `Timeout` after a bound of the client's
/// closed it, and `ConnectionFailed` after any other end; one refused on a handle the application finished is
/// `Refused`.
#[tokio::test(flavor = "multi_thread")]
async fn a_statement_after_its_connection_ended_reports_that_end() {
    let terminated = (Some("Cancellation/SESSION_TERMINATED"), Some("SESSION_TERMINATED"));
    for (end, want) in [
        (End::Closed, (Some("ConnectionFailed"), None)),
        (End::StreamEnded, (Some("ConnectionFailed"), None)),
        (End::Faulted, (Some("ProtocolFault"), None)),
        (End::Terminated, terminated),
        (End::TerminatedThenClosed, terminated),
        (End::TerminatedThenFaulted, terminated),
        (End::GraceLapsed, (Some("Timeout"), None)),
        (End::HeldRowsPassed, (Some("ConnectionFailed"), None)),
        (End::ResetRefused, (Some("ConnectionFailed"), None)),
    ] {
        let (url, server) = serve(move |peer| ending(end, peer));
        let recorder = Recorder::default();
        let ops = Arc::clone(&recorder.ops);
        // Only the lapsed grace waits out a short one; the held rows pass their bound well within the default.
        let grace = if matches!(end, End::GraceLapsed) { Duration::from_millis(100) } else { Duration::from_secs(5) };
        let config =
            Config::parse(&url).unwrap().with_cancel_grace(grace).with_cancelled_rows_bytes(8).with_telemetry(recorder);
        let conn = mnemic::Connection::connect_with(&config).await.unwrap();
        let timed = || Statement::new("FROM [A].[B]").with_timeout(Duration::from_millis(50));
        match end {
            End::Closed => conn.close().await.unwrap(),
            // The frame after the notice arrives in the notice's write, so the client handles both together.
            End::StreamEnded | End::Faulted | End::TerminatedThenFaulted => until_stopped(&conn).await,
            End::Terminated => {
                until_stopped(&conn).await;
                // The stream's end follows the notice at once; give the reader the moment it takes to read it.
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            End::TerminatedThenClosed => {
                until_stopped(&conn).await;
                conn.close().await.unwrap();
            }
            End::GraceLapsed | End::HeldRowsPassed => {
                conn.execute(timed()).await.unwrap_err();
            }
            End::ResetRefused => {
                conn.reset().await.unwrap_err();
            }
        }
        assert!(!conn.is_open(), "{end:?}");
        conn.execute("FROM [A].[B]").await.unwrap_err();
        drop(conn);
        server.join().unwrap();
        let last = ops.lock().unwrap().last().cloned().unwrap();
        assert_eq!((last.error_type.as_deref(), last.status_code.as_deref()), want, "{end:?}");
    }
}

/// What the pools below are asked to run.
#[derive(Clone, Copy, Debug)]
enum OnPool {
    Execute,
    Query,
    Batch,
    Transaction,
}

/// Each operation on a pool, and the operation name its span carries.
const ON_POOL: [(OnPool, &str); 4] = [
    (OnPool::Execute, "FROM"),
    (OnPool::Query, "FROM"),
    (OnPool::Batch, "BATCH INSERT"),
    (OnPool::Transaction, "BEGIN"),
];

const BATCH: [&str; 2] = ["INSERT INTO [A].[B] ([Id]: 1)", "INSERT INTO [A].[B] ([Id]: 2)"];

async fn run_async(pool: &mnemic::Pool, on: OnPool) -> Error {
    match on {
        OnPool::Execute => pool.execute("FROM [A].[B]").await.unwrap_err(),
        OnPool::Query => pool.query("FROM [A].[B]").await.unwrap_err(),
        OnPool::Batch => pool.batch(BATCH).await.unwrap_err(),
        OnPool::Transaction => pool
            .transaction(mnemic::TransactionOptions::default(), async |_: &mnemic::Transaction<'_>| Ok::<(), Error>(()))
            .await
            .unwrap_err(),
    }
}

fn run_blocking(pool: &mnemic::blocking::Pool, on: OnPool) -> Error {
    match on {
        OnPool::Execute => pool.execute("FROM [A].[B]").unwrap_err(),
        OnPool::Query => pool.query("FROM [A].[B]").map(drop).unwrap_err(),
        OnPool::Batch => pool.batch(BATCH).unwrap_err(),
        OnPool::Transaction => pool
            .transaction(mnemic::TransactionOptions::default(), |_: &mnemic::blocking::Transaction<'_>| {
                Ok::<(), Error>(())
            })
            .unwrap_err(),
    }
}

/// The operations recorded, each by its name and `error.type`.
fn named(ops: &Mutex<Vec<Recorded>>) -> Vec<(Option<String>, Option<String>)> {
    ops.lock().unwrap().iter().map(|o| (o.name.clone(), o.error_type.clone())).collect()
}

/// What each operation of [`ON_POOL`] records with `kind`.
fn every(kind: &str) -> Vec<(Option<String>, Option<String>)> {
    ON_POOL.iter().map(|(_, name)| (Some((*name).to_owned()), Some(kind.to_owned()))).collect()
}

/// The pool every lease of which is taken, which leases no connection within its wait.
fn busy_pool(url: &str, recorder: Recorder) -> PoolConfig {
    let config = Config::parse(url).unwrap().with_telemetry(recorder);
    PoolConfig::new(config).with_max_connections(1).with_acquire_timeout(Duration::from_millis(50))
}

/// A statement, a batch and a transaction function run on a pool that leases them no connection are operations all
/// the same, with the pool's failure (`conventions.md#telemetry`): `Refused` on a pool the application closed and
/// `PoolExhausted` on one that leased none within its wait; a transaction function's is the `BEGIN TRANSACTION` it
/// never sent.
#[tokio::test(flavor = "multi_thread")]
async fn async_an_operation_on_a_pool_that_leases_no_connection_has_the_pools_failure() {
    let recorder = Recorder::default();
    let ops = Arc::clone(&recorder.ops);
    // The pool opens a connection only for a lease, so a closed one needs no server.
    let config = Config::parse("tcp://app:secret@127.0.0.1:9/shop").unwrap().with_telemetry(recorder);
    let pool = mnemic::Pool::with_config(PoolConfig::new(config)).unwrap();
    pool.close().await;
    for (on, _) in ON_POOL {
        let refused = run_async(&pool, on).await;
        assert!(matches!(refused, Error::Refused(_)), "{on:?}: {refused:?}");
    }
    assert_eq!(named(&ops), every("Refused"));

    let (url, server) = serve(|peer| {
        peer.accept_connect();
        peer.drain();
    });
    let recorder = Recorder::default();
    let ops = Arc::clone(&recorder.ops);
    let pool = mnemic::Pool::with_config(busy_pool(&url, recorder)).unwrap();
    let lease = pool.acquire().await.unwrap();
    for (on, _) in ON_POOL {
        let exhausted = run_async(&pool, on).await;
        assert!(matches!(exhausted, Error::PoolExhausted(_)), "{on:?}: {exhausted:?}");
    }
    lease.release().await;
    pool.close().await;
    server.join().unwrap();
    assert_eq!(named(&ops), every("PoolExhausted"));
}

#[test]
fn blocking_an_operation_on_a_pool_that_leases_no_connection_has_the_pools_failure() {
    let recorder = Recorder::default();
    let ops = Arc::clone(&recorder.ops);
    let config = Config::parse("tcp://app:secret@127.0.0.1:9/shop").unwrap().with_telemetry(recorder);
    let pool = mnemic::blocking::Pool::with_config(PoolConfig::new(config)).unwrap();
    pool.close();
    for (on, _) in ON_POOL {
        let refused = run_blocking(&pool, on);
        assert!(matches!(refused, Error::Refused(_)), "{on:?}: {refused:?}");
    }
    assert_eq!(named(&ops), every("Refused"));

    let (url, server) = serve(|peer| {
        peer.accept_connect();
        peer.drain();
    });
    let recorder = Recorder::default();
    let ops = Arc::clone(&recorder.ops);
    let pool = mnemic::blocking::Pool::with_config(busy_pool(&url, recorder)).unwrap();
    let lease = pool.acquire().unwrap();
    for (on, _) in ON_POOL {
        let exhausted = run_blocking(&pool, on);
        assert!(matches!(exhausted, Error::PoolExhausted(_)), "{on:?}: {exhausted:?}");
    }
    lease.release();
    pool.close();
    server.join().unwrap();
    assert_eq!(named(&ops), every("PoolExhausted"));
}
