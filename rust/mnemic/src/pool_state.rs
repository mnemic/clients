// SPDX-License-Identifier: Apache-2.0

//! The bookkeeping both pools share, without I/O: the idle connections, most recently returned first, the
//! connections leased and being opened within the pool's size, the leases waiting in arrival order, and what each
//! change hands to whom (`conventions.md#connection-pools`). A pool opens, probes, resets and closes connections and
//! wakes waiters as this says.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::config::Config;
use crate::error::{Error, Result};
use crate::groups::Timers;
use crate::known::KnownServer;
use crate::telemetry::PoolStats;

/// The most connections a pool holds, leased and idle together, by default.
pub const DEFAULT_POOL_SIZE: usize = 16;
/// How long a lease waits for a connection when every one is leased, by default.
pub const DEFAULT_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long an idle connection is kept, by default.
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(300);
/// How often idle connections past their time, and those whose session ended, are closed, by default.
pub const DEFAULT_EVICTION_INTERVAL: Duration = Duration::from_secs(60);
/// How recently a reused connection must have read a frame for its probe to be skipped, by default.
pub const DEFAULT_HEALTH_CHECK_BYPASS: Duration = Duration::from_millis(500);
/// How long a reused connection's probe may take before it is replaced, by default.
pub const DEFAULT_HEALTH_CHECK_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a returned connection's reset may take before it is closed, by default.
pub const DEFAULT_RESET_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a pool asks what became of a transaction function's `COMMIT` whose answer was lost, by default.
pub const DEFAULT_SETTLE_TIMEOUT: Duration = Duration::from_secs(30);

/// How a pool connects and how it keeps its connections: the [`Config`] every connection opens with, and the
/// pool's size and bounds, each one a convention's default (`conventions.md#defaults`).
#[derive(Clone, Debug)]
pub struct PoolConfig {
    pub(crate) config: Config,
    pub(crate) max_connections: usize,
    pub(crate) acquire_timeout: Duration,
    pub(crate) idle_timeout: Option<Duration>,
    pub(crate) health_check: bool,
    pub(crate) health_check_bypass: Duration,
    pub(crate) health_check_timeout: Duration,
    pub(crate) reset_timeout: Duration,
    pub(crate) eviction_interval: Duration,
    pub(crate) name: Option<String>,
    pub(crate) own_writes: bool,
    pub(crate) settle_timeout: Duration,
    pub(crate) servers_changed: Option<ServersChanged>,
    /// The timers of the rules, which only the conformance kit sets.
    pub(crate) timers: GroupTimers,
    /// Whether it opens a single connection, which it then lets go.
    pub(crate) single: bool,
}

/// The application's callback for a change of the servers.
#[derive(Clone)]
pub(crate) struct ServersChanged(pub(crate) Arc<Changed>);

type Changed = dyn Fn(&[KnownServer]) + Send + Sync;

impl std::fmt::Debug for ServersChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ServersChanged")
    }
}

/// The timers of working with several servers that are no part of the public API: those of the rules, how long a
/// connection awaits an answer before it asks whether its server is there, how long nothing may arrive then, and how short
/// that time is once another server took over, and how long a check has until its `Connect` is written and then for the
/// answer.
#[derive(Clone, Copy, Debug)]
pub(crate) struct GroupTimers {
    pub(crate) rules: Timers,
    pub(crate) liveness: Duration,
    pub(crate) silence: Duration,
    pub(crate) short_silence: Duration,
    pub(crate) check: Duration,
    pub(crate) sign_in: Duration,
}

/// What the rows or the subscription of a pool's call hold until they end: the lease of their connection.
pub(crate) trait Holder: Send + Sync {
    /// The rows ended with this error after the call had handed them to its caller.
    fn failed(&self, error: &Error);
}

pub(crate) type Hold = Box<dyn Holder>;

impl Default for GroupTimers {
    fn default() -> Self {
        Self {
            rules: Timers::default(),
            liveness: Duration::from_secs(10),
            silence: Duration::from_secs(5),
            short_silence: Duration::from_secs(2),
            check: Duration::from_secs(5),
            sign_in: Duration::from_secs(30),
        }
    }
}

impl PoolConfig {
    /// A pool of connections opened with `config`.
    #[must_use]
    pub fn new(config: Config) -> Self {
        Self {
            config,
            max_connections: DEFAULT_POOL_SIZE,
            acquire_timeout: DEFAULT_ACQUIRE_TIMEOUT,
            idle_timeout: Some(DEFAULT_IDLE_TIMEOUT),
            health_check: true,
            health_check_bypass: DEFAULT_HEALTH_CHECK_BYPASS,
            health_check_timeout: DEFAULT_HEALTH_CHECK_TIMEOUT,
            reset_timeout: DEFAULT_RESET_TIMEOUT,
            eviction_interval: DEFAULT_EVICTION_INTERVAL,
            name: None,
            own_writes: true,
            settle_timeout: DEFAULT_SETTLE_TIMEOUT,
            servers_changed: None,
            timers: GroupTimers::default(),
            single: false,
        }
    }

    /// A pool of connections to the server a URL names, read by [`Config::parse`].
    pub fn parse(url: &str) -> Result<Self> {
        Ok(Self::new(Config::parse(url)?))
    }

    /// The configuration every connection opens with.
    #[must_use]
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// The most connections the pool holds, leased and idle together; 16 by default.
    #[must_use]
    pub fn with_max_connections(mut self, connections: usize) -> Self {
        self.max_connections = connections;
        self
    }

    /// How long a lease waits for a connection when every one is leased before it fails with
    /// [`Error::PoolExhausted`]; 10 seconds by default, and zero fails at once.
    #[must_use]
    pub fn with_acquire_timeout(mut self, timeout: Duration) -> Self {
        self.acquire_timeout = timeout;
        self
    }

    /// How long an idle connection is kept; 5 minutes by default, and `None` keeps it.
    #[must_use]
    pub fn with_idle_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.idle_timeout = timeout;
        self
    }

    /// Whether a reused connection is probed with a Ping before it is leased, unless it read a frame within the
    /// bypass; on by default.
    #[must_use]
    pub fn with_health_check(mut self, probe: bool) -> Self {
        self.health_check = probe;
        self
    }

    /// How recently a reused connection must have read a frame for its probe to be skipped; 500 ms by default.
    #[must_use]
    pub fn with_health_check_bypass(mut self, bypass: Duration) -> Self {
        self.health_check_bypass = bypass;
        self
    }

    /// How long the probe's Pong may take before the connection is replaced; 2 seconds by default.
    #[must_use]
    pub fn with_health_check_timeout(mut self, timeout: Duration) -> Self {
        self.health_check_timeout = timeout;
        self
    }

    /// How long a returned connection's reset may take before the connection is closed; 5 seconds by default.
    #[must_use]
    pub fn with_reset_timeout(mut self, timeout: Duration) -> Self {
        self.reset_timeout = timeout;
        self
    }

    /// How often idle connections past their time, and those whose session ended, are closed; every minute by
    /// default.
    #[must_use]
    pub fn with_eviction_interval(mut self, interval: Duration) -> Self {
        self.eviction_interval = interval;
        self
    }

    /// Whether a declared read shows what this pool wrote before (`server-groups.md#read-your-own-writes`); on by default.
    /// Turn it off when many unrelated users share the pool and read more than they write.
    #[must_use]
    pub fn with_own_writes(mut self, own_writes: bool) -> Self {
        self.own_writes = own_writes;
        self
    }

    /// How long a transaction function asks a server group what became of a `COMMIT` whose answer was lost before it fails
    /// with [`Error::TransactionOutcomeUnknown`]; 30 seconds by default.
    #[must_use]
    pub fn with_settle_timeout(mut self, timeout: Duration) -> Self {
        self.settle_timeout = timeout;
        self
    }

    /// Calls `changed` with the servers the pool knows whenever one of them changed its state, address or role. One call
    /// runs at a time, away from the statements of the application, and one that a newer view replaced meanwhile is passed
    /// over. A panic in it is caught.
    #[must_use]
    pub fn with_servers_changed(mut self, changed: impl Fn(&[KnownServer]) + Send + Sync + 'static) -> Self {
        self.servers_changed = Some(ServersChanged(Arc::new(changed)));
        self
    }

    /// The pool's name in its metrics, `db.client.connection.pool.name`; by default its host, port and database.
    #[must_use]
    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// The pool's name in its metrics.
    #[must_use]
    pub fn name(&self) -> String {
        self.name
            .clone()
            .unwrap_or_else(|| format!("{}:{}/{}", self.config.host, self.config.port, self.config.database))
    }

    pub(crate) fn check(&self) -> Result<()> {
        self.config.check()?;
        if self.max_connections == 0 {
            return Err(Error::refused("a pool holds at least one connection"));
        }
        if self.settle_timeout.is_zero() {
            return Err(Error::refused("the time to settle a lost commit is positive"));
        }
        if self.health_check_timeout.is_zero() || self.reset_timeout.is_zero() || self.eviction_interval.is_zero() {
            return Err(Error::refused("the probe, reset and eviction intervals of a pool are positive"));
        }
        Ok(())
    }
}

/// What a lease gets when it asks for a connection.
pub(crate) enum Acquire<C> {
    /// An idle connection, now leased; it is probed before it is handed over.
    Idle(C),
    /// Room for a new connection, now counted as opening.
    Open,
    /// Nothing yet: the lease waits under this ticket.
    Wait(u64),
    /// The pool is closed.
    Closed,
}

/// What a waiting lease was handed.
pub(crate) enum Grant<C> {
    /// A connection given back, now leased to it.
    Connection(C),
    /// Room for a new connection, now counted as opening.
    Open,
    /// The pool closed.
    Closed,
}

struct Idle<C> {
    conn: C,
    since: Instant,
}

/// One pool's connections, by state. `W` is how a waiting lease is woken.
pub(crate) struct PoolState<C, W> {
    max: usize,
    /// How many connections are opened at once at most.
    most_opening: usize,
    /// Rises when every connection the pool holds is to be closed: one leased before is closed when it comes back.
    generation: u64,
    idle: Vec<Idle<C>>,
    used: usize,
    opening: usize,
    waiters: VecDeque<(u64, W)>,
    grants: HashMap<u64, Grant<C>>,
    next_ticket: u64,
    closed: bool,
}

impl<C, W> PoolState<C, W> {
    pub(crate) fn new(max: usize) -> Self {
        Self {
            max,
            most_opening: usize::MAX,
            generation: 0,
            idle: Vec::new(),
            used: 0,
            opening: 0,
            waiters: VecDeque::new(),
            grants: HashMap::new(),
            next_ticket: 1,
            closed: false,
        }
    }

    fn total(&self) -> usize {
        self.idle.len() + self.used + self.opening
    }

    fn has_room(&self) -> bool {
        !self.closed && self.total() < self.max && self.opening < self.most_opening
    }

    /// Has at most `most` connections opened at once, waking the leases a higher number gives room to.
    pub(crate) fn open_at_most(&mut self, most: usize) -> Vec<W> {
        self.most_opening = most;
        self.grant_room()
    }

    /// Whether every connection is leased or being opened, so that only the application's own limit holds a lease back.
    pub(crate) fn is_full(&self) -> bool {
        self.used + self.opening >= self.max
    }

    /// The connections leased or being opened.
    pub(crate) fn in_use(&self) -> usize {
        self.used + self.opening
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    /// Takes every idle connection out of the pool to close, and has the leased ones closed when they come back.
    pub(crate) fn retire(&mut self) -> (Vec<C>, Vec<W>) {
        self.generation += 1;
        let idle = self.idle.drain(..).map(|idle| idle.conn).collect();
        (idle, self.grant_room())
    }

    /// The idle connections.
    pub(crate) fn idle(&self) -> impl Iterator<Item = &C> {
        self.idle.iter().map(|idle| &idle.conn)
    }

    /// Whether leases wait for a connection, or were handed one they did not take yet.
    pub(crate) fn is_awaited(&self) -> bool {
        !self.waiters.is_empty() || !self.grants.is_empty()
    }

    /// Takes in a connection opened elsewhere, unless there is no place for it.
    pub(crate) fn adopt(&mut self, conn: C, now: Instant) -> std::result::Result<Option<W>, C> {
        if self.closed || self.total() >= self.max {
            return Err(conn);
        }
        self.used += 1;
        self.give_back(conn, now)
    }

    /// A lease asks for a connection: the most recently returned idle one, room to open one while the pool holds
    /// fewer than its size, or a place in the queue, `wake` waking it once something is handed to it.
    pub(crate) fn acquire(&mut self, wake: impl FnOnce() -> W) -> Acquire<C> {
        if self.closed {
            return Acquire::Closed;
        }
        if self.waiters.is_empty() {
            if let Some(idle) = self.idle.pop() {
                self.used += 1;
                return Acquire::Idle(idle.conn);
            }
            if self.has_room() {
                self.opening += 1;
                return Acquire::Open;
            }
        }
        let ticket = self.next_ticket;
        self.next_ticket += 1;
        self.waiters.push_back((ticket, wake()));
        Acquire::Wait(ticket)
    }

    /// What was handed to a waiting lease, if anything was.
    pub(crate) fn take_grant(&mut self, ticket: u64) -> Option<Grant<C>> {
        self.grants.remove(&ticket)
    }

    /// A lease stops waiting; what was handed to it meanwhile comes back to the caller to give back.
    pub(crate) fn cancel_wait(&mut self, ticket: u64) -> Option<Grant<C>> {
        self.waiters.retain(|(t, _)| *t != ticket);
        self.grants.remove(&ticket)
    }

    /// A connection being opened opened, and is leased to its opener; the next waiting lease may open one.
    pub(crate) fn opened(&mut self) -> Vec<W> {
        self.opening -= 1;
        self.used += 1;
        self.grant_room()
    }

    /// A connection being opened failed to open; its room goes to the next waiting lease.
    pub(crate) fn open_failed(&mut self) -> Vec<W> {
        self.opening -= 1;
        self.grant_room()
    }

    /// A leased connection was closed and leaves the pool; its room goes to the next waiting lease.
    pub(crate) fn discard(&mut self) -> Vec<W> {
        self.used -= 1;
        self.grant_room()
    }

    fn grant_room(&mut self) -> Vec<W> {
        let mut wakes = Vec::new();
        while self.has_room() {
            let Some((ticket, wake)) = self.waiters.pop_front() else {
                break;
            };
            self.opening += 1;
            self.grants.insert(ticket, Grant::Open);
            wakes.push(wake);
        }
        wakes
    }

    /// A leased connection comes back fit for reuse: to the next waiting lease, or to the idle ones; once the pool
    /// closed, back to the caller to close.
    pub(crate) fn give_back(&mut self, conn: C, now: Instant) -> std::result::Result<Option<W>, C> {
        if self.closed {
            self.used -= 1;
            return Err(conn);
        }
        if let Some((ticket, wake)) = self.waiters.pop_front() {
            self.grants.insert(ticket, Grant::Connection(conn));
            return Ok(Some(wake));
        }
        self.used -= 1;
        self.idle.push(Idle { conn, since: now });
        Ok(None)
    }

    /// The idle connections past `timeout`, or that `alive` finds ended, taken out of the pool to close.
    pub(crate) fn evict(&mut self, now: Instant, timeout: Option<Duration>, alive: impl Fn(&C) -> bool) -> Vec<C> {
        let (keep, evicted): (Vec<_>, Vec<_>) = std::mem::take(&mut self.idle).into_iter().partition(|idle| {
            alive(&idle.conn) && timeout.is_none_or(|t| now.saturating_duration_since(idle.since) < t)
        });
        self.idle = keep;
        evicted.into_iter().map(|idle| idle.conn).collect()
    }

    /// Closes the pool: it leases nothing more, its idle connections come back to close, and every waiting lease is
    /// told.
    pub(crate) fn close(&mut self) -> (Vec<C>, Vec<W>) {
        self.closed = true;
        let idle = self.idle.drain(..).map(|idle| idle.conn).collect();
        let waiters = self.waiters.drain(..).map(|(ticket, wake)| {
            self.grants.insert(ticket, Grant::Closed);
            wake
        });
        (idle, waiters.collect())
    }

    /// Whether every connection left the pool: none idle, leased or being opened.
    pub(crate) fn is_empty(&self) -> bool {
        self.total() == 0
    }

    pub(crate) fn stats(&self) -> PoolStats {
        PoolStats {
            idle: self.idle.len(),
            used: self.used,
            opening: self.opening,
            pending: self.waiters.len(),
            max: self.max,
        }
    }
}
