// SPDX-License-Identifier: Apache-2.0

//! The pool on tokio (`conventions.md#connection-pools`): connections of one [`PoolConfig`], each leased to one
//! holder at a time, probed before reuse, reset before the next holder gets them, and closed when anything of the
//! last holder could still reach the next.

use std::borrow::Cow;
use std::future::poll_fn;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use mnemic_protocol::SessionState;
use tokio::sync::Notify;

use crate::async_conn::{Connection, Rows, Subscription};
use crate::async_tx::{Attempt, Transaction, attempt, batch_operation};
use crate::error::{Error, PoolExhausted, Result};
use crate::outcome::Outcome;
use crate::pool_state::{Acquire, Grant, PoolConfig, PoolState};
use crate::statement::{Statement, check_batch};
use crate::telemetry::{Operation, PoolInfo, PoolRecord, PoolStats, PoolStatsSource, Recording, leading_keyword};
use crate::transaction::{Backoff, Isolation, Next, Sender, TransactionOptions};

struct PoolInner {
    config: PoolConfig,
    state: Mutex<PoolState<Connection, Arc<Notify>>>,
    /// Woken whenever a connection leaves the pool, for a close waiting for the last.
    emptied: Notify,
    runtime: tokio::runtime::Handle,
    record: Option<Box<dyn PoolRecord>>,
}

impl PoolInner {
    fn lock(&self) -> MutexGuard<'_, PoolState<Connection, Arc<Notify>>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Closes a leased connection, which leaves the pool, and hands its room to the next waiting lease.
    fn discard(&self, conn: &Connection, reason: &str) {
        conn.abort(reason);
        let wake = self.lock().discard();
        if let Some(wake) = wake {
            wake.notify_one();
        }
        self.emptied.notify_waiters();
    }

    /// The attributes of an operation of the pool's connections.
    fn operation<'a>(
        &'a self,
        name: Option<Cow<'a, str>>,
        batch_size: Option<usize>,
        text: Option<Cow<'a, str>>,
    ) -> Operation<'a> {
        let config = &self.config.config;
        Operation {
            name,
            batch_size,
            namespace: (!config.is_server_level()).then_some(config.database.as_str()),
            server_address: &config.host,
            server_port: config.port,
            text,
        }
    }

    fn record_statement(&self, text: &str) -> Recording {
        Recording::start(self.config.config.telemetry.as_ref(), || {
            self.operation(leading_keyword(text).map(Cow::Borrowed), None, Some(Cow::Borrowed(text)))
        })
    }
}

/// Gives a lease's room back if its acquire is dropped while the connection is being opened.
struct Opening<'a> {
    inner: &'a PoolInner,
    armed: bool,
}

impl Drop for Opening<'_> {
    fn drop(&mut self) {
        if self.armed {
            let wake = self.inner.lock().open_failed();
            if let Some(wake) = wake {
                wake.notify_one();
            }
            self.inner.emptied.notify_waiters();
        }
    }
}

/// Takes a waiting lease out of the queue if its acquire is dropped while it waits, giving back what it was handed.
struct Waiting<'a> {
    inner: &'a Arc<PoolInner>,
    ticket: u64,
    armed: bool,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        if self.armed {
            let grant = self.inner.lock().cancel_wait(self.ticket);
            match grant {
                Some(Grant::Connection(conn)) => give_back_now(self.inner, conn),
                Some(Grant::Open) => drop(Opening { inner: self.inner, armed: true }),
                Some(Grant::Closed) | None => {}
            }
        }
    }
}

/// Closes a leased connection if its acquire is dropped while it is probed.
struct Probing<'a> {
    inner: &'a PoolInner,
    conn: Option<Connection>,
}

impl Drop for Probing<'_> {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            self.inner.discard(&conn, "the lease it was probed for was given up");
        }
    }
}

/// Hands a connection fit for reuse back at once, to the next waiting lease or the idle ones.
fn give_back_now(inner: &PoolInner, conn: Connection) {
    let given = inner.lock().give_back(conn, Instant::now());
    match given {
        Ok(Some(wake)) => wake.notify_one(),
        Ok(None) => {}
        Err(conn) => {
            conn.abort("the pool is closed");
            inner.emptied.notify_waiters();
        }
    }
}

/// A pool of connections of one [`PoolConfig`], for tokio: the same server, database, user, password and TLS
/// settings for every connection, so no lease ever gets a connection opened otherwise. A `Pool` is a handle whose
/// clones share one pool; connections open as leases need them, up to its size, and idle ones close after their time.
#[derive(Clone)]
pub struct Pool {
    inner: Arc<PoolInner>,
}

impl std::fmt::Debug for Pool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pool").field("name", &self.inner.config.name()).field("stats", &self.stats()).finish()
    }
}

impl Pool {
    /// A pool of connections to the server a URL names, with the conventions' defaults. It must be made inside a
    /// tokio runtime, whose tasks give leases back and close idle connections.
    pub fn new(url: &str) -> Result<Self> {
        Self::with_config(PoolConfig::parse(url)?)
    }

    /// A pool as `config` says, made inside a tokio runtime.
    pub fn with_config(config: PoolConfig) -> Result<Self> {
        config.check()?;
        let runtime = tokio::runtime::Handle::try_current()
            .map_err(|_| Error::refused("a tokio pool is made inside a tokio runtime; use mnemic::blocking::Pool"))?;
        let info = PoolInfo {
            name: config.name(),
            namespace: (!config.config.is_server_level()).then(|| config.config.database.clone()),
            server_address: config.config.host.clone(),
            server_port: config.config.port,
        };
        let telemetry = config.config.telemetry.clone();
        let interval = config.eviction_interval;
        let inner = Arc::new_cyclic(|weak: &Weak<PoolInner>| {
            let weak = weak.clone();
            let source: PoolStatsSource = Arc::new(move || weak.upgrade().map(|inner| inner.lock().stats()));
            PoolInner {
                state: Mutex::new(PoolState::new(config.max_connections)),
                config,
                emptied: Notify::new(),
                runtime: runtime.clone(),
                record: telemetry.map(|t| t.pool(&info, source)),
            }
        });
        runtime.spawn(evict(Arc::downgrade(&inner), interval));
        Ok(Self { inner })
    }

    /// The pool's connections now.
    #[must_use]
    pub fn stats(&self) -> PoolStats {
        self.inner.lock().stats()
    }

    /// The configuration the pool was made with.
    #[must_use]
    pub fn config(&self) -> &PoolConfig {
        &self.inner.config
    }

    /// Leases a connection to the caller alone until the [`Lease`] is given back: an idle one, the most recently
    /// returned first and probed with a Ping unless it read a frame just before, or a new one while the pool holds
    /// fewer than its size; otherwise the lease waits in arrival order, and fails with [`Error::PoolExhausted`] once
    /// its wait passed. Dropping the future stops the wait.
    pub async fn acquire(&self) -> Result<Lease> {
        let inner = &self.inner;
        let started = Instant::now();
        let deadline = started + inner.config.acquire_timeout;
        loop {
            let notify = Arc::new(Notify::new());
            let asked = inner.lock().acquire(|| Arc::clone(&notify));
            let conn = match asked {
                Acquire::Closed => return Err(closed()),
                Acquire::Idle(conn) => self.probe(conn).await,
                Acquire::Open => Some(self.open().await?),
                Acquire::Wait(ticket) => {
                    let Some(grant) = self.wait(ticket, &notify, started, deadline).await? else {
                        continue;
                    };
                    match grant {
                        Grant::Connection(conn) => self.probe(conn).await,
                        Grant::Open => Some(self.open_granted().await?),
                        Grant::Closed => return Err(closed()),
                    }
                }
            };
            if let Some(conn) = conn {
                if let Some(record) = &inner.record {
                    record.lease_waited(started.elapsed());
                }
                return Ok(Lease { conn: Some(conn), pool: Arc::clone(inner), since: Instant::now() });
            }
        }
    }

    async fn wait(
        &self,
        ticket: u64,
        notify: &Notify,
        started: Instant,
        deadline: Instant,
    ) -> Result<Option<Grant<Connection>>> {
        let mut waiting = Waiting { inner: &self.inner, ticket, armed: true };
        loop {
            if let Some(grant) = self.inner.lock().take_grant(ticket) {
                waiting.armed = false;
                return Ok(Some(grant));
            }
            if tokio::time::timeout_at(deadline.into(), notify.notified()).await.is_err() {
                waiting.armed = false;
                if let Some(grant) = self.inner.lock().cancel_wait(ticket) {
                    return Ok(Some(grant));
                }
                if let Some(record) = &self.inner.record {
                    record.lease_timed_out();
                }
                let config = &self.inner.config;
                return Err(Error::PoolExhausted(PoolExhausted {
                    address: config.address(),
                    database: config.config.database.clone(),
                    max_connections: config.max_connections,
                    waited: started.elapsed(),
                }));
            }
        }
    }

    /// Opens a connection in room the pool counted for it.
    async fn open(&self) -> Result<Connection> {
        self.open_granted().await
    }

    async fn open_granted(&self) -> Result<Connection> {
        let mut opening = Opening { inner: &self.inner, armed: true };
        let started = Instant::now();
        let conn = Connection::connect_with(&self.inner.config.config).await?;
        opening.armed = false;
        self.inner.lock().opened();
        if let Some(record) = &self.inner.record {
            record.connection_created(started.elapsed());
        }
        Ok(conn)
    }

    /// A reused connection, probed with a Ping unless it read a frame just before; one that fails is closed.
    async fn probe(&self, conn: Connection) -> Option<Connection> {
        let config = &self.inner.config;
        if !conn.is_reusable() {
            self.inner.discard(&conn, "the connection can no longer be reused");
            return None;
        }
        if !config.health_check || conn.last_received().elapsed() < config.health_check_bypass {
            return Some(conn);
        }
        let mut probing = Probing { inner: &self.inner, conn: Some(conn) };
        let pinged = match &probing.conn {
            Some(conn) => tokio::time::timeout(config.health_check_timeout, conn.ping()).await,
            None => return None,
        };
        match pinged {
            Ok(Ok(_)) => probing.conn.take(),
            _ => None,
        }
    }

    /// A lease for an operation the client did not refuse: `checked` is its verdict on what the operation would
    /// send, decided before the operation waits for a lease, so a refused statement is refused as itself even while
    /// every connection is leased or the server is down; either failure ends the operation's record.
    async fn lease_for(&self, recording: &mut Recording, checked: Result<()>) -> Result<Lease> {
        let leased = match checked {
            Ok(()) => self.acquire().await,
            Err(refused) => Err(refused),
        };
        if let Err(e) = &leased {
            recording.end(Some(e));
        }
        leased
    }

    /// Leases a connection for one statement and returns its whole answer.
    pub async fn execute(&self, statement: impl Into<Statement>) -> Result<Outcome> {
        let statement = statement.into();
        let mut recording = self.inner.record_statement(statement.text());
        let lease = self.lease_for(&mut recording, statement.check()).await?;
        let result =
            lease.conn().execute_recorded(&statement, recording, &Sender::Application { collected: true }).await;
        lease.release().await;
        result
    }

    /// Leases a connection for one statement and returns its rows, which hold the lease until they ran out or are
    /// dropped.
    pub async fn query(&self, statement: impl Into<Statement>) -> Result<Rows> {
        let statement = statement.into();
        let mut recording = self.inner.record_statement(statement.text());
        let lease = self.lease_for(&mut recording, statement.check()).await?;
        let conn = lease.conn().clone();
        conn.query_recorded(&statement, recording, Some(Box::new(lease))).await
    }

    /// Leases a connection for a `SUBSCRIBE` statement and returns its subscription, which holds the lease, and so
    /// keeps the connection out of the pool, until it ends; the lease is then reset as it goes back.
    pub async fn subscribe(&self, statement: impl Into<Statement>) -> Result<Subscription> {
        let statement = statement.into();
        let mut recording = self.inner.record_statement(statement.text());
        let lease = self.lease_for(&mut recording, statement.check_subscribe()).await?;
        let conn = lease.conn().clone();
        conn.subscribe_recorded(&statement, recording, Some(Box::new(lease))).await
    }

    /// Runs `work` in a transaction on a leased connection, as [`Connection::transaction`] does, and runs it again
    /// where its deciding failure says, within the same attempts: on the same lease after an error of a retryable
    /// class while the connection serves, and on a new lease when the connection ended before the `COMMIT` was
    /// written, a `SessionTerminated` that failed a statement or the `COMMIT` included, or after a retryable error.
    pub async fn transaction<T, E, F>(&self, options: TransactionOptions, mut work: F) -> Result<T, E>
    where
        F: AsyncFnMut(&Transaction<'_>) -> Result<T, E>,
        E: From<Error> + Into<Box<dyn std::error::Error + Send + Sync>> + 'static,
    {
        let mut backoff = Backoff::new(options.retry());
        let mut attempts = 0;
        let mut kept: Option<Lease> = None;
        loop {
            attempts += 1;
            let (lease, begin) = if let Some(lease) = kept.take() {
                (lease, None)
            } else {
                // The attempt's operation is its BEGIN TRANSACTION from before the lease, so one the pool leases no
                // connection is an operation with the pool's failure (`conventions.md#telemetry`).
                let mut begin = self.inner.record_statement(options.isolation().begin());
                (self.lease_for(&mut begin, Ok(())).await?, Some(begin))
            };
            let attempted = attempt(lease.conn(), options.isolation(), &mut work, begin).await;
            match attempted {
                Attempt::Again(_, next) if next != Next::Stop && attempts < options.retry().max_attempts() => {
                    // A retryable error runs the function again on the same connection while it serves, and on a new
                    // lease once it ended; the end of the connection runs it again on a new lease.
                    if next.here(lease.conn().is_open() && lease.conn().is_reusable()) {
                        kept = Some(lease);
                    } else {
                        lease.release().await;
                    }
                }
                Attempt::Again(failure, _) => {
                    lease.release().await;
                    return Err(failure);
                }
                Attempt::Done(result) => {
                    lease.release().await;
                    return result;
                }
            }
            tokio::time::sleep(backoff.next_delay()).await;
        }
    }

    /// Runs `statements` as one batch on a leased connection, as [`Connection::batch`] does.
    pub async fn batch<I>(&self, statements: I) -> Result<Vec<Outcome>>
    where
        I: IntoIterator,
        I::Item: Into<Statement>,
    {
        self.batch_with(statements, Isolation::Default).await
    }

    /// [`batch`](Self::batch) in a transaction of `isolation`.
    pub async fn batch_with<I>(&self, statements: I, isolation: Isolation) -> Result<Vec<Outcome>>
    where
        I: IntoIterator,
        I::Item: Into<Statement>,
    {
        let statements: Vec<Statement> = statements.into_iter().map(Into::into).collect();
        let mut recording = Recording::start(self.inner.config.config.telemetry.as_ref(), || {
            let (name, size, text) = batch_operation(&statements);
            self.inner.operation(name, size, text)
        });
        if statements.is_empty() {
            recording.end(None);
            return Ok(Vec::new());
        }
        let lease = self.lease_for(&mut recording, check_batch(&statements)).await?;
        let result = lease.conn().batch_recorded(&statements, isolation, recording).await;
        lease.release().await;
        result
    }

    /// Closes the pool: it leases nothing more, waiting leases fail, idle connections close, and it returns once
    /// every lease was given back and its connection closed, the pool's subscriptions' included.
    pub async fn close(&self) {
        let (idle, waiters) = self.inner.lock().close();
        for wake in waiters {
            wake.notify_one();
        }
        for conn in idle {
            conn.close().await.ok();
        }
        loop {
            let emptied = self.inner.emptied.notified();
            let mut emptied = std::pin::pin!(emptied);
            emptied.as_mut().enable();
            if self.inner.lock().is_empty() {
                return;
            }
            emptied.await;
        }
    }
}

fn closed() -> Error {
    Error::refused("the pool is closed")
}

/// Closes idle connections past their time, and those whose session ended, every eviction interval, until the pool
/// is gone or closed.
async fn evict(pool: Weak<PoolInner>, interval: Duration) {
    loop {
        tokio::time::sleep(interval).await;
        let Some(inner) = pool.upgrade() else {
            return;
        };
        if inner.lock().is_closed() {
            return;
        }
        let evicted = inner.lock().evict(Instant::now(), inner.config.idle_timeout, Connection::is_reusable);
        for conn in evicted {
            conn.close().await.ok();
        }
    }
}

/// A connection leased from a [`Pool`] to one holder. Its statements run on that connection alone, so a session's
/// state, a transaction, a migration or `SET`, is the holder's; dropping the lease, or
/// [`release`](Self::release), gives it back. A connection that still awaits an answer when it comes back is
/// closed, and one whose session holds state is reset first, and closed when the reset fails or takes too long.
pub struct Lease {
    conn: Option<Connection>,
    pool: Arc<PoolInner>,
    since: Instant,
}

impl std::fmt::Debug for Lease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lease").field("connection", &self.conn).finish_non_exhaustive()
    }
}

impl Lease {
    fn conn(&self) -> &Connection {
        self.conn.as_ref().expect("a lease holds its connection until it is given back")
    }

    /// Sends a statement on the leased connection and returns once its answer began.
    pub async fn query(&self, statement: impl Into<Statement>) -> Result<Rows> {
        self.conn().query(statement).await
    }

    /// Sends a statement on the leased connection and returns its whole answer.
    pub async fn execute(&self, statement: impl Into<Statement>) -> Result<Outcome> {
        self.conn().execute(statement).await
    }

    /// Sends a Ping and returns the time its Pong took.
    pub async fn ping(&self) -> Result<Duration> {
        self.conn().ping().await
    }

    /// Resets the leased connection's session; see [`Connection::reset`].
    pub async fn reset(&self) -> Result<i32> {
        self.conn().reset().await
    }

    /// Begins a transaction on the leased connection. The transaction borrows the lease, so the lease cannot be given
    /// back, by [`release`](Self::release) or a drop, while the transaction lives, and nothing of it reaches the
    /// connection once its next holder has it (`conventions.md#connection-pools`):
    ///
    /// ```compile_fail,E0505
    /// # async fn example(pool: &mnemic::Pool) -> mnemic::Result<()> {
    /// let lease = pool.acquire().await?;
    /// let tx = lease.begin().await?;
    /// lease.release().await;
    /// tx.commit().await
    /// # }
    /// ```
    ///
    /// ```compile_fail,E0505
    /// # async fn example(pool: &mnemic::Pool) -> mnemic::Result<()> {
    /// let lease = pool.acquire().await?;
    /// let tx = lease.begin().await?;
    /// drop(lease);
    /// tx.execute("INSERT INTO [Shop].[Orders] ([Id]: 1)").await?;
    /// tx.commit().await
    /// # }
    /// ```
    pub async fn begin(&self) -> Result<Transaction<'_>> {
        self.conn().begin().await
    }

    /// Begins a transaction of `isolation` on the leased connection, which borrows the lease as [`begin`](Self::begin)'s
    /// does.
    pub async fn begin_with(&self, isolation: Isolation) -> Result<Transaction<'_>> {
        self.conn().begin_with(isolation).await
    }

    /// Runs `work` in a transaction on the leased connection; see [`Connection::transaction`].
    pub async fn transaction<T, E, F>(&self, options: TransactionOptions, work: F) -> Result<T, E>
    where
        F: AsyncFnMut(&Transaction<'_>) -> Result<T, E>,
        E: From<Error> + Into<Box<dyn std::error::Error + Send + Sync>> + 'static,
    {
        self.conn().transaction(options, work).await
    }

    /// Runs a batch on the leased connection; see [`Connection::batch`]. The batch borrows the lease, so the lease
    /// cannot be given back while the batch runs:
    ///
    /// ```compile_fail,E0505
    /// # async fn example(pool: &mnemic::Pool) -> mnemic::Result<()> {
    /// let lease = pool.acquire().await?;
    /// let running = lease.batch(["INSERT INTO [Shop].[Orders] ([Id]: 1)"]);
    /// lease.release().await;
    /// running.await?;
    /// Ok(())
    /// # }
    /// ```
    pub async fn batch<I>(&self, statements: I) -> Result<Vec<Outcome>>
    where
        I: IntoIterator,
        I::Item: Into<Statement>,
    {
        self.conn().batch(statements).await
    }

    /// Runs a batch of `isolation` on the leased connection.
    pub async fn batch_with<I>(&self, statements: I, isolation: Isolation) -> Result<Vec<Outcome>>
    where
        I: IntoIterator,
        I::Item: Into<Statement>,
    {
        self.conn().batch_with(statements, isolation).await
    }

    /// Runs a `SUBSCRIBE` on the leased connection; the subscription ends without an error when the lease is given
    /// back, since the pool resets the session.
    pub async fn subscribe(&self, statement: impl Into<Statement>) -> Result<Subscription> {
        self.conn().subscribe(statement).await
    }

    /// The session state the last terminal answer reported.
    #[must_use]
    pub fn session_state(&self) -> SessionState {
        self.conn().session_state()
    }

    /// Whether the session holds state the pool resets when the lease is given back.
    #[must_use]
    pub fn holds_session_state(&self) -> bool {
        self.conn().holds_session_state()
    }

    /// The bound database's schema level.
    #[must_use]
    pub fn schema_level(&self) -> i32 {
        self.conn().schema_level()
    }

    /// The server's release, for diagnostics only.
    #[must_use]
    pub fn server_version(&self) -> String {
        self.conn().server_version()
    }

    /// The database the connection is bound to.
    #[must_use]
    pub fn database(&self) -> &str {
        self.conn().database()
    }

    /// Whether the leased connection still serves requests.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.conn().is_open()
    }

    /// Gives the connection back now, returning once it is reset and back in the pool, or closed.
    pub async fn release(mut self) {
        if let Some(conn) = self.conn.take() {
            give_back(Arc::clone(&self.pool), conn, self.since).await;
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            let pool = Arc::clone(&self.pool);
            let since = self.since;
            self.pool.runtime.spawn(give_back(pool, conn, since));
        }
    }
}

/// Gives a leased connection back: closed when it can no longer be reused or still awaits an answer a holder reads,
/// once the answers given up on have ended within the cancellation grace, reset when its session holds state, and
/// closed when the reset fails or takes longer than the reset timeout.
async fn give_back(pool: Arc<PoolInner>, conn: Connection, since: Instant) {
    if let Some(record) = &pool.record {
        record.lease_used(since.elapsed());
    }
    if !conn.is_reusable() {
        pool.discard(&conn, "the connection can no longer be reused");
        return;
    }
    if conn.awaited_requests() > 0 {
        pool.discard(&conn, "the lease was given back while a request on it awaited its answer");
        return;
    }
    let shared = Arc::clone(conn.shared());
    let settled = poll_fn(|cx| shared.with(|s, _| s.poll_idle(Some(cx.waker()))));
    if tokio::time::timeout(pool.config.config.cancel_grace, settled).await.is_err() {
        pool.discard(&conn, "the answers given up on did not end within the cancellation grace");
        return;
    }
    if conn.holds_session_state() {
        let reset = tokio::time::timeout(pool.config.reset_timeout, conn.reset()).await;
        if !matches!(reset, Ok(Ok(_))) {
            pool.discard(&conn, "the session's reset failed or took too long");
            return;
        }
    }
    give_back_now(&pool, conn);
}
