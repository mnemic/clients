// SPDX-License-Identifier: Apache-2.0

//! The events, the timers, and what follows from each event.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use mnemic_protocol::{DeclaredRead, ListedServer, Position, ServerReport, Uuid};

use super::choosing::{Answer, Ask, Call, CallKey, Left, OwnWrites, Refusal};
use super::servers::{Entry, Failure, Link, Server, ServerKey, ServerState, State, View, Way};
use crate::address::ServerAddress;

/// The timers and limits, in milliseconds where they are times (`server-groups.md#timers`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Timers {
    pub(crate) heartbeat: u64,
    pub(crate) check_gap: u64,
    pub(crate) down_first: u64,
    pub(crate) down_most: u64,
    pub(crate) refused: u64,
    pub(crate) select: u64,
    pub(crate) latency_window: f64,
    pub(crate) stale_floor: u32,
    pub(crate) pause_first: u32,
    pub(crate) pause_most: u32,
}

impl Default for Timers {
    fn default() -> Self {
        Self {
            heartbeat: 10_000,
            check_gap: 500,
            down_first: 500,
            down_most: 10_000,
            refused: 10_000,
            select: 15_000,
            latency_window: 15.0,
            stale_floor: 2_000,
            pause_first: 20,
            pause_most: 1_000,
        }
    }
}

/// What the application asked for.
#[derive(Clone, Debug)]
pub(crate) struct Options {
    /// The addresses it gave, 1 to 64, none twice.
    pub(crate) given: Vec<ServerAddress>,
    /// Whether the client stays on the one address given.
    pub(crate) direct: bool,
    /// The only group it accepts.
    pub(crate) group: Option<Uuid>,
    /// Whether a declared read shows the pool's own writes.
    pub(crate) own_writes: bool,
    /// Whether it trusts servers by fingerprint, and so by the ones the list names too.
    pub(crate) trusts_fingerprints: bool,
    pub(crate) timers: Timers,
}

/// What whoever holds the rules does now, in this order.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Decision {
    /// Opens the watch numbered `watch` to the server at this address.
    Check { server: ServerKey, address: ServerAddress, watch: u64 },
    /// Closes the watch, or gives up the check, of this number.
    Unwatch { watch: u64 },
    /// Sends a Ping on the watch of this number, and measures its round trip.
    Ping { server: ServerKey, watch: u64 },
    /// Sends a Ping on every connection to the server that awaits an answer.
    Probe { server: ServerKey },
    /// Sends a Ping on every such connection and on its watch, with the short time for a sign of life.
    ProbeShort { server: ServerKey, watch: Option<u64> },
    /// Closes the server's idle connections. Leased ones close when they come back.
    Close { server: ServerKey },
    /// Closes the connections the server was to carry on to the one that takes writes.
    CloseThrough { server: ServerKey },
    /// Closes every connection to a server the client knows no more, leased ones when they come back.
    Forget { server: ServerKey },
    /// Gives a call its answer, in place of one it had before.
    Answer { call: CallKey, answer: Answer },
    /// Tells the application that the servers changed.
    Changed,
}

/// What a client knows of its servers. One event at a time, and each acts first on every timer that is due.
#[derive(Debug)]
pub(crate) struct Rules {
    pub(super) options: Options,
    /// The client's group: the option's, or the first one a server told of.
    pub(super) group: Option<Uuid>,
    /// Whether a server told of the client's group.
    pub(super) following: bool,
    /// Every server known, in the order the client learned of them. Never empty.
    pub(super) servers: Vec<Server>,
    pub(super) next_server: u32,
    /// The server a write goes to.
    pub(super) writable: Option<ServerKey>,
    /// The last server a write went to, and in which epoch, until another took over from it.
    pub(super) took_writes: Option<(ServerKey, i64)>,
    pub(super) highest_epoch: i64,
    pub(super) list: Vec<ListedServer>,
    pub(super) revision: Option<[u8; 16]>,
    /// How many reports were kept, which orders them.
    pub(super) reports: u64,
    pub(super) last_watch: u64,
    epoch_unsaid_since: Option<u64>,
    list_unsaid_since: Option<u64>,
    /// When every position was forgotten last.
    pub(super) forgot_at: Option<u64>,
    /// What is known of the pool's writes to each database, by its name in lower case.
    pub(super) own_writes: HashMap<String, OwnWrites>,
    pub(super) calls: Vec<Call>,
    pub(super) decisions: Vec<Decision>,
    shown: View,
    pub(super) closed: bool,
    pub(super) now: u64,
}

impl Rules {
    /// The rules of a pool set as `options` say, which the configuration checked.
    pub(crate) fn new(options: Options) -> Self {
        let servers: Vec<Server> = options
            .given
            .iter()
            .zip(0..)
            .map(|(address, key)| {
                let mut server = Server::new(ServerKey(key), None);
                server.addresses.push(Entry::new(address.clone(), true));
                server
            })
            .collect();
        let mut rules = Self {
            group: options.group,
            following: false,
            next_server: u32::try_from(servers.len()).unwrap_or(u32::MAX),
            servers,
            writable: None,
            took_writes: None,
            highest_epoch: 0,
            list: Vec::new(),
            revision: None,
            reports: 0,
            last_watch: 0,
            epoch_unsaid_since: None,
            list_unsaid_since: None,
            forgot_at: None,
            own_writes: HashMap::new(),
            calls: Vec::new(),
            decisions: Vec::new(),
            shown: View::default(),
            closed: false,
            now: 0,
            options,
        };
        rules.shown = rules.view();
        rules
    }

    /// What was decided since the last time, in order.
    pub(crate) fn take(&mut self) -> Vec<Decision> {
        std::mem::take(&mut self.decisions)
    }

    /// The state of the servers together.
    pub(crate) fn state(&self) -> State {
        if self.options.direct {
            State::Single
        } else if self.servers.iter().any(|s| s.addresses.iter().any(|a| a.tells_of_another)) {
            State::Split
        } else if self.following {
            State::Following
        } else if self.servers.first().is_some_and(|s| s.state == ServerState::Up) {
            State::Single
        } else {
            State::Finding
        }
    }

    /// Whether the client works as with one server that is in no group: each call opens the address itself, and nothing
    /// runs between calls.
    pub(crate) fn alone(&self) -> bool {
        self.options.direct || (self.options.given.len() == 1 && matches!(self.state(), State::Finding | State::Single))
    }

    /// Whether a server told of the client's group.
    pub(crate) fn follows(&self) -> bool {
        self.following
    }

    /// The client's group, once it has one.
    pub(crate) fn group(&self) -> Option<Uuid> {
        self.group
    }

    /// Whether the server is known still.
    pub(crate) fn knows(&self, server: ServerKey) -> bool {
        self.at(server).is_some()
    }

    /// When the time of the call to choose a server ends; `None` for one that is over, and with one server alone.
    pub(crate) fn deadline(&self, call: CallKey) -> Option<u64> {
        if self.alone() { None } else { self.call(call).map(|call| call.deadline) }
    }

    /// The highest position of the database that any answer told.
    pub(crate) fn position(&self, database: &str) -> Option<Position> {
        let value = self.own_writes.get(&database.to_ascii_lowercase())?.highest?;
        Some(Position { group: self.group?, value, database: database.to_owned() })
    }

    /// When [`act`](Self::act) has something to do, `None` while nothing is due.
    pub(crate) fn due(&self) -> Option<u64> {
        if self.closed || self.alone() {
            return None;
        }
        let servers = self.servers.iter().flat_map(|s| [s.check_due.filter(|_| s.check.is_none()), s.ping_due]);
        let calls = self.calls.iter().flat_map(|call| [Some(call.deadline), call.pause_ends()]);
        servers.chain(calls).chain([self.epoch_due(), self.list_due()]).flatten().min()
    }

    /// Acts on every timer that is due, each at its own time.
    pub(crate) fn act(&mut self, now: u64) {
        while let Some(due) = self.due().filter(|due| *due <= now) {
            self.now = self.now.max(due);
            for i in 0..self.servers.len() {
                if self.servers[i].ping_due.is_some_and(|at| at <= self.now) {
                    self.ping(i);
                }
            }
            for call in &mut self.calls {
                call.end_pauses(self.now);
            }
            self.settle();
            let late: Vec<CallKey> = self.calls.iter().filter(|c| c.deadline <= self.now).map(|c| c.key).collect();
            for call in late {
                let why = self.why_none(call);
                self.refuse(call, why);
            }
        }
        self.now = self.now.max(now);
    }

    /// The application made its first call: with several addresses given, all are checked at once.
    pub(crate) fn start(&mut self, now: u64) {
        self.act(now);
        if !self.closed && !self.alone() {
            for i in 0..self.servers.len() {
                self.check_soon(i);
            }
        }
        self.settle();
    }

    /// A server answered on the connection `link` with its report, or with none though it was asked. Returns the server
    /// the connection belongs to from now on, or `None` when it is of no use and is to be closed.
    pub(crate) fn reported(&mut self, now: u64, link: &Link, report: Option<&Arc<ServerReport>>) -> Option<ServerKey> {
        self.act(now);
        if self.closed {
            return None;
        }
        let i = self.at(link.server)?;
        let server = &self.servers[i];
        let (checked, watched) = match link.way {
            // What a session router's other end tells is not the word of the server that was reached.
            Way::Through => return Some(link.server),
            Way::Pool => (false, false),
            Way::Watch(n) => (server.check == Some(n), server.watch == Some(n)),
        };
        if matches!(link.way, Way::Watch(_)) && !checked && !watched {
            return None;
        }
        let kept = match report {
            // What a start that is over still tells counts for nothing, whatever group it was of.
            Some(report) if !checked && !self.servers[i].is_news(report) && self.group != Some(report.group) => {
                Some(link.server)
            }
            Some(report) if self.group.is_none_or(|group| group == report.group) => {
                self.told(link, report, checked, watched)
            }
            None if !self.following && self.options.group.is_none() && self.options.given.len() == 1 => {
                self.servers[i].set_up();
                Some(link.server)
            }
            _ => {
                self.told_of_another(link);
                None
            }
        };
        self.settle();
        kept.filter(|key| self.at(*key).is_some())
    }

    /// The connection `link` failed, which was opened for `call` when one is named. `part` is a number drawn from 0.5 to
    /// 1, the part of its step a server that is down waits for its next check.
    pub(crate) fn failed(&mut self, now: u64, link: &Link, failure: Failure, part: f64, call: Option<CallKey>) {
        self.act(now);
        let Some(i) = self.at(link.server).filter(|_| !self.closed) else {
            return;
        };
        let call = call.filter(|call| self.call(*call).is_some());
        let (checked, watched) = match link.way {
            Way::Through => {
                if let Some(call) = call {
                    self.not_carried(call, link.server);
                }
                self.settle();
                return;
            }
            Way::Pool => (false, false),
            Way::Watch(n) => (self.servers[i].check == Some(n), self.servers[i].watch == Some(n)),
        };
        if matches!(link.way, Way::Watch(_)) && !checked && !watched {
            return;
        }
        let alone = self.alone();
        if !alone && self.says_nothing(i, link, failure, part, call) {
            self.settle();
            return;
        }
        self.servers[i].last_failure = Some((failure, self.now));
        if alone {
            if let Some(call) = call {
                self.refuse(call, Refusal::Server(failure));
            }
            return;
        }
        let took_writes = self.writable == Some(link.server);
        if let Some(entry) = self.servers[i].entry_mut(&link.address) {
            entry.tells_of_another = false;
        }
        // The connection is over, so whoever holds it closes it without being told.
        self.servers[i].drop_link(link.way);
        match failure {
            Failure::Credentials | Failure::Certificate => self.cannot_use(i, &link.address),
            _ if checked => self.could_not_reach(i, &link.address, part),
            // An idle limit may have ended the watch. Only a failed opening of the next one counts.
            Failure::WatchEnded => {
                if watched {
                    self.check_soon(i);
                }
            }
            _ => self.suspect(i),
        }
        if let Some(call) = call {
            self.failed_for(call, link.server, failure, took_writes);
        }
        self.settle();
    }

    /// Whether the server refused a `Connect` so that it says nothing about the server, which answered: the one of `call`,
    /// or the one of a check for a reason that passes. Does what follows from it.
    fn says_nothing(&mut self, i: usize, link: &Link, failure: Failure, part: f64, call: Option<CallKey>) -> bool {
        match (failure, link.way) {
            (Failure::ConnectBusy, Way::Watch(_)) => {
                self.servers[i].drop_link(link.way);
                self.no_place_for_a_check(i, &link.address, part);
            }
            (Failure::ConnectBusy, _) => {
                if let Some(call) = call {
                    self.connect_busy(call, link.server, part);
                }
            }
            (Failure::ConnectRefused, Way::Pool) => {
                if let Some(call) = call {
                    self.connect_refused(call, link.server);
                }
            }
            _ => return false,
        }
        true
    }

    /// Whether no call waits for a server.
    #[cfg(all(test, feature = "tokio", feature = "blocking"))]
    pub(crate) fn is_at_rest(&self) -> bool {
        self.calls.is_empty()
    }

    /// The watch read the Pong of its Ping after `round_trip` milliseconds.
    pub(crate) fn ponged(&mut self, now: u64, link: &Link, round_trip: f64) {
        self.act(now);
        let Some(i) = self.at(link.server) else {
            return;
        };
        let server = &mut self.servers[i];
        if matches!(link.way, Way::Watch(n) if server.watch == Some(n)) {
            server.round_trip = Some(server.round_trip.map_or(round_trip, |known| known * 0.8 + round_trip * 0.2));
        }
    }

    /// The number of connections to the server that are in use, as from now.
    pub(crate) fn in_use(&mut self, server: ServerKey, count: usize) {
        if let Some(i) = self.at(server) {
            self.servers[i].in_use = count;
        }
    }

    /// The call asks for a server. Its answer is the last [`Decision::Answer`] that names it.
    pub(crate) fn choose(&mut self, now: u64, key: CallKey, ask: Ask) {
        self.act(now);
        let call = Call::new(key, ask, self.now, self.now + self.options.timers.select);
        let deadline = call.deadline;
        self.calls.push(call);
        if self.closed {
            self.refuse(key, Refusal::Closed);
            return;
        }
        if !self.try_give(key) {
            self.wait(key);
        }
        if deadline <= self.now && self.call(key).is_some() {
            let why = self.why_none(key);
            self.refuse(key, why);
        }
        self.start_checks();
    }

    /// The call has its connection, or its caller gave up: nothing moves it any more. Returns what its next attempt goes
    /// on from, `None` for a call that was refused.
    pub(crate) fn leave(&mut self, now: u64, key: CallKey) -> Option<Left> {
        self.act(now);
        let place = self.calls.iter().position(|call| call.key == key)?;
        Some(self.calls.remove(place).left())
    }

    /// An answer to a statement of `database` sent at `sent_at`, an error too, told the position `value`, and whether it
    /// is `current`. The exact moment, since a read may follow a lost write within the same millisecond.
    pub(crate) fn positioned(&mut self, now: u64, database: &str, value: i64, current: bool, sent_at: Duration) {
        self.act(now);
        if self.forgot_at.is_some_and(|forgot| sent_at < Duration::from_millis(forgot)) {
            return;
        }
        let own = self.own_writes.entry(database.to_ascii_lowercase()).or_default();
        own.highest = own.highest.max(Some(value));
        if current && own.lost_at.is_some_and(|lost| sent_at > lost) {
            own.lost_at = None;
        }
    }

    /// The client learned at this moment that nobody knows the position of a write to `database`.
    pub(crate) fn write_lost(&mut self, now: u64, database: &str, at: Duration) {
        self.act(now);
        self.own_writes.entry(database.to_ascii_lowercase()).or_default().lost_at = Some(at);
    }

    /// What a declared read is sent with, worked out right before it is sent; `None` when it is sent as any query.
    pub(crate) fn bounds(&self, ask: &Ask) -> Option<DeclaredRead> {
        let told = self.following || (self.options.direct && self.servers.iter().any(|s| s.report.is_some()));
        if !told || !ask.declared() {
            return None;
        }
        // Current data has every write, so a current read names no position.
        let current = DeclaredRead::default();
        let Some(max_staleness_ms) = ask.staleness else {
            return Some(current);
        };
        let after = ask.after.as_ref().map(|after| after.value);
        let own = self.own_writes.get(&ask.database.to_ascii_lowercase()).filter(|_| self.options.own_writes);
        if own.is_some_and(|own| own.lost_at.is_some()) {
            return Some(current);
        }
        Some(DeclaredRead { max_staleness_ms, min_position: after.max(own.and_then(|own| own.highest)) })
    }

    /// The pool closes: every connection does and every call fails. No later event changes anything.
    pub(crate) fn close(&mut self, now: u64) {
        self.act(now);
        if self.closed {
            return;
        }
        self.closed = true;
        for i in 0..self.servers.len() {
            self.let_go(i);
            self.servers[i].check_due = None;
            self.decisions.push(Decision::Forget { server: self.servers[i].key });
        }
        let calls: Vec<CallKey> = self.calls.iter().map(|call| call.key).collect();
        for call in calls {
            self.refuse(call, Refusal::Closed);
        }
    }

    /// Works the whole state out again after an event: what started again, who takes writes, what each call is given,
    /// which checks begin and whether the application is told.
    fn settle(&mut self) {
        if self.closed {
            return;
        }
        self.start_again();
        self.believe();
        let calls: Vec<CallKey> = self.calls.iter().map(|call| call.key).collect();
        for call in calls {
            self.reconsider(call);
        }
        let alone = self.alone();
        for i in 0..self.servers.len() {
            if alone {
                self.let_go(i);
                self.servers[i].check_due = None;
            } else if self.servers[i].is_unwatched() {
                self.check_soon(i);
            }
        }
        self.start_checks();
        let view = self.view();
        if !view.tells_the_same_as(&self.shown) {
            self.decisions.push(Decision::Changed);
        }
        self.shown = view;
    }

    /// Begins the checks that are due.
    fn start_checks(&mut self) {
        if self.closed || self.alone() {
            return;
        }
        for server in &mut self.servers {
            if server.check.is_none() && server.check_due.is_some_and(|due| due <= self.now) {
                self.last_watch += 1;
                server.check = Some(self.last_watch);
                server.check_began = Some(self.now);
                server.check_due = None;
                let (key, address) = (server.key, server.address().clone());
                self.decisions.push(Decision::Check { server: key, address, watch: self.last_watch });
            }
        }
    }

    /// The servers that are up and told of the group, whose word counts for what is said now.
    fn speaking(&self) -> impl Iterator<Item = &Arc<ServerReport>> {
        self.servers.iter().filter(|s| s.state == ServerState::Up).filter_map(|s| s.report.as_ref())
    }

    /// The highest epoch the servers say now, when it is below the highest one known and one that takes writes says it,
    /// as after the group was set up again. A server that only reads may be cut off from the others, and one that knows a
    /// higher epoch than the one that takes writes shows that this one is, so neither means that anything started again.
    fn another_start(&self) -> Option<i64> {
        let said = self.speaking().map(|report| report.epoch).max().filter(|said| *said < self.highest_epoch)?;
        self.servers.iter().any(|s| s.claims(said)).then_some(said)
    }

    /// When the epoch starts again from what the servers say.
    fn epoch_due(&self) -> Option<u64> {
        self.epoch_unsaid_since.map(|since| since + 2 * self.options.timers.heartbeat)
    }

    /// When the list starts again from what the servers have.
    fn list_due(&self) -> Option<u64> {
        self.list_unsaid_since.map(|since| since + 2 * self.options.timers.heartbeat)
    }

    /// Notes since when nobody says the highest epoch or has the list, and starts them again after two heartbeats
    /// (`server-groups.md#who-takes-writes`).
    fn start_again(&mut self) {
        if self.options.direct {
            return;
        }
        loop {
            let another_start = self.another_start();
            self.epoch_unsaid_since = another_start.and(self.epoch_unsaid_since.or(Some(self.now)));
            let speaks = self.speaking().next().is_some();
            let unsaid = speaks && !self.speaking().any(|report| Some(report.revision) == self.revision);
            self.list_unsaid_since = if unsaid { self.list_unsaid_since.or(Some(self.now)) } else { None };
            let newest = |rules: &Self, epoch: Option<i64>| {
                let have = rules.speaking().filter(|report| epoch.is_none_or(|epoch| report.epoch == epoch));
                have.max_by_key(|report| report.revision).cloned()
            };
            let due = |due: Option<u64>| due.is_some_and(|due| due <= self.now);
            let list = if due(self.epoch_due()) {
                let list = newest(self, another_start);
                self.highest_epoch = another_start.unwrap_or(self.highest_epoch);
                self.own_writes.clear();
                self.forgot_at = Some(self.now);
                self.epoch_unsaid_since = None;
                list
            } else if due(self.list_due()) {
                newest(self, None)
            } else {
                return;
            };
            self.list_unsaid_since = None;
            if let Some(report) = list {
                self.take_list(&report);
            }
        }
    }

    /// Finds the server that takes writes: the one that says so itself in the highest epoch. Two that say so break the
    /// protocol, and the first believed stays.
    fn believe(&mut self) {
        let claims = |server: &&Server| server.claims(self.highest_epoch);
        let believed = self.writable.filter(|key| self.servers.iter().filter(claims).any(|s| s.key == *key));
        let first = || self.servers.iter().filter(claims).min_by_key(|s| s.claim_order).map(|s| s.key);
        self.writable = believed.or_else(first);
        if let Some(writable) = self.writable {
            self.took_writes = Some((writable, self.highest_epoch));
            for server in self.servers.iter_mut().filter(|s| s.carries) {
                server.carries = false;
                self.decisions.push(Decision::CloseThrough { server: server.key });
            }
        }
    }
}
