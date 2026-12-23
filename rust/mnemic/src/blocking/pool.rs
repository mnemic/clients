// SPDX-License-Identifier: Apache-2.0

//! The blocking API's pool (`conventions.md#connection-pools`), by the same rules as the async one: each connection
//! leased to one holder at a time, probed before reuse, reset before the next holder gets it, and closed when
//! anything of the last holder could still reach the next. A thread of its own closes idle connections past their
//! time.

use std::borrow::Cow;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use mnemic_protocol::SessionState;

use super::tx::{Attempt, Transaction, attempt};
use super::{Connection, Rows, Subscription};
use crate::error::{Error, PoolExhausted, Result};
use crate::outcome::Outcome;
use crate::pool_state::{Acquire, Grant, PoolConfig, PoolState};
use crate::statement::{Statement, check_batch};
use crate::telemetry::{
    Operation, PoolInfo, PoolRecord, PoolStats, PoolStatsSource, Recording, batch_name, batch_text, leading_keyword,
};
use crate::transaction::{Backoff, Isolation, Next, Sender, TransactionOptions};

struct PoolInner {
    config: PoolConfig,
    state: Mutex<PoolState<Connection, ()>>,
    /// Signalled whenever something is handed to a waiting lease, a connection leaves the pool, or it closes.
    changed: Condvar,
    record: Option<Box<dyn PoolRecord>>,
}

impl PoolInner {
    fn lock(&self) -> MutexGuard<'_, PoolState<Connection, ()>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn discard(&self, conn: &Connection, reason: &str) {
        conn.abort(reason);
        self.lock().discard();
        self.changed.notify_all();
    }

    fn give_back_now(&self, conn: Connection) {
        let given = self.lock().give_back(conn, Instant::now());
        if let Err(conn) = given {
            conn.abort("the pool is closed");
        }
        self.changed.notify_all();
    }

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

    /// Gives a leased connection back, as the async pool does.
    fn give_back(&self, conn: Connection, since: Instant) {
        if let Some(record) = &self.record {
            record.lease_used(since.elapsed());
        }
        if !conn.is_reusable() {
            self.discard(&conn, "the connection can no longer be reused");
            return;
        }
        if conn.awaited_requests() > 0 {
            self.discard(&conn, "the lease was given back while a request on it awaited its answer");
            return;
        }
        if !conn.settle(self.config.config.cancel_grace) {
            self.discard(&conn, "the answers given up on did not end within the cancellation grace");
            return;
        }
        if conn.holds_session_state() && conn.reset_within(Some(Instant::now() + self.config.reset_timeout)).is_err() {
            self.discard(&conn, "the session's reset failed or took too long");
            return;
        }
        self.give_back_now(conn);
    }
}

/// A blocking pool of connections of one [`PoolConfig`]: the same server, database, user, password and TLS settings
/// for every connection. A `Pool` is a handle whose clones share one pool, safe to use from any thread.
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
    /// A pool of connections to the server a URL names, with the conventions' defaults.
    pub fn new(url: &str) -> Result<Self> {
        Self::with_config(PoolConfig::parse(url)?)
    }

    /// A pool as `config` says.
    pub fn with_config(config: PoolConfig) -> Result<Self> {
        config.check()?;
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
                changed: Condvar::new(),
                record: telemetry.map(|t| t.pool(&info, source)),
            }
        });
        let weak = Arc::downgrade(&inner);
        std::thread::Builder::new()
            .name("mnemic-pool".into())
            .spawn(move || evict(&weak, interval))
            .map_err(|e| Error::refused(format!("the pool's eviction thread did not start: {e}")))?;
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

    /// Leases a connection to the caller alone until the [`Lease`] is given back, waiting in arrival order when every
    /// connection is leased, and failing with [`Error::PoolExhausted`] once the wait passed.
    pub fn acquire(&self) -> Result<Lease> {
        let inner = &self.inner;
        let started = Instant::now();
        let deadline = started + inner.config.acquire_timeout;
        loop {
            let asked = inner.lock().acquire(|| ());
            let conn = match asked {
                Acquire::Closed => return Err(closed()),
                Acquire::Idle(conn) => self.probe(conn),
                Acquire::Open => Some(self.open()?),
                Acquire::Wait(ticket) => match self.wait(ticket, started, deadline)? {
                    Grant::Connection(conn) => self.probe(conn),
                    Grant::Open => Some(self.open()?),
                    Grant::Closed => return Err(closed()),
                },
            };
            if let Some(conn) = conn {
                if let Some(record) = &inner.record {
                    record.lease_waited(started.elapsed());
                }
                return Ok(Lease { conn: Some(conn), pool: Arc::clone(inner), since: Instant::now() });
            }
        }
    }

    fn wait(&self, ticket: u64, started: Instant, deadline: Instant) -> Result<Grant<Connection>> {
        let mut state = self.inner.lock();
        loop {
            if let Some(grant) = state.take_grant(ticket) {
                return Ok(grant);
            }
            let now = Instant::now();
            if now >= deadline {
                if let Some(grant) = state.cancel_wait(ticket) {
                    return Ok(grant);
                }
                drop(state);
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
            state = self.inner.changed.wait_timeout(state, deadline - now).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    fn open(&self) -> Result<Connection> {
        let started = Instant::now();
        match Connection::connect_with(&self.inner.config.config) {
            Ok(conn) => {
                self.inner.lock().opened();
                if let Some(record) = &self.inner.record {
                    record.connection_created(started.elapsed());
                }
                Ok(conn)
            }
            Err(e) => {
                self.inner.lock().open_failed();
                self.inner.changed.notify_all();
                Err(e)
            }
        }
    }

    fn probe(&self, conn: Connection) -> Option<Connection> {
        let config = &self.inner.config;
        if !conn.is_reusable() {
            self.inner.discard(&conn, "the connection can no longer be reused");
            return None;
        }
        if !config.health_check || conn.last_received().elapsed() < config.health_check_bypass {
            return Some(conn);
        }
        if conn.ping_within(Instant::now() + config.health_check_timeout).is_ok() {
            Some(conn)
        } else {
            self.inner.discard(&conn, "the connection did not answer its probe in time");
            None
        }
    }

    /// A lease for an operation the client did not refuse: `checked` is its verdict on what the operation would
    /// send, decided before the operation waits for a lease, so a refused statement is refused as itself even while
    /// every connection is leased or the server is down; either failure ends the operation's record.
    fn lease_for(&self, recording: &mut Recording, checked: Result<()>) -> Result<Lease> {
        let leased = checked.and_then(|()| self.acquire());
        if let Err(e) = &leased {
            recording.end(Some(e));
        }
        leased
    }

    /// Leases a connection for one statement and returns its whole answer.
    pub fn execute(&self, statement: impl Into<Statement>) -> Result<Outcome> {
        let statement = statement.into();
        let mut recording = self.inner.record_statement(statement.text());
        let lease = self.lease_for(&mut recording, statement.check())?;
        lease.conn().execute_recorded(&statement, recording, &Sender::Application { collected: true })
    }

    /// Leases a connection for one statement and returns its rows, which hold the lease until they ran out or are
    /// dropped.
    pub fn query(&self, statement: impl Into<Statement>) -> Result<Rows> {
        let statement = statement.into();
        let mut recording = self.inner.record_statement(statement.text());
        let lease = self.lease_for(&mut recording, statement.check())?;
        let conn = lease.conn().clone();
        conn.query_recorded(&statement, recording, Some(Box::new(lease)))
    }

    /// Leases a connection for a `SUBSCRIBE` statement and returns its subscription, which holds the lease until it
    /// ends.
    pub fn subscribe(&self, statement: impl Into<Statement>) -> Result<Subscription> {
        let statement = statement.into();
        let mut recording = self.inner.record_statement(statement.text());
        let lease = self.lease_for(&mut recording, statement.check_subscribe())?;
        let conn = lease.conn().clone();
        conn.subscribe_recorded(&statement, recording, Some(Box::new(lease)))
    }

    /// Runs `work` in a transaction on a leased connection, running it again where its deciding failure says, as the
    /// async pool's does: on the same lease after a retryable error while the connection serves, and on a new lease
    /// when the connection ended before the `COMMIT` was written or after a retryable error.
    pub fn transaction<T, E, F>(&self, options: TransactionOptions, mut work: F) -> Result<T, E>
    where
        F: FnMut(&Transaction<'_>) -> Result<T, E>,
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
                (self.lease_for(&mut begin, Ok(()))?, Some(begin))
            };
            match attempt(lease.conn(), options.isolation(), &mut work, begin) {
                Attempt::Again(_, next) if next != Next::Stop && attempts < options.retry().max_attempts() => {
                    // A retryable error runs the function again on the same connection while it serves, and on a new
                    // lease once it ended; the end of the connection runs it again on a new lease.
                    if next.here(lease.conn().is_open() && lease.conn().is_reusable()) {
                        kept = Some(lease);
                    } else {
                        drop(lease);
                    }
                }
                Attempt::Again(failure, _) => return Err(failure),
                Attempt::Done(result) => return result,
            }
            std::thread::sleep(backoff.next_delay());
        }
    }

    /// Runs `statements` as one batch on a leased connection.
    pub fn batch<I>(&self, statements: I) -> Result<Vec<Outcome>>
    where
        I: IntoIterator,
        I::Item: Into<Statement>,
    {
        self.batch_with(statements, Isolation::Default)
    }

    /// [`batch`](Self::batch) in a transaction of `isolation`.
    pub fn batch_with<I>(&self, statements: I, isolation: Isolation) -> Result<Vec<Outcome>>
    where
        I: IntoIterator,
        I::Item: Into<Statement>,
    {
        let statements: Vec<Statement> = statements.into_iter().map(Into::into).collect();
        let texts: Vec<&str> = statements.iter().map(Statement::text).collect();
        let mut recording = Recording::start(self.inner.config.config.telemetry.as_ref(), || {
            let (name, size) = batch_name(&texts);
            self.inner.operation(name, size, batch_text(&texts))
        });
        if statements.is_empty() {
            recording.end(None);
            return Ok(Vec::new());
        }
        let lease = self.lease_for(&mut recording, check_batch(&statements))?;
        lease.conn().batch_recorded(&statements, isolation, recording)
    }

    /// Closes the pool: it leases nothing more, waiting leases fail, idle connections close, and it returns once
    /// every lease was given back and its connection closed.
    pub fn close(&self) {
        let (idle, _) = self.inner.lock().close();
        self.inner.changed.notify_all();
        for conn in idle {
            conn.close().ok();
        }
        let mut state = self.inner.lock();
        while !state.is_empty() {
            state = self.inner.changed.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

fn closed() -> Error {
    Error::refused("the pool is closed")
}

/// Closes idle connections past their time, and those whose session ended, every eviction interval, until the pool
/// is gone or closed.
fn evict(pool: &Weak<PoolInner>, interval: Duration) {
    loop {
        let Some(inner) = pool.upgrade() else {
            return;
        };
        let deadline = Instant::now() + interval;
        let mut state = inner.lock();
        while !state.is_closed() && Instant::now() < deadline {
            let left = deadline.saturating_duration_since(Instant::now());
            // Woken early by any change of the pool, the thread lets go of the pool at least once a second, so a
            // dropped pool ends it soon.
            let wait = left.min(Duration::from_secs(1));
            state = inner.changed.wait_timeout(state, wait).unwrap_or_else(PoisonError::into_inner).0;
            if Arc::strong_count(&inner) == 1 {
                return;
            }
        }
        if state.is_closed() {
            return;
        }
        let evicted = state.evict(Instant::now(), inner.config.idle_timeout, Connection::is_reusable);
        drop(state);
        for conn in evicted {
            conn.close().ok();
        }
    }
}

/// A connection leased from a [`Pool`] to one holder; dropping the lease, or [`release`](Self::release), gives it
/// back, reset when its session holds state and closed when anything of it could still reach the next holder.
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
    pub fn query(&self, statement: impl Into<Statement>) -> Result<Rows> {
        self.conn().query(statement)
    }

    /// Sends a statement on the leased connection and returns its whole answer.
    pub fn execute(&self, statement: impl Into<Statement>) -> Result<Outcome> {
        self.conn().execute(statement)
    }

    /// Sends a Ping and returns the time its Pong took.
    pub fn ping(&self) -> Result<Duration> {
        self.conn().ping()
    }

    /// Resets the leased connection's session.
    pub fn reset(&self) -> Result<i32> {
        self.conn().reset()
    }

    /// Begins a transaction on the leased connection. The transaction borrows the lease, so the lease cannot be given
    /// back, by [`release`](Self::release) or a drop, while the transaction lives:
    ///
    /// ```compile_fail,E0505
    /// # fn example(pool: &mnemic::blocking::Pool) -> mnemic::Result<()> {
    /// let lease = pool.acquire()?;
    /// let tx = lease.begin()?;
    /// lease.release();
    /// tx.commit()
    /// # }
    /// ```
    pub fn begin(&self) -> Result<Transaction<'_>> {
        self.conn().begin()
    }

    /// Begins a transaction of `isolation` on the leased connection, which borrows the lease as [`begin`](Self::begin)'s
    /// does.
    pub fn begin_with(&self, isolation: Isolation) -> Result<Transaction<'_>> {
        self.conn().begin_with(isolation)
    }

    /// Runs `work` in a transaction on the leased connection.
    pub fn transaction<T, E, F>(&self, options: TransactionOptions, work: F) -> Result<T, E>
    where
        F: FnMut(&Transaction<'_>) -> Result<T, E>,
        E: From<Error> + Into<Box<dyn std::error::Error + Send + Sync>> + 'static,
    {
        self.conn().transaction(options, work)
    }

    /// Runs a batch on the leased connection.
    pub fn batch<I>(&self, statements: I) -> Result<Vec<Outcome>>
    where
        I: IntoIterator,
        I::Item: Into<Statement>,
    {
        self.conn().batch(statements)
    }

    /// Runs a batch of `isolation` on the leased connection.
    pub fn batch_with<I>(&self, statements: I, isolation: Isolation) -> Result<Vec<Outcome>>
    where
        I: IntoIterator,
        I::Item: Into<Statement>,
    {
        self.conn().batch_with(statements, isolation)
    }

    /// Runs a `SUBSCRIBE` on the leased connection; the subscription ends without an error when the lease is given
    /// back.
    pub fn subscribe(&self, statement: impl Into<Statement>) -> Result<Subscription> {
        self.conn().subscribe(statement)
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
    pub fn release(self) {}
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            self.pool.give_back(conn, self.since);
        }
    }
}
