// SPDX-License-Identifier: Apache-2.0

//! The bookkeeping both pools share, without I/O: the idle connections, most recently returned first, the
//! connections leased and being opened within the pool's size, the leases waiting in arrival order, and what each
//! change hands to whom (`conventions.md#connection-pools`). A pool opens, probes, resets and closes connections and
//! wakes waiters as this says.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use crate::config::Config;
use crate::error::{Error, Result};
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
        if self.health_check_timeout.is_zero() || self.reset_timeout.is_zero() || self.eviction_interval.is_zero() {
            return Err(Error::refused("the probe, reset and eviction intervals of a pool are positive"));
        }
        Ok(())
    }

    /// The server's host and port, as a refusal names them.
    pub(crate) fn address(&self) -> String {
        if self.config.host.contains(':') {
            format!("[{}]:{}", self.config.host, self.config.port)
        } else {
            format!("{}:{}", self.config.host, self.config.port)
        }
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
            if self.total() < self.max {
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

    /// A connection being opened opened, and is leased to its opener.
    pub(crate) fn opened(&mut self) {
        self.opening -= 1;
        self.used += 1;
    }

    /// A connection being opened failed to open; its room goes to the next waiting lease.
    pub(crate) fn open_failed(&mut self) -> Option<W> {
        self.opening -= 1;
        self.grant_room()
    }

    /// A leased connection was closed and leaves the pool; its room goes to the next waiting lease.
    pub(crate) fn discard(&mut self) -> Option<W> {
        self.used -= 1;
        self.grant_room()
    }

    fn grant_room(&mut self) -> Option<W> {
        if self.closed || self.total() >= self.max {
            return None;
        }
        let (ticket, wake) = self.waiters.pop_front()?;
        self.opening += 1;
        self.grants.insert(ticket, Grant::Open);
        Some(wake)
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

    pub(crate) fn is_closed(&self) -> bool {
        self.closed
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
