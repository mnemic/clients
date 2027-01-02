// SPDX-License-Identifier: Apache-2.0

//! The pool on tokio (`conventions.md#connection-pools`, `server-groups.md`): the types an application uses, and the
//! [`Transport`] the shared pool of `groups/hub.rs` opens connections and waits by.

use std::borrow::Cow;
use std::future::{Future, poll_fn};
use std::pin::pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::{Duration, Instant};

use mnemic_protocol::{Position, ServerReport, SessionState, Uuid};
use tokio::sync::Notify;

use crate::address::{Reads, ServerAddress};
use crate::async_conn::{Connection, Rows, Subscription};
use crate::async_tx::{Transaction, attempt};
use crate::config::Config;
use crate::error::{Error, Result};
use crate::groups::hub::{Hub, Leased, Signal, Stop, Transport, Want, Wire, closed, stats_source};
use crate::groups::sent_again;
use crate::groups::work::{Begun, Done, Job, Runner, Settling, Tries, Verdict, next_run};
use crate::known::{KnownServer, TransactionOutcome};
use crate::outcome::Outcome;
use crate::pool_state::PoolConfig;
use crate::session::Witness;
use crate::statement::{Statement, check_batch};
use crate::telemetry::{PoolInfo, PoolStats, Recording};
use crate::transaction::{Attempt, Isolation, Next, Sender, TransactionOptions};

/// Tokio's tasks and timers.
pub(crate) struct Tokio {
    runtime: tokio::runtime::Handle,
}

impl Signal for Notify {
    fn raise(&self) {
        self.notify_one();
    }

    async fn wait(&self, until: Option<Instant>) {
        match until {
            Some(until) => drop(tokio::time::timeout_at(until.into(), self.notified()).await),
            None => self.notified().await,
        }
    }
}

impl Wire for Connection {
    fn last_received(&self) -> Instant {
        Self::last_received(self)
    }

    fn is_reusable(&self) -> bool {
        Self::is_reusable(self)
    }

    fn holds_session_state(&self) -> bool {
        Self::holds_session_state(self)
    }

    fn awaited_requests(&self) -> usize {
        Self::awaited_requests(self)
    }

    fn report(&self) -> Option<Arc<ServerReport>> {
        self.server_report()
    }

    fn abort(&self, reason: &str) {
        Self::abort(self, reason);
    }

    async fn finish(&self) {
        self.close().await.ok();
    }

    fn probe(&self, awaiting: bool, within: Option<Duration>) {
        self.shared().with(|s, now| s.probe(awaiting, within, now));
    }

    async fn answers(&self, within: Duration) -> bool {
        matches!(tokio::time::timeout(within, self.ping()).await, Ok(Ok(_)))
    }

    async fn settles(&self, within: Duration) -> bool {
        let settled = poll_fn(|cx| self.shared().with(|s, _| s.poll_idle(Some(cx.waker()))));
        tokio::time::timeout(within, settled).await.is_ok()
    }

    async fn resets(&self, within: Duration) -> bool {
        matches!(tokio::time::timeout(within, self.reset()).await, Ok(Ok(_)))
    }
}

impl Transport for Tokio {
    type Conn = Connection;
    type Signal = Notify;

    async fn connect(
        config: Config,
        witness: Arc<dyn Witness>,
        stop: Arc<Stop>,
        until: Option<Instant>,
    ) -> Option<Result<Connection>> {
        let raised = Arc::new(Notify::new());
        let raise = Arc::clone(&raised);
        stop.on_raise(move || raise.notify_one());
        let mut opened = pin!(Connection::open(&config, Some(witness)));
        let mut given_up = pin!(Signal::wait(&*raised, until));
        poll_fn(|cx| {
            if let Poll::Ready(opened) = opened.as_mut().poll(cx) {
                return Poll::Ready(Some(opened));
            }
            given_up.as_mut().poll(cx).map(|()| None)
        })
        .await
    }

    fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) {
        drop(self.runtime.spawn(task));
    }

    fn give_back(&self, task: impl Future<Output = ()> + Send + 'static) {
        self.spawn(task);
    }
}

impl Runner for Tokio {
    type Rows = Rows;
    type Subscription = Subscription;

    async fn run(leased: Leased<Self>, job: &Job<'_>, follows: bool, recording: Recording) -> Result<Done<Self>> {
        let conn = leased.conn().clone();
        match job {
            Job::Execute(statement) => {
                let sender = Sender::Application { collected: true };
                let result = conn.execute_recorded(statement, recording, &sender).await;
                leased.release().await;
                result.map(Done::Outcome)
            }
            Job::Query(statement) => {
                let mut rows = conn.query_recorded(statement, recording, Some(Box::new(leased))).await?;
                if follows {
                    rows.read_first().await?;
                }
                Ok(Done::Rows(rows.handed_out()))
            }
            Job::Subscribe(statement) => {
                conn.subscribe_recorded(statement, recording, Some(Box::new(leased))).await.map(Done::Subscription)
            }
            Job::Batch(statements, isolation) => {
                let result = conn.batch_recorded(statements, *isolation, recording).await;
                leased.release().await;
                result.map(Done::Outcomes)
            }
        }
    }

    async fn ask(conn: &Connection, statement: &Statement, until: Instant) -> Option<Result<Outcome>> {
        let asked = conn.execute_recorded(statement, conn.shared().record(statement.text()), &Sender::Question);
        tokio::time::timeout_at(until.into(), asked).await.ok()
    }
}

/// A pool of connections of one [`PoolConfig`], for tokio: the same database, user, password and TLS settings for every
/// connection, so no lease ever gets a connection opened otherwise. A `Pool` is a handle whose clones share one pool;
/// connections open as leases need them, up to its size for each server, and idle ones close after their time.
///
/// Where a server tells of its server group, the pool works with all of it by itself: each statement goes to a server that
/// fits, writes to the one that takes writes, and work that another server's takeover cut short is sent again where that is
/// safe (`server-groups.md`).
#[derive(Clone)]
pub struct Pool {
    hub: Arc<Hub<Tokio>>,
    /// Shared by the clones alone, so that the metrics end with the last of them.
    _handles: Arc<()>,
}

impl std::fmt::Debug for Pool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pool")
            .field("name", &self.hub.config.name())
            .field("stats", &self.stats())
            .finish_non_exhaustive()
    }
}

impl Pool {
    /// A pool of connections to the server or the servers a URL names, with the conventions' defaults. It must be made
    /// inside a tokio runtime, whose tasks give leases back, close idle connections and watch the servers of a group.
    pub fn new(url: &str) -> Result<Self> {
        Self::with_config(PoolConfig::parse(url)?)
    }

    /// A pool as `config` says, made inside a tokio runtime.
    pub fn with_config(config: PoolConfig) -> Result<Self> {
        config.check()?;
        let runtime = tokio::runtime::Handle::try_current()
            .map_err(|_| Error::refused("a tokio pool is made inside a tokio runtime; use mnemic::blocking::Pool"))?;
        let transport = Tokio { runtime };
        let info = PoolInfo {
            name: config.name(),
            namespace: (!config.config.is_server_level()).then(|| config.config.database.clone()),
            server_address: config.config.host.clone(),
            server_port: config.config.port,
        };
        let telemetry = config.config.telemetry.clone();
        let handles = Arc::new(());
        let hub = Hub::new(config, transport, |weak| telemetry.map(|t| t.pool(&info, stats_source(weak, &handles))));
        hub.start_keeper();
        Ok(Self { hub, _handles: handles })
    }

    /// The pool's connections now, those to every server together.
    #[must_use]
    pub fn stats(&self) -> PoolStats {
        self.hub.stats()
    }

    /// The configuration the pool was made with.
    #[must_use]
    pub fn config(&self) -> &PoolConfig {
        &self.hub.config
    }

    /// The servers the pool knows now, in the order it learned of them.
    #[must_use]
    pub fn servers(&self) -> Vec<KnownServer> {
        self.hub.servers()
    }

    /// The highest position of the pool's database that any answer told, once one did: a read
    /// [`after`](Statement::with_after) it shows everything this pool wrote.
    #[must_use]
    pub fn position(&self) -> Option<Position> {
        self.hub.position()
    }

    /// Asks the server that takes writes what became of a transaction, by the id an
    /// [`Error::TransactionOutcomeUnknown`] carries (`server-groups.md#a-lost-commit`). `age` is how long ago it began at
    /// least; never give too short a time, since the server may then take a transaction it forgot for one it never saw.
    /// Without an age, or past one day, a transaction the server has no trace of is [`TransactionOutcome::Unknown`].
    pub async fn transaction_outcome(&self, transaction: Uuid, age: Option<Duration>) -> Result<TransactionOutcome> {
        self.hub.outcome_of(transaction, age).await
    }

    /// Leases a connection to the caller alone until the [`Lease`] is given back: an idle one, the most recently
    /// returned first and probed with a Ping unless it read a frame just before, or a new one while the pool holds
    /// fewer than its size; otherwise the lease waits in arrival order, and fails with [`Error::PoolExhausted`] once
    /// its wait passed. Dropping the future stops the wait. Of a server group it is the server that takes writes, on which the
    /// lease then stays.
    pub async fn acquire(&self) -> Result<Lease> {
        let leased = self.hub.lease(&mut Want::writes()).await?;
        Ok(Lease { leased, reads: None })
    }

    /// [`acquire`](Self::acquire) of a server that fits `reads` and the pool's
    /// [`Config::with_staleness`](crate::Config::with_staleness), whatever the pool's own
    /// [`Config::with_reads`](crate::Config::with_reads) says. The queries of the lease are declared reads, unless `reads` is
    /// [`Reads::Writable`]; it shows the pool's own writes as the pool's queries do.
    pub async fn acquire_read(&self, reads: Reads) -> Result<Lease> {
        let staleness = self.hub.config.config.staleness();
        let mut want = Want { reads, staleness, ..Want::writes() };
        let leased = self.hub.lease(&mut want).await?;
        Ok(Lease { leased, reads: Some(want) })
    }

    /// Leases a connection for one statement and returns its whole answer. It goes to the server that takes writes, unless
    /// the statement itself says where it may be read ([`Statement::with_reads`]).
    pub async fn execute(&self, statement: impl Into<Statement>) -> Result<Outcome> {
        let statement = statement.into();
        let checked = statement.check();
        match self.hub.run(Job::Execute(Cow::Owned(statement)), checked).await? {
            Done::Outcome(outcome) => Ok(outcome),
            _ => Err(mixed()),
        }
    }

    /// Leases a connection for one statement and returns its rows, which hold the lease until they ran out or are
    /// dropped. Of a server group it goes where the pool's [`Config::with_reads`](crate::Config::with_reads) or the
    /// statement's own [`Statement::with_reads`] says, and the rows are returned once the first of them arrived, so that a
    /// query cut off before is sent again.
    pub async fn query(&self, statement: impl Into<Statement>) -> Result<Rows> {
        let statement = statement.into();
        let checked = statement.check();
        match self.hub.run(Job::Query(Cow::Owned(statement)), checked).await? {
            Done::Rows(rows) => Ok(rows),
            _ => Err(mixed()),
        }
    }

    /// Leases a connection for a `SUBSCRIBE` statement and returns its subscription, which holds the lease, and so
    /// keeps the connection out of the pool, until it ends; the lease is then reset as it goes back. It stays on its
    /// server, and ends when that server does.
    pub async fn subscribe(&self, statement: impl Into<Statement>) -> Result<Subscription> {
        let statement = statement.into();
        let checked = statement.check_subscribe();
        match self.hub.run(Job::Subscribe(Cow::Owned(statement)), checked).await? {
            Done::Subscription(subscription) => Ok(subscription),
            _ => Err(mixed()),
        }
    }

    /// Runs `work` in a transaction on a leased connection, as [`Connection::transaction`] does, and runs it again
    /// where its deciding failure says, within the same attempts: on the same lease after an error of a retryable
    /// class while the connection serves, and on a new lease when the connection ended before the `COMMIT` was
    /// written, a `SessionTerminated` that failed a statement or the `COMMIT` included, or after a retryable error.
    ///
    /// With a server group it chooses the server that takes writes anew for each attempt, and only those that ended in a
    /// `Conflict` or a `ResourcePressure` count among the attempts. When the server changed or went away, `work` runs again
    /// as soon as another takes writes, for up to [`Config::with_select_timeout`](crate::Config::with_select_timeout), and
    /// then the call fails with what ended its last attempt, or with an [`Error::NoServer`] that has it as its source. With
    /// one attempt allowed, `work` runs once whatever ended it. When the answer to the `COMMIT`
    /// is lost, it asks what became of the transaction for up to [`PoolConfig::with_settle_timeout`], returns what `work`
    /// returned when it committed and runs `work` again when it did not. Dropping the future while the COMMIT has no answer
    /// leaves its outcome unknown.
    pub async fn transaction<T, E, F>(&self, options: TransactionOptions, work: F) -> Result<T, E>
    where
        F: AsyncFnOnce(&Transaction<'_>) -> Result<T, E> + Clone,
        E: From<Error> + Into<Box<dyn std::error::Error + Send + Sync>> + 'static,
    {
        let result = self.transact(options, work).await;
        self.hub.measured(result)
    }

    async fn transact<T, E, F>(&self, options: TransactionOptions, work: F) -> Result<T, E>
    where
        F: AsyncFnOnce(&Transaction<'_>) -> Result<T, E> + Clone,
        E: From<Error> + Into<Box<dyn std::error::Error + Send + Sync>> + 'static,
    {
        let (hub, until) = (&self.hub, options.until());
        let mut tries = Tries::new(options.retry());
        tries.want.until = until;
        let mut kept: Option<Leased<Tokio>> = None;
        loop {
            let at = Begun::now();
            let (leased, begin) = if let Some(leased) = kept.take() {
                (leased, None)
            } else {
                // The attempt's operation is its BEGIN TRANSACTION from before the lease, so one the pool leases no
                // connection is an operation with the pool's failure (`conventions.md#telemetry`).
                let mut begin = hub.record_statement(options.isolation().begin());
                match hub.lease_for(&mut tries.want, &mut begin, Ok(())).await {
                    Ok(leased) => (leased, Some(begin)),
                    Err(error) => return Err(tries.unleased(error)),
                }
            };
            let (server, follows) = (leased.server(), hub.follows());
            let attempted = attempt(leased.conn(), options.isolation(), work.clone(), begin, (follows, until)).await;
            let mut failed = match attempted {
                Attempt::Done(result) => {
                    leased.release().await;
                    return result;
                }
                Attempt::Failed(failed) => *failed,
            };
            // With one server alone every attempt counts. A retryable error runs the function again on the same connection
            // while it serves, and on a new lease once it ended, as the end of the connection does.
            let alone = failed.next();
            let mut next = match alone {
                _ if follows => next_run(&failed),
                Next::Stop => sent_again::Next::Fail,
                Next::Retry | Next::RetryElsewhere => sent_again::Next::Again,
            };
            let settling = Settling::new(hub, next == sent_again::Next::Settle);
            if !follows && alone.here(leased.conn().is_open() && leased.conn().is_reusable()) {
                kept = Some(leased);
            } else {
                leased.release().await;
            }
            if next == sent_again::Next::Settle {
                let Some((value, transaction)) = failed.commit.take() else {
                    return Err(failed.error);
                };
                match hub.settle(settling, transaction, at).await {
                    Verdict::Committed => return Ok(value),
                    Verdict::Unknown => return Err(E::from(hub.unsettled(failed.deciding, transaction))),
                    Verdict::NotCommitted => {
                        failed.deciding = failed.deciding.not_committed();
                        failed.error = E::from(failed.deciding.clone());
                        next = sent_again::Next::Changed;
                    }
                }
            }
            tries.again(hub, server, next, &failed.deciding, failed.error).await?;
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

    /// [`batch`](Self::batch) in a transaction of `isolation`. With a server group, a batch that failed before its `COMMIT`
    /// was written is sent again as a lone statement is, when each of its statements begins with `FROM`, `WITH`, `INSERT`,
    /// `UPDATE`, `REPLACE`, `DELETE`, `SEAL` or `UNSEAL`. Any other may commit by itself, as `COMMIT` and `GRANT` do, so a
    /// batch with one is sent again only when nothing of it was written.
    pub async fn batch_with<I>(&self, statements: I, isolation: Isolation) -> Result<Vec<Outcome>>
    where
        I: IntoIterator,
        I::Item: Into<Statement>,
    {
        let statements: Vec<Statement> = statements.into_iter().map(Into::into).collect();
        if statements.is_empty() {
            self.hub.record_job(&Job::Batch(&statements, isolation)).end(None);
            return Ok(Vec::new());
        }
        match self.hub.run(Job::Batch(&statements, isolation), check_batch(&statements)).await? {
            Done::Outcomes(outcomes) => Ok(outcomes),
            _ => Err(mixed()),
        }
    }

    #[cfg(all(test, feature = "tokio", feature = "blocking"))]
    pub(crate) fn hub(&self) -> &Hub<Tokio> {
        &self.hub
    }

    #[cfg(all(test, feature = "tokio", feature = "blocking"))]
    pub(crate) fn is_at_rest(&self) -> bool {
        self.hub.is_at_rest()
    }

    /// Closes the pool: it leases nothing more, waiting leases fail, idle connections close, and it returns once
    /// every lease was given back and its connection closed, the pool's subscriptions' included. A transaction function
    /// that asks what became of its `COMMIT` ends with an unknown outcome.
    pub async fn close(&self) {
        self.hub.close().await;
    }
}

fn mixed() -> Error {
    Error::refused("the pool answered with something else than it was asked for")
}

/// Opens a connection to the server a configuration asks for, of several or of a server group, which it then stays on.
pub(crate) async fn connect_one(config: &Config) -> Result<Connection> {
    let mut settings = PoolConfig::new(config.clone()).with_max_connections(1);
    settings.single = true;
    let hub = Hub::new(settings, Tokio { runtime: tokio::runtime::Handle::current() }, |_| None);
    let mut want = Want { reads: config.reads(), staleness: config.staleness(), ..Want::writes() };
    let leased = hub.lease(&mut want).await?;
    // The hub ends here, and with it whatever still looks at the other servers.
    hub.detach(leased).ok_or_else(closed)
}

/// A connection leased from a [`Pool`] to one holder. Its statements run on that connection alone, so a session's
/// state, a transaction, a migration or `SET`, is the holder's; dropping the lease, or
/// [`release`](Self::release), gives it back. A connection that still awaits an answer when it comes back is
/// closed, and one whose session holds state is reset first, and closed when the reset fails or takes too long.
pub struct Lease {
    leased: Leased<Tokio>,
    /// What its queries are declared reads by, for one that [`Pool::acquire_read`] leased.
    reads: Option<Want>,
}

impl std::fmt::Debug for Lease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lease").field("connection", self.leased.conn()).finish_non_exhaustive()
    }
}

impl Lease {
    pub(crate) fn conn(&self) -> &Connection {
        self.leased.conn()
    }

    /// The server the lease is on.
    #[must_use]
    pub fn server_address(&self) -> Option<&ServerAddress> {
        self.leased.address()
    }

    /// Sends a statement on the leased connection and returns once its answer began.
    pub async fn query(&self, statement: impl Into<Statement>) -> Result<Rows> {
        let mut statement = statement.into();
        if let Some(want) = self.reads.as_ref().filter(|_| statement.reads().is_none()) {
            let own =
                Want { staleness: statement.staleness().or(want.staleness), after: statement.after()?, ..want.clone() };
            let timeout = statement.timeout();
            statement = statement.prepared(self.leased.hub().bounds(&own), timeout);
        }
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

    /// Begins a transaction on the leased connection. Tasks that share the lease can lose its connection, as
    /// [`Connection::begin`] says. The transaction borrows the lease, so the lease cannot be given back, by
    /// [`release`](Self::release) or a drop, while the transaction lives, and nothing of it reaches the connection once
    /// its next holder has it (`conventions.md#connection-pools`):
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
        F: AsyncFnOnce(&Transaction<'_>) -> Result<T, E> + Clone,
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
    pub async fn release(self) {
        self.leased.release().await;
    }
}
