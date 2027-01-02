// SPDX-License-Identifier: Apache-2.0

//! What a pool holds, for both transports: the [`Rules`], the connections of each server, the watches and the calls that
//! wait, all under one lock, and every way a call gets a connection and gives it back (`server-groups.md#pools-and-watches`,
//! `conventions.md#connection-pools`). A [`Transport`] opens connections and waits; the futures of the blocking one block
//! where they would wait and are ready at their first poll.
//!
//! **Locks are taken in this order:** a session's, the [`Line`]'s of its connection, the hub's. A session tells its line
//! what it read while it is locked, so no caller sees an answer before the rules know what it says. Under the hub's lock
//! no connection is used or dropped: what is to be closed, woken, opened or pinged is collected in [`After`], and
//! [`Hub::carry_out`] does it once no lock is held. A failure that follows from that comes back as another event.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use mnemic_protocol::{DeclaredRead, ErrorClass, Features, Position, ServerReport, Uuid};

use super::sent_again::Next;
use super::{Answer, Ask, Attempts, CallKey, Decision, Failure, Left, Link, Options, Refusal, Rules};
use super::{ServerKey, Way};
use crate::address::{Reads, ServerAddress, staleness_ms};
use crate::config::{CertificateFingerprint, Config, Opening};
use crate::error::{CancelReason, Cancelled, Error, PoolExhausted, Result};
use crate::known::{KnownServer, NoServer};
use crate::pool_state::{Acquire, Grant, Holder, PoolConfig, PoolState};
use crate::session::{CarryOut, Ending, Notice, Witness};
use crate::telemetry::{PoolRecord, PoolStats, PoolStatsSource};
use crate::transaction::{RetryPolicy, is_unknown};

/// Wakes one waiter, now or as soon as it waits.
pub(crate) trait Signal: Default + Send + Sync + 'static {
    fn raise(&self);
    /// Waits until it is raised, or until `until`.
    fn wait(&self, until: Option<Instant>) -> impl Future<Output = ()> + Send;
}

/// A connection, as the hub uses it.
pub(crate) trait Wire: Clone + Send + Sync + 'static {
    fn last_received(&self) -> Instant;
    fn is_reusable(&self) -> bool;
    fn holds_session_state(&self) -> bool;
    fn awaited_requests(&self) -> usize;
    fn report(&self) -> Option<Arc<ServerReport>>;
    /// Closes it at once, without waiting.
    fn abort(&self, reason: &str);
    /// Closes it and waits until its end is on its way.
    fn finish(&self) -> impl Future<Output = ()> + Send;
    /// Asks with a Ping whether the server is there, without waiting; `awaiting`, only while a request awaits its answer.
    /// `within` is how long nothing may arrive then, in place of the connection's own time, also after a Ping under way.
    fn probe(&self, awaiting: bool, within: Option<Duration>);
    /// Whether a Pong came in time.
    fn answers(&self, within: Duration) -> impl Future<Output = bool> + Send;
    /// Whether every answer given up on ended in time.
    fn settles(&self, within: Duration) -> impl Future<Output = bool> + Send;
    /// Whether the session was reset in time.
    fn resets(&self, within: Duration) -> impl Future<Output = bool> + Send;
}

/// How a pool of one of the two APIs opens connections, waits and runs what nobody waits for.
pub(crate) trait Transport: Sized + Send + Sync + 'static {
    type Conn: Wire;
    type Signal: Signal;
    /// Opens a connection; `None` once `stop` was raised or `until` passed, with nothing of it left.
    fn connect(
        config: Config,
        witness: Arc<dyn Witness>,
        stop: Arc<Stop>,
        until: Option<Instant>,
    ) -> impl Future<Output = Option<Result<Self::Conn>>> + Send;
    /// Runs `task` in the background, or drops it where nothing runs any more.
    fn spawn(&self, task: impl Future<Output = ()> + Send + 'static);
    /// Runs what gives a connection back, which a drop started.
    fn give_back(&self, task: impl Future<Output = ()> + Send + 'static);
}

type Hook = Box<dyn FnOnce() + Send>;

/// Ends an opening from outside.
#[derive(Default)]
pub(crate) struct Stop(Mutex<(bool, Option<Hook>)>);

impl Stop {
    pub(crate) fn raise(&self) {
        let hook = {
            let mut state = lock(&self.0);
            state.0 = true;
            state.1.take()
        };
        if let Some(hook) = hook {
            hook();
        }
    }

    #[cfg(feature = "blocking")]
    pub(crate) fn is_raised(&self) -> bool {
        lock(&self.0).0
    }

    /// The opening is over, and raising it does nothing any more. Returns whether it was raised before.
    #[cfg(feature = "blocking")]
    pub(crate) fn is_over(&self) -> bool {
        let mut state = lock(&self.0);
        state.1 = None;
        state.0
    }

    /// Has `hook` called when it is raised, in place of the one before, and at once when it was.
    pub(crate) fn on_raise(&self, hook: impl FnOnce() + Send + 'static) {
        let before = {
            let mut state = lock(&self.0);
            if state.0 {
                Some(Box::new(hook) as Hook)
            } else {
                state.1 = Some(Box::new(hook));
                None
            }
        };
        if let Some(hook) = before {
            hook();
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a test does when an opening is over; it is given a way to ask whether every server is up.
#[cfg(test)]
pub(crate) type OpeningOver = Box<dyn FnOnce(&dyn Fn() -> bool) + Send>;

/// Numbers that need no secrecy, xorshift64*.
pub(crate) struct Draws(u64);

impl Draws {
    fn new() -> Self {
        Self(std::collections::hash_map::RandomState::new().build_hasher().finish() | 1)
    }

    /// A number from 0 up to 1.
    #[allow(clippy::cast_precision_loss)]
    fn unit(&mut self) -> f64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64
    }

    /// A number from 0.5 up to 1.
    fn part(&mut self) -> f64 {
        0.5 + self.unit() / 2.0
    }
}

/// One of the pools: that of a server, or of the connections it is to have carried on.
type Place = (ServerKey, bool);

/// A connection of a pool, with what tells the rules of it.
struct Held<T: Transport> {
    conn: T::Conn,
    line: Arc<Line<T>>,
}

impl<T: Transport> Clone for Held<T> {
    fn clone(&self) -> Self {
        Self { conn: self.conn.clone(), line: Arc::clone(&self.line) }
    }
}

struct ServerPool<T: Transport> {
    state: PoolState<Held<T>, Arc<T::Signal>>,
    address: ServerAddress,
    /// Its leased connections, by the number of their lease.
    out: HashMap<u64, T::Conn>,
}

/// A call that has no connection yet.
struct Calling<T: Transport> {
    answer: Answer,
    signal: Arc<T::Signal>,
    /// Where it waits for a connection, and its ticket there.
    queued: Option<(Place, u64)>,
    /// The opening of a connection for it, which ends when its answer changes.
    opening: Option<Arc<Stop>>,
}

enum Watch<T: Transport> {
    Opening(Arc<Stop>),
    Open(T::Conn),
}

struct Check {
    link: Link,
    number: u64,
    fingerprint: Option<CertificateFingerprint>,
    stop: Arc<Stop>,
}

/// What is done once no lock is held.
struct After<T: Transport> {
    wake: Vec<Arc<T::Signal>>,
    stop: Vec<Arc<Stop>>,
    close: Vec<(T::Conn, &'static str)>,
    /// Connections to ask whether their server is there, whether only while a request awaits its answer, and whether with
    /// the short time.
    probe: Vec<(T::Conn, bool, bool)>,
    checks: Vec<Check>,
    keep: bool,
    /// How often another server took over the writes.
    takeovers: u32,
}

impl<T: Transport> Default for After<T> {
    fn default() -> Self {
        Self {
            wake: Vec::new(),
            stop: Vec::new(),
            close: Vec::new(),
            probe: Vec::new(),
            checks: Vec::new(),
            keep: false,
            takeovers: 0,
        }
    }
}

impl<T: Transport> After<T> {
    fn is_empty(&self) -> bool {
        self.wake.is_empty()
            && self.stop.is_empty()
            && self.close.is_empty()
            && self.probe.is_empty()
            && self.checks.is_empty()
            && !self.keep
            && self.takeovers == 0
    }
}

#[allow(clippy::struct_excessive_bools)]
struct HubState<T: Transport> {
    rules: Rules,
    max: usize,
    pools: HashMap<Place, ServerPool<T>>,
    calls: HashMap<CallKey, Calling<T>>,
    watches: HashMap<u64, Watch<T>>,
    /// How many tasks open a watch.
    checking: usize,
    /// The latest refusal of the user or the certificate by each server, numbered in the order they came.
    refusals: HashMap<ServerKey, (u64, Error)>,
    after: After<T>,
    /// Who waits until every connection is closed.
    closers: Vec<Arc<T::Signal>>,
    /// Who rests between two attempts, by number.
    resting: HashMap<u64, Arc<T::Signal>>,
    /// The leases that ask what became of a transaction, which end with the pool.
    questions: HashSet<u64>,
    next: u64,
    draws: Draws,
    started: bool,
    closed: bool,
    /// Whether the application is to be told of a change, and whether it is being told.
    changed: bool,
    telling: bool,
    /// Whether the keeper runs, and until when it sleeps.
    keeper: bool,
    sleeps_until: Option<u64>,
    /// The last server that took writes, as far as it was measured.
    took_writes: Option<ServerKey>,
}

impl<T: Transport> HubState<T> {
    /// Keeps the refusal of the user or the certificate, for calls that every server refuses.
    fn refused_by(&mut self, server: ServerKey, failure: Failure, error: &Error) {
        if matches!(failure, Failure::Credentials | Failure::Certificate) {
            let number = self.number();
            self.refusals.insert(server, (number, error.clone()));
        }
    }

    fn number(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    /// Has done what the rules decided, once no lock is held.
    fn carry(&mut self, tick: &Arc<T::Signal>) {
        for decision in self.rules.take() {
            match decision {
                Decision::Check { server, address, watch } => {
                    let stop = Arc::new(Stop::default());
                    self.watches.insert(watch, Watch::Opening(Arc::clone(&stop)));
                    self.checking += 1;
                    self.after.checks.push(Check {
                        link: Link { server, address, way: Way::Watch(watch) },
                        number: watch,
                        fingerprint: self.rules.told_fingerprint(server).map(CertificateFingerprint::from_bytes),
                        stop,
                    });
                }
                Decision::Unwatch { watch } => self.end_watch(watch),
                Decision::Ping { watch, .. } => {
                    if let Some(Watch::Open(conn)) = self.watches.get(&watch) {
                        self.after.probe.push((conn.clone(), false, false));
                    }
                }
                Decision::Probe { server } => self.probe(server, false),
                Decision::ProbeShort { server, watch } => {
                    if let Some(Watch::Open(conn)) = watch.and_then(|watch| self.watches.get(&watch)) {
                        self.after.probe.push((conn.clone(), false, true));
                    }
                    self.probe(server, true);
                }
                Decision::Close { server } => self.retire((server, false)),
                Decision::CloseThrough { server } => self.retire((server, true)),
                Decision::Forget { server } => {
                    self.refusals.remove(&server);
                    for place in [(server, false), (server, true)] {
                        self.retire(place);
                        self.tidy(place);
                    }
                }
                Decision::Answer { call, answer } => {
                    if let Some(call) = self.calls.get_mut(&call)
                        && call.answer != answer
                    {
                        call.answer = answer;
                        self.after.stop.extend(call.opening.take());
                        self.after.wake.push(Arc::clone(&call.signal));
                    }
                }
                Decision::Changed => self.changed = true,
            }
        }
        if let Some(writable) = self.rules.writable
            && self.took_writes.replace(writable).is_some_and(|before| before != writable)
        {
            self.after.takeovers += 1;
        }
        // One server alone takes as many openings as the pool has places, as ever.
        let most = if self.rules.alone() { usize::MAX } else { 2 };
        for pool in self.pools.values_mut() {
            self.after.wake.extend(pool.state.open_at_most(most));
        }
        if let Some(due) = self.rules.due() {
            if !self.keeper {
                (self.keeper, self.after.keep) = (true, true);
            } else if self.sleeps_until.is_none_or(|until| due < until) {
                self.sleeps_until = Some(due);
                self.after.wake.push(Arc::clone(tick));
            }
        }
    }

    /// Whether the client ended this opening of the call since its server stopped fitting. The call's server may be the same
    /// again, and still nothing that came of the opening counts, for the call or for the server.
    fn has_ended(&self, call: CallKey, stop: &Arc<Stop>) -> bool {
        let opening = self.calls.get(&call).and_then(|call| call.opening.as_ref());
        opening.is_none_or(|opening| !Arc::ptr_eq(opening, stop))
    }

    /// Has every connection of the server that awaits an answer ask whether it is there.
    fn probe(&mut self, server: ServerKey, short: bool) {
        for pool in [(server, false), (server, true)].iter().filter_map(|place| self.pools.get(place)) {
            self.after.probe.extend(pool.out.values().map(|conn| (conn.clone(), true, short)));
        }
    }

    fn end_watch(&mut self, number: u64) {
        match self.watches.remove(&number) {
            Some(Watch::Opening(stop)) => self.after.stop.push(stop),
            Some(Watch::Open(conn)) => self.after.close.push((conn, "the client watches this server no more")),
            None => {}
        }
    }

    fn retire(&mut self, place: Place) {
        if let Some(pool) = self.pools.get_mut(&place) {
            let (idle, wakes) = pool.state.retire();
            self.after.close.extend(idle.into_iter().map(|held| (held.conn, "its server gets no more work")));
            self.after.wake.extend(wakes);
        }
    }

    /// Lets the pool of a server the rules know no more go once it is empty, and counts the others.
    fn tidy(&mut self, place: Place) {
        let Some(pool) = self.pools.get(&place) else {
            return;
        };
        let known = self.rules.knows(place.0);
        if known && !place.1 {
            self.rules.in_use(place.0, pool.state.in_use());
        }
        if !known && pool.state.is_empty() && !pool.state.is_awaited() {
            self.pools.remove(&place);
        }
        if self.closed && self.pools.values().all(|pool| pool.state.is_empty()) {
            self.after.wake.extend(self.closers.iter().map(Arc::clone));
        }
    }

    fn pool(&mut self, place: Place, address: &ServerAddress) -> &mut ServerPool<T> {
        let most = if self.rules.alone() { usize::MAX } else { 2 };
        let max = self.max;
        let pool = self.pools.entry(place).or_insert_with(|| {
            let mut state = PoolState::new(max);
            state.open_at_most(most);
            ServerPool { state, address: address.clone(), out: HashMap::new() }
        });
        pool.address.clone_from(address);
        pool
    }

    /// Takes the call out of the queue it waits in, giving back what it was handed.
    fn unqueue(&mut self, key: CallKey) {
        let Some((place, ticket)) = self.calls.get_mut(&key).and_then(|call| call.queued.take()) else {
            return;
        };
        if let Some(pool) = self.pools.get_mut(&place) {
            match pool.state.cancel_wait(ticket) {
                Some(Grant::Connection(held)) => match pool.state.give_back(held, Instant::now()) {
                    Ok(wake) => self.after.wake.extend(wake),
                    Err(held) => self.after.close.push((held.conn, "the pool is closed")),
                },
                Some(Grant::Open) => self.after.wake.extend(pool.state.open_failed()),
                Some(Grant::Closed) | None => {}
            }
        }
        self.tidy(place);
    }
}

/// Everything a pool of either API holds.
pub(crate) struct Hub<T: Transport> {
    pub(crate) config: PoolConfig,
    pub(crate) transport: T,
    pub(crate) record: Option<Box<dyn PoolRecord>>,
    /// The moment the rules' time counts from.
    zero: Instant,
    state: Mutex<HubState<T>>,
    /// Wakes the keeper.
    tick: Arc<T::Signal>,
    me: Weak<Self>,
    /// Has the keeper panic once.
    #[cfg(test)]
    pub(crate) trips: AtomicBool,
    /// Runs once when the next opening for a call is over, before the hub takes in what came of it.
    #[cfg(test)]
    pub(crate) opening_over: Mutex<Option<OpeningOver>>,
}

/// What a pool's metrics read, for as long as one of `handles` or a connection is left. The keeper may hold the hub for a
/// moment longer than they do.
pub(crate) fn stats_source<T: Transport>(hub: &Weak<Hub<T>>, handles: &Arc<()>) -> PoolStatsSource {
    let (hub, handles) = (hub.clone(), Arc::downgrade(handles));
    Arc::new(move || {
        let stats = hub.upgrade()?.stats();
        (handles.strong_count() > 0 || stats.idle + stats.used + stats.opening > 0).then_some(stats)
    })
}

impl<T: Transport> Drop for Hub<T> {
    fn drop(&mut self) {
        // The last handle of the pool is gone: whoever still opens a watch gives it up, and the keeper ends. The connections
        // close as they are dropped.
        self.tick.raise();
        let state = self.state.get_mut().unwrap_or_else(PoisonError::into_inner);
        for watch in state.watches.values() {
            if let Watch::Opening(stop) = watch {
                stop.raise();
            }
        }
    }
}

/// What a call wants of the server it runs on, kept from one attempt to the next.
#[derive(Clone, Debug)]
pub(crate) struct Want {
    pub(crate) reads: Reads,
    pub(crate) staleness: Option<Duration>,
    pub(crate) after: Option<Position>,
    pub(crate) failed_on: Vec<ServerKey>,
    pub(crate) writable_decides: bool,
    pub(crate) attempts: Attempts,
    /// What ended the last attempt, and the server it ran on.
    pub(crate) last: Option<(Error, Option<ServerKey>)>,
    /// Whether the call was refused with what ended its last attempt.
    pub(crate) ends_as_the_last: bool,
    /// When the caller waits no more, and the time it gave.
    pub(crate) until: Option<(Instant, Duration)>,
    /// The caller's time that counts as `until` once the pool follows a group: one server alone counts a statement's time
    /// from when it is sent.
    pub(crate) in_a_group: Option<(Instant, Duration)>,
    /// Whether an attempt before sent something.
    pub(crate) sent: bool,
}

impl Want {
    /// The server that takes writes.
    pub(crate) fn writes() -> Self {
        Self {
            reads: Reads::Writable,
            staleness: None,
            after: None,
            failed_on: Vec::new(),
            writable_decides: false,
            attempts: Attempts::default(),
            last: None,
            ends_as_the_last: false,
            until: None,
            in_a_group: None,
            sent: false,
        }
    }

    fn goes_on_from(&mut self, left: Left) {
        (self.attempts, self.failed_on, self.writable_decides) = (left.attempts, left.failed_on, left.writable_decides);
    }

    pub(crate) fn timed_out(&self) -> Option<Error> {
        let (until, given) = self.until?;
        (until <= Instant::now()).then(|| {
            Error::Cancelled(Cancelled {
                reason: CancelReason::Timeout(given),
                sent: self.sent,
                server: None,
                session_state: None,
            })
        })
    }
}

/// How a connection failed to open, as the rules tell failures apart.
fn failure_of(error: &Error, check: bool) -> Failure {
    if let Error::SessionEnded(_) = error {
        return Failure::Ended;
    }
    let Some(server) = error.server_error() else {
        return if crate::tls::refused_certificate(error) { Failure::Certificate } else { Failure::Opening };
    };
    match (server.code(), server.class()) {
        ("AUTHENTICATION_FAILED", _) => Failure::Credentials,
        ("SESSION_TERMINATED", ErrorClass::Cancellation) => Failure::Ended,
        (_, ErrorClass::Transient | ErrorClass::ResourcePressure) => Failure::ConnectBusy,
        _ if check => Failure::Opening,
        _ => Failure::ConnectRefused,
    }
}

/// Which connection a session tells of.
struct Line<T: Transport> {
    hub: Weak<Hub<T>>,
    /// Whether the connection is closed when it comes back.
    retired: AtomicBool,
    state: Mutex<LineState>,
}

enum LineState {
    /// The connection is being opened: what it told is kept until the rules know it.
    Opening(Vec<Notice>),
    Known(Link),
    /// Nobody listens any more.
    Over,
}

impl<T: Transport> Line<T> {
    fn new(hub: Weak<Hub<T>>) -> Arc<Self> {
        Arc::new(Self { hub, retired: AtomicBool::new(false), state: Mutex::new(LineState::Opening(Vec::new())) })
    }
}

impl<T: Transport> Witness for Line<T> {
    fn told(&self, notices: Vec<Notice>) -> Option<Arc<dyn CarryOut>> {
        let hub = self.hub.upgrade()?;
        match &mut *lock(&self.state) {
            LineState::Opening(kept) => kept.extend(notices),
            LineState::Known(link) => hub.hear(&mut hub.lock(), &self.retired, link, notices),
            LineState::Over => {}
        }
        Some(hub)
    }
}

impl<T: Transport> CarryOut for Hub<T> {
    fn carry_out(self: Arc<Self>) {
        self.after();
    }
}

/// A connection leased from the pool of a server. Dropping it gives it back.
pub(crate) struct Leased<T: Transport> {
    hub: Arc<Hub<T>>,
    seat: Option<Seat<T>>,
}

struct Seat<T: Transport> {
    held: Held<T>,
    place: Place,
    address: ServerAddress,
    number: u64,
    generation: u64,
    since: Instant,
    /// Whether it is not known to be fit for another holder, so that a drop closes it.
    doubtful: bool,
}

/// A lease that asks what became of a transaction.
pub(crate) struct Asks<'a, T: Transport>(&'a Hub<T>, u64);

impl<T: Transport> Drop for Asks<'_, T> {
    fn drop(&mut self) {
        self.0.lock().questions.remove(&self.1);
    }
}

/// What a call does next.
enum Step<T: Transport> {
    Wait(Option<Instant>),
    Take(Leased<T>),
    Open(Link, Box<Config>, Arc<Stop>),
    Fail(Error),
}

/// Takes a call out of the rules and of every queue when it has its connection or is given up.
struct Asking<'a, T: Transport> {
    hub: &'a Arc<Hub<T>>,
    key: CallKey,
    signal: Arc<T::Signal>,
    want: &'a mut Want,
    /// What failed for it, in order.
    seen: Vec<(Failure, Error)>,
    /// When its time to choose a server is over, in the rules' time.
    deadline: Option<u64>,
    /// The server it was given last, and how long after the call began, where there was one to choose.
    chosen: Option<(Place, Duration)>,
    /// A connection opened for it that it wants no more, given back once no lock is held.
    unwanted: Option<Leased<T>>,
}

impl<T: Transport> Drop for Asking<'_, T> {
    fn drop(&mut self) {
        let mut state = self.hub.lock();
        self.hub.leave(&mut state, self.key);
        drop(state);
        self.hub.after();
    }
}

/// Gives the room of an opening back when it is given up.
struct Counted<'a, T: Transport> {
    hub: &'a Hub<T>,
    place: Place,
    armed: bool,
}

impl<T: Transport> Drop for Counted<'_, T> {
    fn drop(&mut self) {
        if self.armed {
            self.hub.not_opened(&mut self.hub.lock(), self.place);
            self.hub.after();
        }
    }
}

/// The opening of a watch, which failed unless it says otherwise.
struct Checking<T: Transport> {
    hub: Weak<Hub<T>>,
    link: Link,
    number: u64,
    armed: bool,
}

impl<T: Transport> Checking<T> {
    fn end(&mut self, failure: Option<Failure>) {
        if !std::mem::replace(&mut self.armed, false) {
            return;
        }
        if let Some(hub) = self.hub.upgrade() {
            let mut state = hub.lock();
            state.checking -= 1;
            if state.closed && state.checking == 0 {
                let closers: Vec<_> = state.closers.iter().map(Arc::clone).collect();
                state.after.wake.extend(closers);
            }
            if let Some(failure) = failure {
                state.watches.remove(&self.number);
                let part = state.draws.part();
                state.rules.failed(hub.now(), &self.link, failure, part, None);
                state.carry(&hub.tick);
            }
            drop(state);
            hub.after();
        }
    }
}

impl<T: Transport> Drop for Checking<T> {
    fn drop(&mut self) {
        self.end(Some(Failure::Opening));
    }
}

/// Starts the keeper again when a panic ended it, so that no timer stops with it.
struct Keeping<T: Transport> {
    hub: Weak<Hub<T>>,
    /// A runtime that was shut down drops a task before it runs, and would drop the next one too.
    ran: bool,
}

impl<T: Transport> Drop for Keeping<T> {
    fn drop(&mut self) {
        if let Some(hub) = self.hub.upgrade() {
            let mut state = hub.lock();
            state.keeper = false;
            if self.ran && std::thread::panicking() && !state.closed {
                (state.keeper, state.after.keep) = (true, true);
            }
            drop(state);
            hub.after();
        }
    }
}

impl<T: Transport> Hub<T> {
    pub(crate) fn new(
        config: PoolConfig,
        transport: T,
        record: impl FnOnce(&Weak<Self>) -> Option<Box<dyn PoolRecord>>,
    ) -> Arc<Self> {
        let of = &config.config;
        let mut timers = config.timers.rules;
        timers.select = u64::try_from(of.select_timeout.as_millis()).unwrap_or(u64::MAX / 4).min(u64::MAX / 4);
        let rules = Rules::new(Options {
            given: of.addresses().to_vec(),
            direct: of.is_direct(),
            group: of.group(),
            own_writes: config.own_writes,
            trusts_fingerprints: of.is_tls() && !of.certificate_fingerprints().is_empty(),
            timers,
        });
        Arc::new_cyclic(|me| Self {
            record: record(me),
            transport,
            zero: Instant::now(),
            state: Mutex::new(HubState {
                rules,
                max: config.max_connections,
                pools: HashMap::new(),
                calls: HashMap::new(),
                watches: HashMap::new(),
                checking: 0,
                refusals: HashMap::new(),
                after: After::default(),
                closers: Vec::new(),
                resting: HashMap::new(),
                questions: HashSet::new(),
                next: 0,
                draws: Draws::new(),
                started: false,
                closed: false,
                changed: false,
                telling: false,
                keeper: false,
                sleeps_until: None,
                took_writes: None,
            }),
            tick: Arc::new(T::Signal::default()),
            me: me.clone(),
            #[cfg(test)]
            trips: AtomicBool::new(false),
            #[cfg(test)]
            opening_over: Mutex::default(),
            config,
        })
    }

    fn lock(&self) -> MutexGuard<'_, HubState<T>> {
        lock(&self.state)
    }

    /// The time since the pool's beginning.
    fn since(&self, moment: Instant) -> Duration {
        moment.saturating_duration_since(self.zero)
    }

    fn at(&self, moment: Instant) -> u64 {
        u64::try_from(self.since(moment).as_millis()).unwrap_or(u64::MAX)
    }

    fn now(&self) -> u64 {
        self.at(Instant::now())
    }

    /// The moment the rules call `ms`, when its millisecond is over.
    fn moment(&self, ms: u64) -> Option<Instant> {
        self.zero.checked_add(Duration::from_millis(ms.saturating_add(1)))
    }

    /// Whether the pool works with a server group: a server told of one, and the client follows it.
    pub(crate) fn follows(&self) -> bool {
        let state = self.lock();
        state.rules.follows() && !state.rules.alone()
    }

    /// Does what was collected under the lock.
    fn after(&self) {
        // One attempt is enough: a task that ran looks again when it ends, and a runtime that is gone runs none.
        let mut told = false;
        loop {
            let (after, tell) = {
                let mut state = self.lock();
                let wanted = self.config.servers_changed.is_some() && !told;
                let tell = wanted && state.changed && !state.telling && !state.closed;
                if state.after.is_empty() && !tell {
                    return;
                }
                state.telling |= tell;
                (std::mem::take(&mut state.after), tell)
            };
            after.stop.iter().for_each(|stop| stop.raise());
            after.wake.iter().for_each(|signal| signal.raise());
            for (conn, reason) in after.close {
                conn.abort(reason);
            }
            for (conn, awaiting, short) in after.probe {
                conn.probe(awaiting, short.then_some(self.config.timers.short_silence));
            }
            if let Some(record) = &self.record {
                (0..after.takeovers).for_each(|_| record.writable_changed());
            }
            for check in after.checks {
                self.check(check);
            }
            if after.keep {
                let keeping = Keeping { hub: self.me.clone(), ran: false };
                self.transport.spawn(Self::keep(keeping, Arc::clone(&self.tick)));
            }
            if tell {
                told = true;
                let mut telling = Telling { hub: self.me.clone(), ran: false };
                self.transport.spawn(async move {
                    telling.ran = true;
                    Self::tell(&telling);
                });
            }
        }
    }

    /// Takes in what a connection told; the caller holds the line's lock, or the line is not yet known to anyone.
    fn hear(&self, state: &mut HubState<T>, retired: &AtomicBool, link: &mut Link, notices: Vec<Notice>) {
        let now = self.now();
        let database = &self.config.config.database;
        for notice in notices {
            match notice {
                Notice::Report(report) => match state.rules.reported(now, link, Some(&report)) {
                    Some(server) if server == link.server => {}
                    Some(server) => {
                        link.server = server;
                        retired.store(true, Ordering::Release);
                    }
                    None => {
                        retired.store(true, Ordering::Release);
                        if let Way::Watch(number) = link.way {
                            state.end_watch(number);
                        }
                    }
                },
                Notice::Position { value, current, sent_at } => {
                    state.rules.positioned(now, database, value, current, self.since(sent_at));
                }
                Notice::WriteLost => state.rules.write_lost(now, database, self.since(Instant::now())),
                Notice::Ponged(took) => state.rules.ponged(now, link, took.as_secs_f64() * 1000.0),
                Notice::Ended(ending) => {
                    let failure = match (ending, link.way) {
                        (Ending::Silent, _) => Failure::Ping,
                        (Ending::Noticed, _) => Failure::Ended,
                        (_, Way::Watch(_)) => Failure::WatchEnded,
                        (Ending::InUse, _) => Failure::Ended,
                        (Ending::Idle, _) => continue,
                    };
                    let part = state.draws.part();
                    state.rules.failed(now, link, failure, part, None);
                    if let Way::Watch(number) = link.way {
                        state.end_watch(number);
                    }
                }
            }
        }
        state.carry(&self.tick);
    }

    /// Opens the watch of a check in the background.
    fn check(&self, check: Check) {
        let Check { link, number, fingerprint, stop } = check;
        let timers = self.config.timers;
        let mut config = self.config.config.at(
            &link.address,
            Opening {
                features: Features::READ.with(Features::SERVED_HERE),
                witnessed: true,
                liveness: Some((timers.liveness, timers.silence)),
                together: true,
                told_fingerprint: fingerprint,
                ..Opening::default()
            },
        );
        config.database.clear();
        config.session_parameters.clear();
        config.heartbeat_interval = None;
        config.telemetry = None;
        (config.connect_timeout, config.connect_answer_timeout) = (timers.check, timers.sign_in);
        let line = Line::new(self.me.clone());
        let mut checking = Checking { hub: self.me.clone(), link, number, armed: true };
        self.transport.spawn(async move {
            let opened = T::connect(config, Arc::clone(&line) as Arc<dyn Witness>, stop, None).await;
            let conn = match opened {
                Some(Ok(conn)) => conn,
                Some(Err(error)) => {
                    let failure = failure_of(&error, true);
                    if let Some(hub) = checking.hub.upgrade() {
                        hub.lock().refused_by(checking.link.server, failure, &error);
                    }
                    return checking.end(Some(failure));
                }
                // Nobody wants the watch any more.
                None => return checking.end(None),
            };
            if let Some(hub) = checking.hub.upgrade() {
                hub.watched(&line, checking.link.clone(), number, conn);
            }
            checking.end(None);
        });
    }

    /// The watch is open.
    fn watched(&self, witness: &Line<T>, mut link: Link, number: u64, conn: T::Conn) {
        let report = conn.report();
        let mut kept = lock(&witness.state);
        let mut state = self.lock();
        if state.closed || !state.watches.contains_key(&number) {
            state.after.close.push((conn, "the client watches this server no more"));
            *kept = LineState::Over;
        } else {
            state.watches.insert(number, Watch::Open(conn));
            let server = state.rules.reported(self.now(), &link, report.as_ref());
            if let Some(server) = server {
                link.server = server;
                state.refusals.remove(&server);
                let LineState::Opening(told) = std::mem::replace(&mut *kept, LineState::Over) else {
                    return;
                };
                self.hear(&mut state, &witness.retired, &mut link, told);
                *kept = LineState::Known(link);
            } else {
                state.end_watch(number);
                state.carry(&self.tick);
                *kept = LineState::Over;
            }
        }
        drop((state, kept));
        self.after();
    }

    /// Acts on the timers and closes idle connections past their time, until the pool is closed or gone.
    async fn keep(mut keeping: Keeping<T>, tick: Arc<T::Signal>) {
        keeping.ran = true;
        let mut evicts = None;
        let mut first = true;
        loop {
            let until = {
                let Some(hub) = keeping.hub.upgrade() else {
                    return;
                };
                #[cfg(test)]
                assert!(!hub.trips.swap(false, Ordering::SeqCst), "a panic of a test's own");
                let now = Instant::now();
                if first || evicts.is_some_and(|at| at <= now) {
                    if !std::mem::take(&mut first) {
                        hub.evict(now);
                    }
                    evicts = now.checked_add(hub.config.eviction_interval);
                }
                let mut state = hub.lock();
                if state.closed {
                    return;
                }
                state.rules.act(hub.now());
                // It is awake, so nothing wakes it.
                state.sleeps_until = Some(0);
                state.carry(&hub.tick);
                state.sleeps_until = state.rules.due();
                let due = state.sleeps_until.and_then(|due| hub.moment(due));
                drop(state);
                hub.after();
                [due, evicts].into_iter().flatten().min()
            };
            tick.wait(until).await;
        }
    }

    /// Has the keeper run from now on.
    pub(crate) fn start_keeper(&self) {
        let mut state = self.lock();
        (state.keeper, state.after.keep) = (true, true);
        drop(state);
        self.after();
    }

    fn evict(&self, now: Instant) {
        let timeout = self.config.idle_timeout;
        // A session tells the hub with its own lock held, so whether one is alive is asked without the hub's.
        let idle: Vec<Held<T>> = {
            let state = self.lock();
            state.pools.values().flat_map(|pool| pool.state.idle().cloned()).collect()
        };
        let ended: Vec<*const Line<T>> =
            idle.iter().filter(|held| !held.conn.is_reusable()).map(|held| Arc::as_ptr(&held.line)).collect();
        let mut state = self.lock();
        let mut evicted = Vec::new();
        for pool in state.pools.values_mut() {
            evicted.extend(pool.state.evict(now, timeout, |held| !ended.contains(&Arc::as_ptr(&held.line))));
        }
        state.after.close.extend(evicted.into_iter().map(|held| (held.conn, "it was idle too long")));
        drop(state);
        drop(idle);
        self.after();
    }

    /// Tells the application of the newest view, one callback at a time.
    fn tell(telling: &Telling<T>) {
        while let Some(hub) = telling.hub.upgrade() {
            let servers = {
                let mut state = hub.lock();
                if !std::mem::replace(&mut state.changed, false) || state.closed {
                    return;
                }
                hub.known(&state)
            };
            if let Some(changed) = &hub.config.servers_changed {
                // A panic of the application's own ends its callback, and not the next one.
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (changed.0)(&servers)));
            }
        }
    }

    fn known(&self, state: &HubState<T>) -> Vec<KnownServer> {
        let now = self.now();
        state.rules.view().servers.iter().map(|server| KnownServer::of(server, now)).collect()
    }

    pub(crate) fn servers(&self) -> Vec<KnownServer> {
        self.known(&self.lock())
    }

    /// A call failed with this, which counts when nobody knows whether its work took effect.
    pub(crate) fn failed<E: 'static>(&self, error: &E) {
        if let Some(record) = self.record.as_ref().filter(|_| is_unknown(error)) {
            record.outcome_unknown();
        }
    }

    /// The highest position of the pool's database that any answer told.
    pub(crate) fn position(&self) -> Option<Position> {
        self.lock().rules.position(&self.config.config.database)
    }

    /// The settled transaction committed at this position, or at one nobody knows.
    pub(crate) fn settled(&self, position: Option<i64>, sent_at: Instant) {
        let mut state = self.lock();
        let database = &self.config.config.database;
        match position {
            Some(value) => state.rules.positioned(self.now(), database, value, false, self.since(sent_at)),
            None => state.rules.write_lost(self.now(), database, self.since(Instant::now())),
        }
        state.carry(&self.tick);
        drop(state);
        self.after();
    }

    /// Whether no call is under way: none waits, holds or opens a connection, rests or asks about a transaction.
    #[cfg(all(test, feature = "tokio", feature = "blocking"))]
    pub(crate) fn is_at_rest(&self) -> bool {
        let state = self.lock();
        let rests = |pool: &ServerPool<T>| {
            let of_one = pool.state.stats();
            pool.out.is_empty() && (of_one.used, of_one.opening, of_one.pending) == (0, 0, 0)
        };
        state.calls.is_empty()
            && state.resting.is_empty()
            && state.questions.is_empty()
            && state.pools.values().all(rests)
            && state.rules.is_at_rest()
    }

    pub(crate) fn stats(&self) -> PoolStats {
        let state = self.lock();
        let mut all = PoolStats { max: self.config.max_connections, ..PoolStats::default() };
        let mut servers = 0;
        for ((_, through), pool) in &state.pools {
            let of_one = pool.state.stats();
            all.idle += of_one.idle;
            all.used += of_one.used;
            all.opening += of_one.opening;
            all.pending += of_one.pending;
            servers += usize::from(!through);
        }
        all.max *= servers.max(1);
        all
    }

    fn ask(&self, state: &mut HubState<T>, want: &Want) -> Ask {
        Ask {
            reads: want.reads,
            staleness: want.staleness.and_then(staleness_ms),
            database: self.config.config.database.clone(),
            after: want.after.clone(),
            failed_on: want.failed_on.clone(),
            draw: (state.draws.unit(), state.draws.unit()),
            writable_decides: want.writable_decides,
            attempts: want.attempts,
        }
    }

    /// What a declared read is sent with now, `None` when it is sent as any other query.
    pub(crate) fn bounds(&self, want: &Want) -> Option<DeclaredRead> {
        let mut state = self.lock();
        let ask = self.ask(&mut state, want);
        state.rules.act(self.now());
        state.rules.bounds(&ask)
    }

    /// The attempt of work that `error` ended on this server is followed by `next`. Returns how long to wait before it is
    /// sent again, which `conflicts` says for an attempt that ended in one, and `None` when nothing is sent again.
    pub(crate) fn ended(
        &self,
        want: &mut Want,
        server: Option<ServerKey>,
        next: Next,
        conflicts: RetryPolicy,
        error: &Error,
    ) -> Option<Duration> {
        let pause = {
            let mut state = self.lock();
            let unit = state.draws.unit();
            let pause = state.rules.ended(self.now(), &mut want.attempts, next, unit, conflicts);
            state.carry(&self.tick);
            pause
        };
        self.after();
        // An error that is the work's own says nothing about the server, which then does not go last.
        if let Some(server) = server.filter(|server| next != Next::Again && !want.failed_on.contains(server)) {
            want.failed_on.push(server);
        }
        want.writable_decides |= next == Next::OnWritable;
        want.sent |= next != Next::Uncounted;
        want.last = Some((error.clone(), server));
        pause.map(|pause| if next == Next::Again { pause } else { Duration::ZERO })
    }

    /// Waits for `pause`, or until the caller's time is over or the pool is closed.
    pub(crate) async fn rest(&self, pause: Duration, want: &Want) {
        struct Resting<'a, T: Transport>(&'a Hub<T>, u64);
        impl<T: Transport> Drop for Resting<'_, T> {
            fn drop(&mut self) {
                self.0.lock().resting.remove(&self.1);
            }
        }
        let until = Instant::now().checked_add(pause);
        let signal = Arc::new(T::Signal::default());
        let resting = {
            let mut state = self.lock();
            if state.closed || pause.is_zero() {
                return;
            }
            let number = state.number();
            state.resting.insert(number, Arc::clone(&signal));
            Resting(self, number)
        };
        signal.wait([until, want.until.map(|(until, _)| until)].into_iter().flatten().min()).await;
        drop(resting);
    }

    /// Has the lease end with the pool, at once, while it asks what became of a transaction.
    pub(crate) fn asks(&self, leased: &Leased<T>) -> Option<Asks<'_, T>> {
        let number = leased.seat.as_ref()?.number;
        self.lock().questions.insert(number);
        Some(Asks(self, number))
    }

    /// Has every choice of a settlement end with its time.
    pub(crate) fn until(&self, deadline: Instant) -> Attempts {
        Attempts::until(self.at(deadline))
    }

    /// The group the pool works with, once a server told of it.
    pub(crate) fn group(&self) -> Option<Uuid> {
        self.lock().rules.group()
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.lock().closed
    }

    fn leave(&self, state: &mut HubState<T>, key: CallKey) -> Option<Left> {
        state.unqueue(key);
        let call = state.calls.remove(&key)?;
        state.after.stop.extend(call.opening);
        let left = state.rules.leave(self.now(), key);
        state.carry(&self.tick);
        left
    }

    fn not_opened(&self, state: &mut HubState<T>, place: Place) {
        if let Some(pool) = state.pools.get_mut(&place) {
            let wakes = pool.state.open_failed();
            state.after.wake.extend(wakes);
        }
        state.tidy(place);
        state.carry(&self.tick);
    }

    /// Leases a connection to a server that fits: an idle one, the most recently returned first and probed unless it read
    /// a frame just before, or a new one while its server's pool has room, or the first that comes back.
    pub(crate) async fn lease(self: &Arc<Self>, want: &mut Want) -> Result<Leased<T>> {
        let started = Instant::now();
        let give_up = started.checked_add(self.config.acquire_timeout);
        let mut seen = Vec::new();
        let read = want.reads != Reads::Writable;
        loop {
            let mut asking = self.choose(want, std::mem::take(&mut seen));
            let taken = loop {
                match self.step(&mut asking, started, give_up) {
                    Step::Take(leased) => break leased,
                    Step::Fail(error) => {
                        drop(asking);
                        if let (Error::NoServer(none), Some(record)) = (&error, &self.record) {
                            record.server_waited(none.waited, read, false);
                        }
                        return Err(error);
                    }
                    Step::Wait(until) => asking.signal.wait(until).await,
                    Step::Open(link, config, stop) => {
                        if let Some(leased) = self.open(&mut asking, link, *config, stop).await {
                            break leased;
                        }
                    }
                }
            };
            seen = std::mem::take(&mut asking.seen);
            let chosen = asking.chosen.map(|(_, after)| after);
            drop(asking);
            if let Some(leased) = taken.probed().await {
                if let Some(record) = &self.record {
                    record.lease_waited(started.elapsed());
                    if let Some(waited) = chosen {
                        record.server_waited(waited, read, true);
                    }
                    if want.last.as_ref().is_some_and(|(_, before)| before.is_some() && *before != leased.server()) {
                        record.server_moved();
                    }
                }
                return Ok(leased);
            }
        }
    }

    fn choose<'a>(self: &'a Arc<Self>, want: &'a mut Want, seen: Vec<(Failure, Error)>) -> Asking<'a, T> {
        let mut state = self.lock();
        let (key, now) = (state.number(), self.now());
        let signal = Arc::new(T::Signal::default());
        let ask = self.ask(&mut state, want);
        state
            .calls
            .insert(key, Calling { answer: Answer::Wait, signal: Arc::clone(&signal), queued: None, opening: None });
        if !std::mem::replace(&mut state.started, true) {
            state.rules.start(now);
        }
        state.rules.choose(now, key, ask);
        state.carry(&self.tick);
        drop(state);
        let asking = Asking { hub: self, key, signal, want, seen, deadline: None, chosen: None, unwanted: None };
        self.after();
        asking
    }

    /// What the call does next, worked out and begun under one lock.
    fn step(self: &Arc<Self>, asking: &mut Asking<'_, T>, started: Instant, give_up: Option<Instant>) -> Step<T> {
        let mut state = self.lock();
        let step = self.step_under(&mut state, asking, started, give_up);
        drop(state);
        self.after();
        step
    }

    fn step_under(
        self: &Arc<Self>,
        state: &mut HubState<T>,
        asking: &mut Asking<'_, T>,
        started: Instant,
        give_up: Option<Instant>,
    ) -> Step<T> {
        let key = asking.key;
        asking.deadline = state.rules.deadline(key).or(asking.deadline);
        state.rules.act(self.now());
        state.carry(&self.tick);
        if state.closed {
            return Step::Fail(closed());
        }
        if state.rules.follows() && !state.rules.alone() {
            asking.want.until = asking.want.until.or(asking.want.in_a_group);
        }
        if let Some(error) = asking.want.timed_out() {
            return Step::Fail(error);
        }
        let Some(call) = state.calls.get(&key) else {
            return Step::Fail(closed());
        };
        let (answer, queued) = (call.answer.clone(), call.queued);
        let caller = asking.want.until.map(|(until, _)| until);
        let over = asking.deadline.and_then(|at| self.moment(at));
        let earliest = |more: Option<Instant>| [more, caller, over].into_iter().flatten().min();
        let full = |state: &HubState<T>| {
            queued.is_some_and(|(place, _)| state.pools.get(&place).is_some_and(|pool| pool.state.is_full()))
        };
        let (server, address, through) = match answer {
            Answer::Server { server, address, through } => (server, address, through),
            Answer::Wait => {
                state.unqueue(key);
                return Step::Wait(earliest(None));
            }
            // The application's own limit held the call back until its time was over, and not the servers.
            Answer::Refused(refusal) if refusal.is_late() && full(state) => {
                return Step::Fail(self.exhausted(state, queued, started));
            }
            Answer::Refused(refusal) => return Step::Fail(self.refused(state, asking, refusal, started)),
        };
        let place = (server, through);
        // With one server in no group there is none to choose, and so no wait to tell of.
        if !state.rules.alone() && asking.chosen.is_none_or(|(chosen, _)| chosen != place) {
            asking.chosen = Some((place, started.elapsed()));
        }
        if queued.is_some_and(|(at, _)| at != place) {
            state.unqueue(key);
        }
        let waits = queued.filter(|(at, _)| *at == place);
        let signal = Arc::clone(&asking.signal);
        let pool = state.pool(place, &address);
        let grant = match waits {
            Some((_, ticket)) => pool.state.take_grant(ticket),
            None => match pool.state.acquire(|| signal) {
                Acquire::Idle(held) => Some(Grant::Connection(held)),
                Acquire::Open => Some(Grant::Open),
                Acquire::Closed => Some(Grant::Closed),
                Acquire::Wait(ticket) => {
                    if let Some(call) = state.calls.get_mut(&key) {
                        call.queued = Some((place, ticket));
                    }
                    None
                }
            },
        };
        if grant.is_some()
            && let Some(call) = state.calls.get_mut(&key)
        {
            call.queued = None;
        }
        state.tidy(place);
        match grant {
            None => {
                let held = state.calls.get(&key).and_then(|call| call.queued);
                let is_full = state.pools.get(&place).is_some_and(|pool| pool.state.is_full());
                if is_full && give_up.is_some_and(|at| at <= Instant::now()) {
                    return Step::Fail(self.exhausted(state, held, started));
                }
                Step::Wait(earliest(give_up.filter(|_| is_full)))
            }
            Some(Grant::Closed) => Step::Fail(closed()),
            Some(Grant::Connection(held)) => {
                // A call whose connection turns out to be over chooses again within the same time.
                if let Some(left) = self.leave(state, key) {
                    asking.want.goes_on_from(left);
                }
                Step::Take(self.seat(state, held, place, address, true))
            }
            Some(Grant::Open) => {
                let stop = Arc::new(Stop::default());
                if let Some(call) = state.calls.get_mut(&key) {
                    call.opening = Some(Arc::clone(&stop));
                }
                let config = self.opening(state, server, &address, through);
                Step::Open(
                    Link { server, address, way: if through { Way::Through } else { Way::Pool } },
                    Box::new(config),
                    stop,
                )
            }
        }
    }

    /// The configuration of a connection for calls.
    fn opening(&self, state: &HubState<T>, server: ServerKey, address: &ServerAddress, through: bool) -> Config {
        let (config, timers) = (&self.config.config, self.config.timers);
        let here = !through && !config.is_direct();
        config.at(
            address,
            Opening {
                features: if here { Features::READ.with(Features::SERVED_HERE) } else { Features::READ },
                witnessed: true,
                asks_outcomes: !config.is_direct() && !self.config.single,
                reads: if self.config.single { config.reads() } else { Reads::Writable },
                staleness: config.staleness().filter(|_| self.config.single),
                liveness: (!config.is_direct()).then_some((timers.liveness, timers.silence)),
                told_fingerprint: state.rules.told_fingerprint(server).map(CertificateFingerprint::from_bytes),
                ..Opening::default()
            },
        )
    }

    fn seat(
        self: &Arc<Self>,
        state: &mut HubState<T>,
        held: Held<T>,
        place: Place,
        address: ServerAddress,
        doubtful: bool,
    ) -> Leased<T> {
        let number = state.number();
        let generation = state.pools.get_mut(&place).map_or(0, |pool| {
            pool.out.insert(number, held.conn.clone());
            pool.state.generation()
        });
        let seat = Seat { held, place, address, number, generation, since: Instant::now(), doubtful };
        Leased { hub: Arc::clone(self), seat: Some(seat) }
    }

    /// Opens a connection in the room counted for it, and takes in what came of it: `Some` when the call has it.
    async fn open(
        self: &Arc<Self>,
        asking: &mut Asking<'_, T>,
        link: Link,
        config: Config,
        stop: Arc<Stop>,
    ) -> Option<Leased<T>> {
        let place = (link.server, link.way == Way::Through);
        let mut counted = Counted { hub: self, place, armed: true };
        let witness = Line::new(self.me.clone());
        let started = Instant::now();
        let caller = asking.want.until.map(|(until, _)| until);
        let over = asking.deadline.and_then(|at| self.moment(at));
        let until = [caller, over].into_iter().flatten().min();
        let opened = T::connect(config, Arc::clone(&witness) as Arc<dyn Witness>, Arc::clone(&stop), until).await;
        counted.armed = false;
        #[cfg(test)]
        if let Some(then) = lock(&self.opening_over).take() {
            then(&|| self.servers().iter().all(|server| server.state() == crate::known::ServerState::Up));
        }
        let leased = match opened {
            Some(Ok(conn)) => {
                if let Some(record) = &self.record {
                    record.connection_created(started.elapsed());
                }
                let leased = self.opened(asking, link, &witness, conn, &stop);
                drop(asking.unwanted.take());
                leased
            }
            Some(Err(error)) => {
                let failure = failure_of(&error, false);
                let mut state = self.lock();
                if state.has_ended(asking.key, &stop) {
                    self.not_opened(&mut state, place);
                    drop(state);
                    self.after();
                    return None;
                }
                state.refused_by(link.server, failure, &error);
                asking.seen.push((failure, error));
                self.not_opened(&mut state, place);
                let part = state.draws.part();
                state.rules.failed(self.now(), &link, failure, part, Some(asking.key));
                state.carry(&self.tick);
                None
            }
            None => {
                self.not_opened(&mut self.lock(), place);
                None
            }
        };
        self.after();
        leased
    }

    fn opened(
        self: &Arc<Self>,
        asking: &mut Asking<'_, T>,
        mut link: Link,
        witness: &Arc<Line<T>>,
        conn: T::Conn,
        stop: &Arc<Stop>,
    ) -> Option<Leased<T>> {
        let place = (link.server, link.way == Way::Through);
        let report = conn.report();
        let mut kept = lock(&witness.state);
        let mut state = self.lock();
        let state = &mut *state;
        if state.has_ended(asking.key, stop) {
            *kept = LineState::Over;
            state.after.close.push((conn, "the client ended the opening"));
            self.not_opened(state, place);
            return None;
        }
        let owner = state.rules.reported(self.now(), &link, report.as_ref()).filter(|_| !state.closed);
        state.carry(&self.tick);
        let Some(owner) = owner else {
            *kept = LineState::Over;
            state.after.close.push((conn, "its server is of no use to the client"));
            self.not_opened(state, place);
            return None;
        };
        state.refusals.remove(&owner);
        link.server = owner;
        if let LineState::Opening(told) = std::mem::replace(&mut *kept, LineState::Over) {
            self.hear(state, &witness.retired, &mut link, told);
        }
        *kept = LineState::Known(link.clone());
        drop(kept);
        if owner != place.0 {
            // Another server answered at the address: the connection is one of its pool, and the call chooses again.
            witness.retired.store(false, Ordering::Release);
            self.not_opened(state, place);
            let home = (owner, false);
            let held = Held { conn, line: Arc::clone(witness) };
            match state.pool(home, &link.address).state.adopt(held, Instant::now()) {
                Ok(wake) => state.after.wake.extend(wake),
                Err(held) => state.after.close.push((held.conn, "its server's pool is full")),
            }
            state.tidy(home);
            state.carry(&self.tick);
            return None;
        }
        if let Some(pool) = state.pools.get_mut(&place) {
            let wakes = pool.state.opened();
            state.after.wake.extend(wakes);
        }
        let held = Held { conn, line: Arc::clone(witness) };
        let leased = self.seat(state, held, place, link.address.clone(), false);
        let still = state.calls.get(&asking.key).is_some_and(
            |call| matches!(&call.answer, Answer::Server { server, through, .. } if (*server, *through) == place),
        );
        if !still {
            // It goes to whoever waits for one, and the call to the server it was given meanwhile.
            asking.unwanted = Some(leased);
            return None;
        }
        if let Some(left) = self.leave(state, asking.key) {
            asking.want.goes_on_from(left);
        }
        Some(leased)
    }

    fn exhausted(&self, state: &HubState<T>, queued: Option<(Place, u64)>, started: Instant) -> Error {
        if let Some(record) = &self.record {
            record.lease_timed_out();
        }
        let config = &self.config.config;
        let first = || ServerAddress::new(config.host.clone(), config.port);
        let address = queued.and_then(|(place, _)| state.pools.get(&place)).map_or_else(first, |p| p.address.clone());
        Error::PoolExhausted(PoolExhausted {
            address: address.to_string(),
            database: config.database.clone(),
            max_connections: self.config.max_connections,
            waited: started.elapsed(),
        })
    }

    /// The error of a call the rules refused.
    fn refused(&self, state: &HubState<T>, asking: &mut Asking<'_, T>, refusal: Refusal, started: Instant) -> Error {
        let last = asking.want.last.as_ref().map(|(error, _)| error.clone());
        if let Some(kind) = NoServer::kind_of(refusal) {
            return Error::NoServer(Box::new(NoServer {
                kind,
                waited: started.elapsed(),
                servers: self.known(state),
                sent: asking.want.sent,
                last,
            }));
        }
        // The time of a row may be over before its last call opened anything.
        let nothing_since = refusal == Refusal::Server(Failure::Opening) && asking.seen.is_empty();
        if let Some(last) = last.filter(|_| refusal == Refusal::LastAttempt || nothing_since) {
            asking.want.ends_as_the_last = true;
            return last;
        }
        let failure = match refusal {
            Refusal::Server(failure) => failure,
            Refusal::PositionOfAnother => {
                return Error::refused("the position to read after is one of another server group or database");
            }
            _ => return closed(),
        };
        let mut own = asking.seen.iter().filter(|(kind, _)| *kind == failure).map(|(_, error)| error);
        // Of the refusals for good, the first counts once the time is over; one that decides at once is the last thing
        // that happened. A refusal for now, and a failure to open, is told as it was last.
        let decided = asking.seen.last().is_some_and(|(kind, _)| *kind == failure);
        let over = asking.deadline.is_some_and(|at| at <= self.now());
        let good = matches!(failure, Failure::Credentials | Failure::Certificate | Failure::ConnectRefused);
        let error = if good && (over || !decided) { own.next() } else { own.next_back() };
        // Without one of its own, the call fails with what the servers last told another.
        let newest = || state.refusals.values().max_by_key(|(number, _)| *number).map(|(_, error)| error);
        error.or_else(newest).or_else(|| asking.seen.last().map(|(_, error)| error)).cloned().unwrap_or_else(|| {
            Error::connection("no connection to a server could be opened", crate::error::RequestOutcome::NotSent)
        })
    }

    /// Closes the pool: it leases nothing more, whoever waits is told, and it returns once every connection is closed.
    pub(crate) async fn close(&self) {
        let signal = Arc::new(T::Signal::default());
        let conns = {
            let mut state = self.lock();
            let mut conns: Vec<T::Conn> = Vec::new();
            for (_, watch) in std::mem::take(&mut state.watches) {
                match watch {
                    Watch::Opening(stop) => state.after.stop.push(stop),
                    Watch::Open(conn) => conns.push(conn),
                }
            }
            state.rules.close(self.now());
            state.carry(&self.tick);
            state.closed = true;
            let mut wakes = vec![Arc::clone(&self.tick)];
            for pool in state.pools.values_mut() {
                let (idle, waiting) = pool.state.close();
                conns.extend(idle.into_iter().map(|held| held.conn));
                wakes.extend(waiting);
            }
            for call in state.calls.values_mut() {
                wakes.push(Arc::clone(&call.signal));
            }
            wakes.extend(state.resting.values().map(Arc::clone));
            let asked: Vec<T::Conn> = state
                .pools
                .values()
                .flat_map(|pool| pool.out.iter())
                .filter(|(number, _)| state.questions.contains(number))
                .map(|(_, conn)| conn.clone())
                .collect();
            state.after.close.extend(asked.into_iter().map(|conn| (conn, "the pool is closed")));
            let stops: Vec<_> = state.calls.values_mut().filter_map(|call| call.opening.take()).collect();
            state.after.stop.extend(stops);
            state.after.wake.extend(wakes);
            state.closers.push(Arc::clone(&signal));
            conns
        };
        self.after();
        for conn in conns {
            conn.finish().await;
        }
        loop {
            {
                let state = self.lock();
                if state.checking == 0 && state.pools.values().all(|pool| pool.state.is_empty()) {
                    return;
                }
            }
            signal.wait(None).await;
        }
    }

    /// Lets go of a connection that is no more the pool's own, as a single one is.
    pub(crate) fn detach(&self, mut leased: Leased<T>) -> Option<T::Conn> {
        let seat = leased.seat.take()?;
        *lock(&seat.held.line.state) = LineState::Over;
        let mut state = self.lock();
        if let Some(pool) = state.pools.get_mut(&seat.place) {
            pool.out.remove(&seat.number);
            let wakes = pool.state.discard();
            state.after.wake.extend(wakes);
        }
        state.tidy(seat.place);
        drop(state);
        self.after();
        Some(seat.held.conn)
    }

    fn discard(&self, seat: &Seat<T>, reason: &str) {
        // Its requests fail now, and that tells the rules.
        seat.held.conn.abort(reason);
        let mut state = self.lock();
        if let Some(pool) = state.pools.get_mut(&seat.place) {
            pool.out.remove(&seat.number);
            let wakes = pool.state.discard();
            state.after.wake.extend(wakes);
        }
        state.tidy(seat.place);
        drop(state);
        self.after();
    }

    fn give_back(&self, seat: Seat<T>) {
        let mut state = self.lock();
        let retired = seat.held.line.retired.load(Ordering::Acquire);
        let known = state.rules.knows(seat.place.0);
        let fits =
            !retired && known && state.pools.get(&seat.place).is_some_and(|p| p.state.generation() == seat.generation);
        if !fits {
            drop(state);
            return self.discard(&seat, "its server gets no more work");
        }
        if let Some(pool) = state.pools.get_mut(&seat.place) {
            pool.out.remove(&seat.number);
            match pool.state.give_back(seat.held, Instant::now()) {
                Ok(wake) => state.after.wake.extend(wake),
                Err(held) => state.after.close.push((held.conn, "the pool is closed")),
            }
        }
        state.tidy(seat.place);
        drop(state);
        self.after();
    }
}

/// Has the next change told when the task that tells them ends.
struct Telling<T: Transport> {
    hub: Weak<Hub<T>>,
    /// As for [`Keeping`]: one that never ran starts no other.
    ran: bool,
}

impl<T: Transport> Drop for Telling<T> {
    fn drop(&mut self) {
        if let Some(hub) = self.hub.upgrade() {
            hub.lock().telling = false;
            if self.ran {
                hub.after();
            }
        }
    }
}

pub(crate) fn closed() -> Error {
    Error::refused("the pool is closed")
}

impl<T: Transport> Leased<T> {
    pub(crate) fn hub(&self) -> &Arc<Hub<T>> {
        &self.hub
    }

    /// The connection.
    pub(crate) fn conn(&self) -> &T::Conn {
        &self.seat.as_ref().expect("a lease holds its connection until it is given back").held.conn
    }

    pub(crate) fn server(&self) -> Option<ServerKey> {
        self.seat.as_ref().map(|seat| seat.place.0)
    }

    pub(crate) fn address(&self) -> Option<&ServerAddress> {
        self.seat.as_ref().map(|seat| &seat.address)
    }

    /// The connection fit for its new holder, or `None` once it is closed: one that was idle is probed unless it read a
    /// frame just before.
    async fn probed(mut self) -> Option<Self> {
        let config = &self.hub.config;
        let seat = self.seat.as_mut()?;
        if seat.doubtful {
            let conn = &seat.held.conn;
            let fresh = conn.last_received().elapsed() < config.health_check_bypass;
            let unasked = !config.health_check || fresh;
            if !conn.is_reusable() || !(unasked || conn.answers(config.health_check_timeout).await) {
                return None;
            }
            seat.doubtful = false;
        }
        Some(self)
    }

    /// Gives the connection back: closed when it can no longer be reused or still awaits an answer a holder reads, once
    /// the answers given up on have ended within the cancellation grace, reset when its session holds state, and closed
    /// when the reset fails or takes longer than the reset timeout.
    pub(crate) async fn release(mut self) {
        let hub = Arc::clone(&self.hub);
        let Some(seat) = self.seat.as_mut() else {
            return;
        };
        if let Some(record) = &hub.record {
            record.lease_used(seat.since.elapsed());
        }
        seat.doubtful = true;
        let conn = seat.held.conn.clone();
        let fit = conn.is_reusable()
            && conn.awaited_requests() == 0
            && conn.settles(hub.config.config.cancel_grace).await
            && (!conn.holds_session_state() || conn.resets(hub.config.reset_timeout).await);
        if fit && let Some(seat) = self.seat.take() {
            hub.give_back(seat);
        }
    }
}

impl<T: Transport> Holder for Leased<T> {
    fn failed(&self, error: &Error) {
        self.hub.failed(error);
    }
}

impl<T: Transport> Drop for Leased<T> {
    fn drop(&mut self) {
        let Some(mut seat) = self.seat.take() else {
            return;
        };
        // What gives it back may never run, and then drops it once more.
        if std::mem::replace(&mut seat.doubtful, true) {
            self.hub.discard(&seat, "the lease ended with the connection unfit for another");
        } else {
            let leased = Self { hub: Arc::clone(&self.hub), seat: Some(seat) };
            self.hub.transport.give_back(leased.release());
        }
    }
}

#[cfg(all(test, feature = "blocking"))]
mod tests {
    use super::*;

    #[test]
    fn a_pools_metrics_end_with_its_last_handle_whatever_the_keeper_holds() {
        let pool = crate::blocking::Pool::new("tcp://app:secret@localhost:1/shop").unwrap();
        let keeper = pool.hub().me.upgrade().unwrap();
        let handles = Arc::new(());
        let source = stats_source(&keeper.me, &handles);
        pool.close();
        assert!(source().is_some(), "a closed pool that is held is not gone");
        drop(handles);
        assert_eq!(source(), None);
    }
}
