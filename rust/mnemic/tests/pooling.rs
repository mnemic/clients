// SPDX-License-Identifier: Apache-2.0

//! The pools against the scripted server, through both APIs (`conventions.md#connection-pools`): a lease whose
//! session holds state is reset before the next holder gets its connection, and a failed reset closes it at once; a
//! connection given back while a request awaits its answer is closed; a reused connection is probed; a pool whose
//! connections are all leased fails with `PoolExhausted` after its wait, while a statement the client refuses, a
//! subscription's that is no `SUBSCRIBE` included, is refused before it waits for a lease; a transaction runs again as
//! its deciding failure says (`conventions.md#retrying-transactions`), on its own lease after a retryable error while
//! the connection serves, one the work returns of its own included, and on a new lease when the connection ended
//! before `COMMIT`, after a retryable error or under a refusal the work let through, and not at all when the work fails
//! of its own after such a refusal or returns an error of a type the client cannot read, its lease reset as it goes
//! back; and a pooled subscription holds its lease until it ends.

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use mnemic::{BatchStep, Config, Error, PoolConfig, RetryPolicy, Statement, TransactionOptions};
use support::{NOT_SUBSCRIBES, PING, Peer, RESET, serve_each};

fn pool_config(url: &str) -> PoolConfig {
    PoolConfig::new(Config::parse(url).unwrap().with_connect_timeout(Duration::from_secs(10)))
        .with_max_connections(1)
        .with_acquire_timeout(Duration::from_secs(10))
}

/// One connection: a `SET` that leaves settings in the session, the reset when its lease comes back, and a statement
/// of the next lease.
fn set_then_reset(_: usize, peer: &mut Peer) {
    peer.accept_connect();
    let (id, _) = peer.statement();
    peer.mql_ok_state(id, 0x08, None);
    peer.accept_reset();
    let (id, text) = peer.statement();
    assert_eq!(text, "FROM [Shop].[Orders]");
    peer.rows(id, &[]);
    peer.drain();
}

#[tokio::test(flavor = "multi_thread")]
async fn async_a_lease_holding_state_is_reset_before_the_next_holder() {
    let (url, server) = serve_each(1, set_then_reset);
    let pool = mnemic::Pool::with_config(pool_config(&url)).unwrap();
    let lease = pool.acquire().await.unwrap();
    lease.execute("SET STATEMENT TIMEOUT '5s'").await.unwrap();
    assert!(lease.holds_session_state());
    lease.release().await;
    let lease = pool.acquire().await.unwrap();
    assert!(!lease.holds_session_state(), "the next holder gets a session like a new one");
    lease.execute("FROM [Shop].[Orders]").await.unwrap();
    lease.release().await;
    assert_eq!(pool.stats().idle, 1);
    pool.close().await;
    server.join().unwrap();
}

#[test]
fn blocking_a_lease_holding_state_is_reset_before_the_next_holder() {
    let (url, server) = serve_each(1, set_then_reset);
    let pool = mnemic::blocking::Pool::with_config(pool_config(&url)).unwrap();
    let lease = pool.acquire().unwrap();
    lease.execute("SET STATEMENT TIMEOUT '5s'").unwrap();
    lease.release();
    let lease = pool.acquire().unwrap();
    assert!(!lease.holds_session_state());
    lease.execute("FROM [Shop].[Orders]").unwrap();
    drop(lease);
    pool.close();
    server.join().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_reset_closes_the_connection_at_once() {
    let (url, server) = serve_each(2, |i, peer| {
        peer.accept_connect();
        if i == 0 {
            let (id, _) = peer.statement();
            peer.mql_ok_state(id, 0x08, None);
            let body = peer.expect(RESET);
            let id = u32::from_le_bytes(body[..4].try_into().unwrap());
            peer.error(id, 9, "INTERNAL_ERROR");
            assert!(peer.read().is_none(), "nothing more is sent on a connection whose reset failed");
        } else {
            let (id, _) = peer.statement();
            peer.mql_ok(id, None);
            peer.drain();
        }
    });
    let pool = mnemic::Pool::with_config(pool_config(&url)).unwrap();
    let lease = pool.acquire().await.unwrap();
    lease.execute("SET STATEMENT TIMEOUT '5s'").await.unwrap();
    lease.release().await;
    assert_eq!(pool.stats().idle, 0, "the connection whose reset failed left the pool");
    pool.execute("FROM [Shop].[Orders]").await.unwrap();
    pool.close().await;
    server.join().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_connection_given_back_while_a_request_awaits_its_answer_is_closed() {
    let (url, server) = serve_each(1, |_, peer| {
        peer.accept_connect();
        let (id, _) = peer.statement();
        peer.schema(id);
        assert!(peer.read().is_none(), "the connection is closed, not handed on");
    });
    let pool = mnemic::Pool::with_config(pool_config(&url)).unwrap();
    let lease = pool.acquire().await.unwrap();
    let rows = lease.query("FROM [Shop].[Orders]").await.unwrap();
    lease.release().await;
    assert_eq!((pool.stats().idle, pool.stats().used), (0, 0));
    drop(rows);
    pool.close().await;
    server.join().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reused_connection_is_probed_and_an_exhausted_pool_fails_after_its_wait() {
    let (url, server) = serve_each(1, |_, peer| {
        peer.accept_connect();
        let (opcode, echo) = peer.read().unwrap();
        assert_eq!(opcode, PING, "the reused connection is probed before it is leased");
        peer.send(0x71, &echo);
        peer.drain();
    });
    let config =
        pool_config(&url).with_health_check_bypass(Duration::ZERO).with_acquire_timeout(Duration::from_millis(100));
    let pool = mnemic::Pool::with_config(config).unwrap();
    pool.acquire().await.unwrap().release().await;
    let held = pool.acquire().await.unwrap();
    let exhausted = pool.acquire().await.unwrap_err();
    let Error::PoolExhausted(details) = &exhausted else {
        panic!("a pool whose connections are all leased fails with PoolExhausted: {exhausted:?}");
    };
    assert_eq!((details.max_connections(), details.database()), (1, "shop"));
    held.release().await;
    pool.close().await;
    server.join().unwrap();
}

/// A pool whose one connection is leased, and which gives up waiting for another after 100 ms, so a call that waits
/// for a lease fails with `PoolExhausted` and one refused before its lease with its own refusal.
fn one_leased_connection() -> (String, std::thread::JoinHandle<()>, PoolConfig) {
    let (url, server) = serve_each(1, |_, peer| {
        peer.accept_connect();
        peer.drain();
    });
    let config = pool_config(&url).with_acquire_timeout(Duration::from_millis(100));
    (url, server, config)
}

/// A statement that carries its own refusal, a page of no rows.
fn refused() -> Statement {
    Statement::new("FROM [Shop].[Orders]").with_page(0, 0)
}

fn assert_refused(error: &Error, what: &str) {
    assert!(matches!(error, Error::Refused(_)), "{what}: refused before a lease, not {error:?}");
}

fn assert_batch_refused(error: &Error) {
    let Error::Batch(batch) = error else { panic!("a batch refused before a lease, not {error:?}") };
    assert_eq!(batch.step(), BatchStep::Statement(1));
    assert_refused(batch.error(), "the batch's second statement");
}

#[tokio::test(flavor = "multi_thread")]
async fn async_a_statement_the_client_refuses_is_refused_before_a_lease() {
    let (_, server, config) = one_leased_connection();
    let pool = mnemic::Pool::with_config(config).unwrap();
    let held = pool.acquire().await.unwrap();
    for text in NOT_SUBSCRIBES {
        assert_refused(&pool.subscribe(text).await.unwrap_err(), text);
    }
    let subscribe = Statement::new("SUBSCRIBE TO [Shop].[Orders]").with_page(0, 0);
    assert_refused(&pool.subscribe(subscribe).await.unwrap_err(), "subscribe");
    assert_refused(&pool.execute(refused()).await.unwrap_err(), "execute");
    assert_refused(&pool.query(refused()).await.err().unwrap(), "query");
    assert_batch_refused(&pool.batch([Statement::new("FROM [Shop].[Orders]"), refused()]).await.unwrap_err());
    held.release().await;
    pool.close().await;
    server.join().unwrap();
}

#[test]
fn blocking_a_statement_the_client_refuses_is_refused_before_a_lease() {
    let (_, server, config) = one_leased_connection();
    let pool = mnemic::blocking::Pool::with_config(config).unwrap();
    let held = pool.acquire().unwrap();
    for text in NOT_SUBSCRIBES {
        assert_refused(&pool.subscribe(text).unwrap_err(), text);
    }
    let subscribe = Statement::new("SUBSCRIBE TO [Shop].[Orders]").with_page(0, 0);
    assert_refused(&pool.subscribe(subscribe).unwrap_err(), "subscribe");
    assert_refused(&pool.execute(refused()).unwrap_err(), "execute");
    assert_refused(&pool.query(refused()).err().unwrap(), "query");
    assert_batch_refused(&pool.batch([Statement::new("FROM [Shop].[Orders]"), refused()]).unwrap_err());
    held.release();
    pool.close();
    server.join().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_transaction_runs_again_on_a_new_lease_when_its_connection_ended_before_commit() {
    let (url, server) = serve_each(2, |i, peer| {
        peer.accept_connect();
        let (id, _) = peer.statement();
        peer.begun(id);
        let (id, _) = peer.statement();
        if i == 0 {
            // The connection ends before the transaction's COMMIT was written.
            return;
        }
        peer.mql_ok_state(id, 0x01, Some(1));
        let (id, text) = peer.statement();
        assert_eq!(text, "COMMIT");
        peer.mql_ok(id, None);
        peer.accept_reset();
        peer.drain();
    });
    let pool = mnemic::Pool::with_config(pool_config(&url)).unwrap();
    let runs = AtomicUsize::new(0);
    let options =
        TransactionOptions::default().with_retry(RetryPolicy::default().with_initial_delay(Duration::from_millis(1)));
    pool.transaction(options, async |tx| -> mnemic::Result<()> {
        runs.fetch_add(1, Ordering::Relaxed);
        tx.execute("UPDATE [Shop].[Orders] SET ([Qty]: 2)").await?;
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(runs.load(Ordering::Relaxed), 2);
    pool.close().await;
    server.join().unwrap();
}

/// What a web server keeps. It answers each request in a task of its own, so the future that does it has to be `Send`.
struct Shop {
    pool: mnemic::Pool,
    table: String,
}

impl Shop {
    /// The function borrows of the shop, of the caller and of this function.
    async fn in_the_pool(&self, sku: &str) -> mnemic::Result<Option<i64>> {
        let sold = String::from("1");
        self.pool
            .transaction(TransactionOptions::default(), async |tx| {
                let text = format!("UPDATE {} SET ([Sold]: {sold}) WHERE [Sku] = {sku}", self.table);
                Ok(tx.execute(text).await?.affected_count())
            })
            .await
    }

    async fn on_a_lease(&self, sku: &str) -> mnemic::Result<Option<i64>> {
        let sold = String::from("1");
        let lease = self.pool.acquire().await?;
        let done = lease
            .transaction(TransactionOptions::default(), async |tx| {
                let text = format!("UPDATE {} SET ([Sold]: {sold}) WHERE [Sku] = {sku}", self.table);
                Ok(tx.execute(text).await?.affected_count())
            })
            .await;
        lease.release().await;
        done
    }

    async fn as_a_batch(&self, skus: &[String]) -> mnemic::Result<Option<i64>> {
        let sold = String::from("1");
        let texts = skus.iter().map(|sku| format!("UPDATE {} SET ([Sold]: {sold}) WHERE [Sku] = {sku}", self.table));
        Ok(self.pool.batch(texts).await?[0].affected_count())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_of_its_own_runs_a_transaction_that_borrows() {
    let (url, server) = serve_each(1, |_, peer| {
        peer.accept_connect();
        for _ in 0..4 {
            let (id, _) = peer.statement();
            peer.begun(id);
            let (id, text) = peer.statement();
            assert_eq!(text, "UPDATE [Shop].[Products] SET ([Sold]: 1) WHERE [Sku] = 'CMP-1102'");
            peer.mql_ok_state(id, 0x01, Some(1));
            let (id, text) = peer.statement();
            assert_eq!(text, "COMMIT");
            peer.mql_ok(id, None);
            peer.accept_reset();
        }
        peer.drain();
    });
    let pool = mnemic::Pool::with_config(pool_config(&url)).unwrap();
    let shop = Arc::new(Shop { pool: pool.clone(), table: "[Shop].[Products]".into() });
    let sku = String::from("'CMP-1102'");

    let (own, asked) = (Arc::clone(&shop), sku.clone());
    assert_eq!(tokio::spawn(async move { own.in_the_pool(&asked).await }).await.unwrap().unwrap(), Some(1));
    let (own, asked) = (Arc::clone(&shop), sku.clone());
    assert_eq!(tokio::spawn(async move { own.on_a_lease(&asked).await }).await.unwrap().unwrap(), Some(1));
    let (own, asked) = (Arc::clone(&shop), vec![sku.clone()]);
    assert_eq!(tokio::spawn(async move { own.as_a_batch(&asked).await }).await.unwrap().unwrap(), Some(1));
    // One that owns what it uses.
    let ran = tokio::spawn(async move {
        shop.pool
            .transaction(TransactionOptions::default(), async move |tx| {
                let text = format!("UPDATE [Shop].[Products] SET ([Sold]: 1) WHERE [Sku] = {sku}");
                Ok::<_, Error>(tx.execute(text).await?.affected_count())
            })
            .await
    });
    assert_eq!(ran.await.unwrap().unwrap(), Some(1));
    pool.close().await;
    server.join().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pooled_subscription_holds_its_lease_until_it_ends() {
    let reset = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&reset);
    let (url, server) = serve_each(1, move |_, peer| {
        peer.accept_connect();
        let (id, _) = peer.statement();
        peer.subscribed(id, "sub_1", 1);
        peer.change("sub_1", 1, "Insert");
        peer.accept_reset();
        counted.fetch_add(1, Ordering::Relaxed);
        peer.drain();
    });
    let pool = mnemic::Pool::with_config(pool_config(&url)).unwrap();
    let mut changes = pool.subscribe("SUBSCRIBE TO [Shop].[Orders]").await.unwrap();
    assert_eq!(pool.stats().used, 1, "the subscription keeps its connection out of the pool");
    assert!(changes.next().await.unwrap().is_ok());
    drop(changes);
    let lease = tokio::time::timeout(Duration::from_secs(30), pool.acquire()).await.unwrap().unwrap();
    assert_eq!(reset.load(Ordering::Relaxed), 1, "the subscription's lease was reset as it went back");
    lease.release().await;
    pool.close().await;
    server.join().unwrap();
}

/// The options of a transaction function that waits a millisecond at most between attempts.
/// One connection: a lease's transaction, a statement of it and the `ROLLBACK` its drop sends, all before the reset
/// that gives the connection back, and then the next holder's own transaction, which nothing of the first reaches.
fn dropped_transaction_then_next_holder(_: usize, peer: &mut Peer) {
    peer.accept_connect();
    let (id, text) = peer.statement();
    assert_eq!(text, "BEGIN TRANSACTION");
    peer.begun(id);
    let (id, text) = peer.statement();
    assert_eq!(text, "INSERT INTO [Shop].[Orders] ([Id]: 1)");
    peer.mql_ok_state(id, 0x01, Some(1));
    let (id, text) = peer.statement();
    assert_eq!(text, "ROLLBACK", "the dropped transaction's ROLLBACK runs in its own session");
    peer.mql_ok_state(id, 0, None);
    peer.accept_reset();
    for text in ["BEGIN TRANSACTION", "INSERT INTO [Shop].[Orders] ([Id]: 2)"] {
        let (id, read) = peer.statement();
        assert_eq!(read, text, "only the next holder's statements reach its session");
        peer.mql_ok_state(id, 0x01, Some(1));
    }
    peer.accept_reset();
    peer.drain();
}

#[tokio::test(flavor = "multi_thread")]
async fn async_a_leases_transaction_ends_before_the_next_holder_gets_its_connection() {
    let (url, server) = serve_each(1, dropped_transaction_then_next_holder);
    let pool = mnemic::Pool::with_config(pool_config(&url)).unwrap();
    let lease = pool.acquire().await.unwrap();
    let tx = lease.begin().await.unwrap();
    tx.execute("INSERT INTO [Shop].[Orders] ([Id]: 1)").await.unwrap();
    // The transaction borrows the lease, so it is dropped before the lease can be given back.
    drop(tx);
    lease.release().await;
    let next = pool.acquire().await.unwrap();
    next.execute("BEGIN TRANSACTION").await.unwrap();
    next.execute("INSERT INTO [Shop].[Orders] ([Id]: 2)").await.unwrap();
    assert!(next.session_state().contains(mnemic::SessionState::TRANSACTION), "the next holder's transaction runs on");
    next.release().await;
    pool.close().await;
    server.join().unwrap();
}

#[test]
fn blocking_a_leases_transaction_ends_before_the_next_holder_gets_its_connection() {
    let (url, server) = serve_each(1, dropped_transaction_then_next_holder);
    let pool = mnemic::blocking::Pool::with_config(pool_config(&url)).unwrap();
    let lease = pool.acquire().unwrap();
    let tx = lease.begin().unwrap();
    tx.execute("INSERT INTO [Shop].[Orders] ([Id]: 1)").unwrap();
    drop(tx);
    lease.release();
    let next = pool.acquire().unwrap();
    next.execute("BEGIN TRANSACTION").unwrap();
    next.execute("INSERT INTO [Shop].[Orders] ([Id]: 2)").unwrap();
    assert!(next.session_state().contains(mnemic::SessionState::TRANSACTION), "the next holder's transaction runs on");
    next.release();
    pool.close();
    server.join().unwrap();
}

fn fast() -> TransactionOptions {
    TransactionOptions::default().with_retry(RetryPolicy::default().with_initial_delay(Duration::from_millis(1)))
}

/// A pool of one connection whose Connect is answered within 2 seconds or fails, for a server that never opens a
/// second one.
fn quick_pool_config(url: &str) -> PoolConfig {
    PoolConfig::new(
        Config::parse(url)
            .unwrap()
            .with_connect_timeout(Duration::from_secs(10))
            .with_connect_answer_timeout(Duration::from_secs(2)),
    )
    .with_max_connections(1)
    .with_acquire_timeout(Duration::from_secs(10))
}

/// Two attempts on one connection, the first of whose `COMMIT` meets a conflict: the second follows on the same
/// session, with no reset between them.
fn conflict_then_commit_on_one_lease(_: usize, peer: &mut Peer) {
    peer.accept_connect();
    for conflict in [true, false] {
        let (id, text) = peer.statement();
        assert_eq!(text, "BEGIN TRANSACTION");
        peer.begun(id);
        let (id, _) = peer.statement();
        peer.mql_ok_state(id, 0x01, Some(1));
        let (id, text) = peer.statement();
        assert_eq!(text, "COMMIT");
        if conflict {
            peer.error_state(id, 0, 2, "TX_CONFLICT_FWW");
        } else {
            peer.mql_ok(id, None);
        }
    }
    peer.accept_reset();
    peer.drain();
}

#[tokio::test(flavor = "multi_thread")]
async fn async_a_transaction_runs_again_on_its_lease_after_a_retryable_error() {
    let (url, server) = serve_each(1, conflict_then_commit_on_one_lease);
    let pool = mnemic::Pool::with_config(pool_config(&url)).unwrap();
    let runs = AtomicUsize::new(0);
    pool.transaction(fast(), async |tx| -> mnemic::Result<()> {
        runs.fetch_add(1, Ordering::Relaxed);
        tx.execute("UPDATE [Shop].[Orders] SET ([Qty]: 2)").await?;
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(runs.load(Ordering::Relaxed), 2);
    pool.close().await;
    server.join().unwrap();
}

#[test]
fn blocking_a_transaction_runs_again_on_its_lease_after_a_retryable_error() {
    let (url, server) = serve_each(1, conflict_then_commit_on_one_lease);
    let pool = mnemic::blocking::Pool::with_config(pool_config(&url)).unwrap();
    let mut runs = 0;
    pool.transaction(fast(), |tx| -> mnemic::Result<()> {
        runs += 1;
        tx.execute("UPDATE [Shop].[Orders] SET ([Qty]: 2)")?;
        Ok(())
    })
    .unwrap();
    assert_eq!(runs, 2);
    pool.close();
    server.join().unwrap();
}

/// A conflict the work meets elsewhere, such as on another connection, and returns as its own failure.
fn conflict_elsewhere() -> Error {
    let mut body = 7u32.to_le_bytes().to_vec();
    body.push(0);
    body.extend_from_slice(&7u16.to_le_bytes());
    body.extend_from_slice(b"refused");
    body.push(2);
    body.push(15);
    body.extend_from_slice(b"TX_CONFLICT_FWW");
    Error::Server(mnemic::protocol::ErrorFrame::parse(&body, false).unwrap().to_error())
}

/// Two attempts on one connection whose work fails of its own before sending anything the first time: that attempt is
/// rolled back, and the second follows on the same session and commits.
fn own_conflict_then_commit_on_one_lease(_: usize, peer: &mut Peer) {
    peer.accept_connect();
    for own in [true, false] {
        let (id, text) = peer.statement();
        assert_eq!(text, "BEGIN TRANSACTION");
        peer.begun(id);
        let (id, text) = peer.statement();
        assert_eq!(text, if own { "ROLLBACK" } else { "COMMIT" });
        peer.mql_ok(id, None);
    }
    peer.accept_reset();
    peer.drain();
}

#[tokio::test(flavor = "multi_thread")]
async fn async_the_works_own_retryable_error_runs_again_on_its_lease() {
    // The client's error, and a boxed error that holds it along its sources, both decide.
    let (url, server) = serve_each(1, own_conflict_then_commit_on_one_lease);
    let pool = mnemic::Pool::with_config(pool_config(&url)).unwrap();
    let runs = AtomicUsize::new(0);
    pool.transaction(fast(), async |_tx| -> mnemic::Result<()> {
        if runs.fetch_add(1, Ordering::Relaxed) == 0 {
            return Err(conflict_elsewhere());
        }
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(runs.load(Ordering::Relaxed), 2);
    pool.close().await;
    server.join().unwrap();

    let (url, server) = serve_each(1, own_conflict_then_commit_on_one_lease);
    let pool = mnemic::Pool::with_config(pool_config(&url)).unwrap();
    let runs = AtomicUsize::new(0);
    pool.transaction(fast(), async |_tx| -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        if runs.fetch_add(1, Ordering::Relaxed) == 0 {
            return Err(AppError(conflict_elsewhere()).into());
        }
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(runs.load(Ordering::Relaxed), 2);
    pool.close().await;
    server.join().unwrap();
}

#[test]
fn blocking_the_works_own_retryable_error_runs_again_on_its_lease() {
    let (url, server) = serve_each(1, own_conflict_then_commit_on_one_lease);
    let pool = mnemic::blocking::Pool::with_config(pool_config(&url)).unwrap();
    let mut runs = 0;
    pool.transaction(fast(), |_tx| -> mnemic::Result<()> {
        runs += 1;
        if runs == 1 {
            return Err(conflict_elsewhere());
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(runs, 2);
    pool.close();
    server.join().unwrap();
}

/// Two connections: on the first, a statement meets a conflict and the server ends the session right after it, so
/// no `ROLLBACK` follows; on the second, the transaction commits.
fn conflict_then_session_end(i: usize, peer: &mut Peer) {
    peer.accept_connect();
    let (id, _) = peer.statement();
    peer.begun(id);
    let (id, _) = peer.statement();
    if i == 0 {
        peer.error_then_terminate(id, 0x01, 2, "TX_CONFLICT_FWW");
        assert!(peer.read().is_none(), "nothing is sent once the session ended");
        return;
    }
    peer.mql_ok_state(id, 0x01, Some(1));
    let (id, text) = peer.statement();
    assert_eq!(text, "COMMIT");
    peer.mql_ok(id, None);
    peer.accept_reset();
    peer.drain();
}

#[tokio::test(flavor = "multi_thread")]
async fn async_a_retryable_error_the_session_ended_after_runs_again_on_a_new_lease() {
    let (url, server) = serve_each(2, conflict_then_session_end);
    let pool = mnemic::Pool::with_config(pool_config(&url)).unwrap();
    let runs = AtomicUsize::new(0);
    // The work catches the conflict: it decides all the same, and the session's end left nothing to roll back.
    pool.transaction(fast(), async |tx| -> mnemic::Result<()> {
        runs.fetch_add(1, Ordering::Relaxed);
        let _ = tx.execute("UPDATE [Shop].[Orders] SET ([Qty]: 2)").await;
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(runs.load(Ordering::Relaxed), 2);
    pool.close().await;
    server.join().unwrap();
}

#[test]
fn blocking_a_retryable_error_the_session_ended_after_runs_again_on_a_new_lease() {
    let (url, server) = serve_each(2, conflict_then_session_end);
    let pool = mnemic::blocking::Pool::with_config(pool_config(&url)).unwrap();
    let mut runs = 0;
    pool.transaction(fast(), |tx| -> mnemic::Result<()> {
        runs += 1;
        let _ = tx.execute("UPDATE [Shop].[Orders] SET ([Qty]: 2)");
        Ok(())
    })
    .unwrap();
    assert_eq!(runs, 2);
    pool.close();
    server.join().unwrap();
}

/// The first connection's session ends as its `BEGIN TRANSACTION` is answered; on the second, when there is one, the
/// transaction commits.
fn session_end_after_begin(i: usize, peer: &mut Peer) {
    peer.accept_connect();
    let (id, text) = peer.statement();
    assert_eq!(text, "BEGIN TRANSACTION");
    if i == 0 {
        peer.begun_then_terminate(id);
        assert!(peer.read().is_none(), "nothing is sent once the session ended");
        return;
    }
    peer.begun(id);
    let (id, _) = peer.statement();
    peer.mql_ok_state(id, 0x01, Some(1));
    let (id, text) = peer.statement();
    assert_eq!(text, "COMMIT");
    peer.mql_ok(id, None);
    peer.accept_reset();
    peer.drain();
}

/// An error type of an application's own, which the client cannot read into: it holds the client's error it converts
/// from, which a boxed error of it shows the client along its sources.
#[derive(Debug)]
struct AppError(Error);

impl std::fmt::Display for AppError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the application failed: {}", self.0)
    }
}

impl std::error::Error for AppError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

impl From<Error> for AppError {
    fn from(error: Error) -> Self {
        Self(error)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_after_the_session_ended_decides_as_that_end_when_the_work_lets_it_through() {
    // The client's error and a boxed error both let the refusal through with `?`, so the function runs again on a new
    // lease.
    let (url, server) = serve_each(2, session_end_after_begin);
    let pool = mnemic::Pool::with_config(pool_config(&url)).unwrap();
    let runs = AtomicUsize::new(0);
    pool.transaction(fast(), async |tx| -> mnemic::Result<()> {
        runs.fetch_add(1, Ordering::Relaxed);
        tx.execute("UPDATE [Shop].[Orders] SET ([Qty]: 2)").await?;
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(runs.load(Ordering::Relaxed), 2);
    pool.close().await;
    server.join().unwrap();

    let (url, server) = serve_each(2, session_end_after_begin);
    let pool = mnemic::Pool::with_config(pool_config(&url)).unwrap();
    let runs = AtomicUsize::new(0);
    pool.transaction(fast(), async |tx| -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        runs.fetch_add(1, Ordering::Relaxed);
        tx.execute("UPDATE [Shop].[Orders] SET ([Qty]: 2)").await.map_err(AppError)?;
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(runs.load(Ordering::Relaxed), 2);
    pool.close().await;
    server.join().unwrap();
}

/// How a work whose error type the client cannot read fails after its statement was refused because the session had
/// ended: with the refusal it let through, or with a failure of its own after catching it.
const UNREADABLE_FAILURES: [bool; 2] = [true, false];

#[tokio::test(flavor = "multi_thread")]
async fn async_an_error_the_client_cannot_read_is_the_works_own_whatever_it_holds() {
    // Nothing tells the client whether the work let the refusal through or caught it, so the function runs once.
    for let_through in UNREADABLE_FAILURES {
        let (url, server) = serve_each(1, session_end_after_begin);
        let pool = mnemic::Pool::with_config(quick_pool_config(&url)).unwrap();
        let runs = AtomicUsize::new(0);
        let failure = pool
            .transaction(fast(), async |tx| -> Result<(), AppError> {
                runs.fetch_add(1, Ordering::Relaxed);
                let refused = tx.execute("UPDATE [Shop].[Orders] SET ([Qty]: 2)").await;
                if let_through {
                    refused?;
                }
                Err(AppError(conflict_elsewhere()))
            })
            .await
            .unwrap_err();
        let code = if let_through { "SESSION_TERMINATED" } else { "TX_CONFLICT_FWW" };
        assert_eq!(failure.0.code(), Some(code), "let through {let_through}: {failure:?}");
        assert_eq!(runs.load(Ordering::Relaxed), 1, "let through {let_through}");
        pool.close().await;
        server.join().unwrap();
    }
}

#[test]
fn blocking_an_error_the_client_cannot_read_is_the_works_own_whatever_it_holds() {
    for let_through in UNREADABLE_FAILURES {
        let (url, server) = serve_each(1, session_end_after_begin);
        let pool = mnemic::blocking::Pool::with_config(quick_pool_config(&url)).unwrap();
        let mut runs = 0;
        let failure = pool
            .transaction(fast(), |tx| -> Result<(), AppError> {
                runs += 1;
                let refused = tx.execute("UPDATE [Shop].[Orders] SET ([Qty]: 2)");
                if let_through {
                    refused?;
                }
                Err(AppError(conflict_elsewhere()))
            })
            .unwrap_err();
        let code = if let_through { "SESSION_TERMINATED" } else { "TX_CONFLICT_FWW" };
        assert_eq!(failure.0.code(), Some(code), "let through {let_through}: {failure:?}");
        assert_eq!(runs, 1, "let through {let_through}");
        pool.close();
        server.join().unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_after_the_session_ended_decides_nothing_when_the_work_fails_of_its_own() {
    let (url, server) = serve_each(1, session_end_after_begin);
    let pool = mnemic::Pool::with_config(quick_pool_config(&url)).unwrap();
    let runs = AtomicUsize::new(0);
    let failure = pool
        .transaction(fast(), async |tx| -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            runs.fetch_add(1, Ordering::Relaxed);
            let refused = tx.execute("UPDATE [Shop].[Orders] SET ([Qty]: 2)").await.unwrap_err();
            assert_eq!(refused.code(), Some("SESSION_TERMINATED"), "{refused:?}");
            Err("the work's own failure".into())
        })
        .await
        .unwrap_err();
    assert_eq!(failure.to_string(), "the work's own failure");
    assert_eq!(runs.load(Ordering::Relaxed), 1);
    pool.close().await;
    server.join().unwrap();
}

#[test]
fn blocking_a_refusal_after_the_session_ended_decides_nothing_when_the_work_fails_of_its_own() {
    let (url, server) = serve_each(1, session_end_after_begin);
    let pool = mnemic::blocking::Pool::with_config(quick_pool_config(&url)).unwrap();
    let mut runs = 0;
    let failure = pool
        .transaction(fast(), |tx| -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            runs += 1;
            let refused = tx.execute("UPDATE [Shop].[Orders] SET ([Qty]: 2)").unwrap_err();
            assert_eq!(refused.code(), Some("SESSION_TERMINATED"), "{refused:?}");
            Err("the work's own failure".into())
        })
        .unwrap_err();
    assert_eq!(failure.to_string(), "the work's own failure");
    assert_eq!(runs, 1);
    pool.close();
    server.join().unwrap();
}
