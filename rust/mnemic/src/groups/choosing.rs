// SPDX-License-Identifier: Apache-2.0

//! Which server a call is given, and how long it waits for one (`server-groups.md#choosing-a-server`).

use std::time::Duration;

use mnemic_protocol::{Position, ServerFlags};

use super::rules::{Decision, Rules};
use super::sent_again::Next;
use super::servers::{Failure, Server, ServerKey, ServerState, State, part_of};
use crate::address::{Reads, ServerAddress};
use crate::transaction::RetryPolicy;

/// Names a call, by a number whoever holds the rules gives it.
pub(crate) type CallKey = u64;

/// What a call asks a server for.
#[derive(Clone, Debug, Default)]
pub(crate) struct Ask {
    /// Where it may go; a write goes to the server that takes writes.
    pub(crate) reads: Reads,
    /// How many milliseconds the data of a declared read may be behind, `None` for current data.
    pub(crate) staleness: Option<u32>,
    /// The database its session is bound to.
    pub(crate) database: String,
    /// The position its data must have reached.
    pub(crate) after: Option<Position>,
    /// The servers it failed on, which go last.
    pub(crate) failed_on: Vec<ServerKey>,
    /// Two numbers drawn from 0 up to 1.
    pub(crate) draw: (f64, f64),
    /// Whether only the server that takes writes is left to ask, since one that only reads refused the user.
    pub(crate) writable_decides: bool,
    /// What the attempts before came to, which it goes on from.
    pub(crate) attempts: Attempts,
}

impl Ask {
    pub(crate) fn declared(&self) -> bool {
        self.reads != Reads::Writable
    }

    /// Whether it may go to the server that takes writes.
    fn wants_writable(&self) -> bool {
        self.reads != Reads::ReadOnly || self.writable_decides
    }

    /// Whether it may go to a server that only reads.
    fn wants_readers(&self) -> bool {
        self.declared() && !self.writable_decides
    }
}

/// The time a call has to choose a server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Time {
    deadline: u64,
    /// Whether it started again, which it does once.
    moved: bool,
}

/// What the attempts of a call's work came to that ended before the next (`server-groups.md#how-often-it-is-sent-again`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Attempts {
    /// How many ended in a conflict or for a lack of resources, the only ones whose number is bounded.
    counted: u32,
    /// How many in a row ended since their server had changed or gone away.
    changed: u32,
    /// How many in a row, the last among them, wrote nothing.
    unwritten: u32,
    /// The time to choose a server that such a row shares; `None` when the next attempt has one of its own.
    time: Option<Time>,
    /// Until when none of the servers the work failed on is asked.
    pub(super) paused_until: Option<u64>,
}

impl Attempts {
    /// Those of work whose every choice ends at `deadline`, whatever happens to the servers meanwhile.
    pub(crate) fn until(deadline: u64) -> Self {
        Self { time: Some(Time { deadline, moved: true }), ..Self::default() }
    }
}

/// What a call that has its connection, or gave up, leaves for its next attempt.
#[derive(Clone, Debug)]
pub(crate) struct Left {
    /// With the time of this one, which the next shares unless [`Rules::ended`] says otherwise.
    pub(crate) attempts: Attempts,
    /// The servers it failed on, those a connection could not be opened to among them.
    pub(crate) failed_on: Vec<ServerKey>,
    pub(crate) writable_decides: bool,
}

/// Why a call gets no server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// Servers answer, and none takes writes.
    NoWritableServer,
    /// Servers answer, and none fits the declared read.
    NoReadableServer,
    /// No server answers.
    NoServerAnswered,
    /// The addresses are not those of one group, or not of the one asked for.
    ServersNotOneGroup,
    /// A server's own refusal, or the failure to open a connection to it.
    Server(Failure),
    /// The position is one of another group or database.
    PositionOfAnother,
    /// A server fits, and the call failed on it and waits out a pause: it fails with what ended its last attempt.
    LastAttempt,
    /// The pool is closed.
    Closed,
}

impl Refusal {
    /// Whether the call waited until its time was over; any other refusal has a reason of its own.
    pub(crate) fn is_late(self) -> bool {
        matches!(
            self,
            Self::NoWritableServer
                | Self::NoReadableServer
                | Self::NoServerAnswered
                | Self::LastAttempt
                | Self::Server(Failure::Opening | Failure::ConnectBusy)
        )
    }
}

/// What a call is given.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Answer {
    /// It opens or takes a connection to the server at this address; `through`, one the server may carry on.
    Server { server: ServerKey, address: ServerAddress, through: bool },
    /// Nothing yet.
    Wait,
    /// Nothing, and it is over.
    Refused(Refusal),
}

/// What a pool knows of its own writes to a database.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct OwnWrites {
    /// The highest position any answer told.
    pub(super) highest: Option<i64>,
    /// When the client last learned that a write's position is unknown, until an answer covers it.
    pub(super) lost_at: Option<Duration>,
}

/// A call that has no connection yet.
#[derive(Debug)]
pub(super) struct Call {
    pub(super) key: CallKey,
    ask: Ask,
    pub(super) deadline: u64,
    moved: bool,
    given: Option<Given>,
    waits: bool,
    /// The first refusal by a server that only reads.
    refused_with: Option<Failure>,
    /// The servers that refused its `Connect` for good.
    refused_by: Vec<ServerKey>,
    /// The servers its work failed on or that refused its `Connect` for now, and when it may ask each again.
    paused_on: Vec<(ServerKey, u64)>,
    /// The step of its last pause for a `Connect` refused for now, 0 before the first.
    pause_step: u64,
    /// The servers that could not carry it on.
    not_carried_by: Vec<ServerKey>,
}

#[derive(Clone, Debug)]
struct Given {
    server: ServerKey,
    address: ServerAddress,
    through: bool,
    /// Whether it was the server that takes writes.
    to_writable: bool,
}

impl Call {
    /// A call that asks at `now`, whose time ends at `deadline` unless it shares that of an attempt before.
    pub(super) fn new(key: CallKey, ask: Ask, now: u64, deadline: u64) -> Self {
        let Time { deadline, moved } = ask.attempts.time.unwrap_or(Time { deadline, moved: false });
        let paused = ask.attempts.paused_until.filter(|until| *until > now);
        let paused_on = paused.map(|until| ask.failed_on.iter().map(|server| (*server, until)).collect());
        Self {
            key,
            ask,
            deadline,
            moved,
            given: None,
            waits: false,
            refused_with: None,
            refused_by: Vec::new(),
            paused_on: paused_on.unwrap_or_default(),
            pause_step: 0,
            not_carried_by: Vec::new(),
        }
    }

    pub(super) fn left(self) -> Left {
        let time = Some(Time { deadline: self.deadline, moved: self.moved });
        Left {
            attempts: Attempts { time, ..self.ask.attempts },
            failed_on: self.ask.failed_on,
            writable_decides: self.ask.writable_decides,
        }
    }

    /// When it may ask the first of the servers again that it leaves alone for now.
    pub(super) fn pause_ends(&self) -> Option<u64> {
        self.paused_on.iter().map(|(_, until)| *until).min()
    }

    pub(super) fn end_pauses(&mut self, now: u64) {
        self.paused_on.retain(|(_, until)| *until > now);
    }

    fn is_paused_on(&self, server: ServerKey) -> bool {
        self.paused_on.iter().any(|(paused, _)| *paused == server)
    }

    fn failed_on(&mut self, server: ServerKey) {
        if !self.ask.failed_on.contains(&server) {
            self.ask.failed_on.push(server);
        }
    }
}

impl Rules {
    pub(super) fn call(&self, key: CallKey) -> Option<&Call> {
        self.calls.iter().find(|call| call.key == key)
    }

    fn call_mut(&mut self, key: CallKey) -> Option<&mut Call> {
        self.calls.iter_mut().find(|call| call.key == key)
    }

    /// Looks at a call again: whether the server it was given still fits, or one it waits for came.
    pub(super) fn reconsider(&mut self, key: CallKey) {
        let Some(call) = self.call(key) else {
            return;
        };
        if let Some(given) = &call.given {
            let stays = !self.is_of_another(&call.ask)
                && self.state() != State::Split
                && self.at(given.server).map(|i| &self.servers[i]).is_some_and(|server| {
                    server.entry(&given.address).is_some()
                        && if given.through { self.carries_on(server) } else { self.fits(call, server) }
                });
            if stays {
                return;
            }
            self.release(key);
        }
        let waits = self.call(key).is_some_and(|call| call.waits);
        if !self.try_give(key) && !waits {
            self.wait(key);
        }
    }

    /// Gives the call a server, or refuses it when waiting is of no use. False when it has to wait.
    pub(super) fn try_give(&mut self, key: CallKey) -> bool {
        let Some(call) = self.call(key) else {
            return true;
        };
        let (server, through) = if self.is_of_another(&call.ask) {
            self.refuse(key, Refusal::PositionOfAnother);
            return true;
        } else if self.alone() {
            (self.servers.first(), false)
        } else if self.state() == State::Split {
            self.refuse(key, Refusal::ServersNotOneGroup);
            return true;
        } else if self.servers.iter().all(|server| server.state == ServerState::Refused) {
            self.refuse(key, self.servers_own_refusal().unwrap_or(Refusal::ServersNotOneGroup));
            return true;
        } else if let Some(server) = self.pick(call) {
            (Some(server), false)
        } else {
            (self.carrier(call), true)
        };
        let Some(server) = server else {
            return false;
        };
        let given = Given {
            server: server.key,
            address: server.address().clone(),
            through,
            to_writable: !through && server.claims(self.highest_epoch),
        };
        let answer = Answer::Server { server: given.server, address: given.address.clone(), through };
        if through && let Some(i) = self.at(given.server) {
            self.servers[i].carries = true;
        }
        if let Some(call) = self.call_mut(key) {
            call.given = Some(given);
            call.waits = false;
        }
        self.decisions.push(Decision::Answer { call: key, answer });
        true
    }

    /// The server the call goes to now; one it already failed on only when no other fits.
    fn pick(&self, call: &Call) -> Option<&Server> {
        let ask = &call.ask;
        let goes_on = !ask.failed_on.is_empty();
        for again in [false, true] {
            let in_turn = |server: &&Server| ask.failed_on.contains(&server.key) == again;
            let mut takes_writes: Vec<&Server> = Vec::new();
            if ask.wants_writable() {
                let claims = |s: &&Server| s.claims(self.highest_epoch) && !call.is_paused_on(s.key);
                takes_writes.extend(self.servers.iter().filter(claims).filter(in_turn));
            }
            let writable = takes_writes.into_iter().min_by_key(|s| (self.writable != Some(s.key), s.claim_order));
            let mut readers: Vec<&Server> = Vec::new();
            if ask.wants_readers() {
                readers.extend(self.servers.iter().filter(|s| self.serves(s, call)).filter(in_turn));
            }
            // One that failed on a server takes the one that takes writes next, wherever it would rather go.
            match ask.reads {
                Reads::Nearest if !goes_on => readers.extend(writable),
                Reads::PreferReadOnly if !goes_on && !readers.is_empty() => {}
                _ if writable.is_some() => return writable,
                _ => {}
            }
            if !readers.is_empty() {
                return self.draw(readers, ask.draw);
            }
        }
        None
    }

    /// Of these servers, those as fast as the fastest, and of two of them drawn the one with fewer connections in use.
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss)]
    fn draw<'a>(&self, servers: Vec<&'a Server>, draw: (f64, f64)) -> Option<&'a Server> {
        let fastest = servers.iter().filter_map(|s| s.round_trip).min_by(f64::total_cmp);
        let most = fastest.map(|fastest| fastest + self.options.timers.latency_window);
        let mut near: Vec<&Server> = servers
            .into_iter()
            .filter(|s| s.round_trip.zip(most).is_none_or(|(round_trip, most)| round_trip <= most))
            .collect();
        near.sort_by(|a, b| a.id.cmp(&b.id));
        let n = near.len();
        if n < 2 {
            return near.first().copied();
        }
        let first = ((draw.0 * n as f64) as usize).min(n - 1);
        let mut second = ((draw.1 * (n - 1) as f64) as usize).min(n - 2);
        if second >= first {
            second += 1;
        }
        Some(if near[second].in_use < near[first].in_use { near[second] } else { near[first] })
    }

    /// Whether the server only reads, and can answer this declared read of the call, which it did not refuse.
    fn serves(&self, server: &Server, call: &Call) -> bool {
        let Some(report) = server.report.as_ref().filter(|_| server.state == ServerState::Up) else {
            return false;
        };
        let listed = self.at(server.key).is_some_and(|i| self.is_listed(i));
        if report.flags.contains(ServerFlags::TAKES_WRITES)
            || call.refused_by.contains(&server.key)
            || call.is_paused_on(server.key)
            || !listed
            || report.epoch != self.highest_epoch
        {
            return false;
        }
        let Some(staleness) = call.ask.staleness else {
            return report.flags.contains(ServerFlags::SERVES_CURRENT_READS);
        };
        report.flags.contains(ServerFlags::SERVES_STALE_READS)
            && report.staleness_ms.is_some_and(|age| age <= staleness.max(self.options.timers.stale_floor))
    }

    /// Whether the server the call was given is still one its choice may be.
    fn fits(&self, call: &Call, server: &Server) -> bool {
        if self.alone() {
            return true;
        }
        let failed_on = |key: ServerKey| call.ask.failed_on.contains(&key);
        let takes_writes = self.writable == Some(server.key)
            || (server.claims(self.highest_epoch) && self.writable.is_some_and(failed_on));
        (call.ask.wants_writable() && takes_writes) || (call.ask.wants_readers() && self.serves(server, call))
    }

    /// A server that may carry the call on to the one that takes writes, which is named and cannot be reached. One the
    /// call failed on is held back by the pause like any other, and then goes last like any other.
    fn carrier(&self, call: &Call) -> Option<&Server> {
        let may = |s: &&Server| !call.not_carried_by.contains(&s.key) && !call.is_paused_on(s.key);
        let carriers = self.servers.iter().filter(|s| self.carries_on(s)).filter(may);
        let (failed, others): (Vec<_>, Vec<_>) = carriers.partition(|s| call.ask.failed_on.contains(&s.key));
        let first = if others.is_empty() { failed } else { others };
        if call.ask.wants_writable() { self.draw(first, call.ask.draw) } else { None }
    }

    /// Whether the server may carry calls on: the one that takes writes is named, and only others can be reached.
    fn carries_on(&self, server: &Server) -> bool {
        self.writable.is_none()
            && server.state == ServerState::Up
            && server.report.as_ref().is_some_and(|report| report.epoch == self.highest_epoch)
            && self.at(server.key).is_some_and(|i| self.is_listed(i))
            && self.named().is_some_and(|i| matches!(self.servers[i].state, ServerState::Down | ServerState::Refused))
    }

    /// Whether the call reads after a position that is of another group or database, as far as is known.
    fn is_of_another(&self, ask: &Ask) -> bool {
        ask.after.as_ref().is_some_and(|after| match self.group {
            Some(group) => after.group != group || !after.database.eq_ignore_ascii_case(&ask.database),
            None => self.servers.first().is_some_and(|server| server.state == ServerState::Up),
        })
    }

    /// Has the call wait. The first of those that wait has every server that is down checked as if it had just failed.
    /// Beside it the others change nothing, or a client with many calls would never let the waits grow.
    pub(super) fn wait(&mut self, key: CallKey) {
        let first = !self.calls.iter().any(|call| call.waits && call.key != key);
        if let Some(call) = self.call_mut(key) {
            call.waits = true;
        }
        self.decisions.push(Decision::Answer { call: key, answer: Answer::Wait });
        if first {
            for i in 0..self.servers.len() {
                if self.servers[i].state == ServerState::Down {
                    self.servers[i].step = 0;
                    self.check_soon(i);
                }
            }
        }
    }

    /// Ends the call without a server.
    pub(super) fn refuse(&mut self, key: CallKey, why: Refusal) {
        self.calls.retain(|call| call.key != key);
        self.decisions.push(Decision::Answer { call: key, answer: Answer::Refused(why) });
    }

    pub(super) fn refuse_all(&mut self) {
        let calls: Vec<CallKey> = self.calls.iter().map(|call| call.key).collect();
        for call in calls {
            self.refuse(call, Refusal::ServersNotOneGroup);
        }
    }

    /// Takes the server back from the call. Its time starts again, once, when that server lost the right to take writes,
    /// which its own report or a higher epoch says. An opening that failed is part of the time the call has.
    fn release(&mut self, key: CallKey) {
        let deadline = self.now + self.options.timers.select;
        let epoch = self.highest_epoch;
        let Some(given) = self.call_mut(key).and_then(|call| call.given.take()) else {
            return;
        };
        let takes_writes = self
            .at(given.server)
            .and_then(|i| self.servers[i].report.as_ref())
            .is_some_and(|report| report.flags.contains(ServerFlags::TAKES_WRITES) && report.epoch == epoch);
        if given.to_writable
            && !takes_writes
            && let Some(call) = self.call_mut(key).filter(|call| !call.moved)
        {
            call.moved = true;
            call.deadline = deadline;
        }
    }

    /// The connection opened for the call failed.
    pub(super) fn failed_for(&mut self, key: CallKey, server: ServerKey, failure: Failure, took_writes: bool) {
        let Some(call) = self.call_mut(key) else {
            return;
        };
        call.failed_on(server);
        if failure != Failure::Credentials {
            return;
        }
        // A server that only reads may not know a new user yet, and the word of the one that takes writes is final.
        if call.ask.wants_readers() && !took_writes {
            call.ask.writable_decides = true;
            call.refused_with.get_or_insert(failure);
        } else {
            self.refuse(key, Refusal::Server(failure));
        }
    }

    /// The server refused the call's `Connect` for good and not for its user, as for a database it has not yet. A
    /// declared read asks the next server that only reads, and last the one that takes writes, whose word is final.
    pub(super) fn connect_refused(&mut self, key: CallKey, server: ServerKey) {
        let final_word = self.at(server).is_some_and(|i| self.servers[i].claims(self.highest_epoch));
        let Some(call) = self.call_mut(key) else {
            return;
        };
        if final_word || !call.ask.declared() {
            self.refuse(key, Refusal::Server(Failure::ConnectRefused));
            return;
        }
        call.failed_on(server);
        call.refused_by.push(server);
        call.refused_with.get_or_insert(Failure::ConnectRefused);
        let left = self.call(key).is_some_and(|c| self.servers.iter().any(|other| self.serves(other, c)));
        if !left && let Some(call) = self.call_mut(key) {
            call.ask.writable_decides = true;
        }
        self.take_back(key, server);
    }

    /// The server refused the call's `Connect` for a reason that passes. The call goes to another that fits, and to this
    /// one again after the drawn `part` of a step that doubles.
    pub(super) fn connect_busy(&mut self, key: CallKey, server: ServerKey, part: f64) {
        let (now, timers) = (self.now, self.options.timers);
        let Some(call) = self.call_mut(key) else {
            return;
        };
        let doubled = (call.pause_step * 2).min(timers.pause_most.into());
        call.pause_step = if doubled == 0 { timers.pause_first.into() } else { doubled };
        call.end_pauses(now);
        call.paused_on.push((server, now + part_of(call.pause_step, part)));
        call.failed_on(server);
        self.take_back(key, server);
    }

    /// Takes this server back from the call, unless it was given another meanwhile.
    fn take_back(&mut self, key: CallKey, server: ServerKey) {
        if self.call(key).and_then(|call| call.given.as_ref()).is_some_and(|given| given.server == server) {
            self.release(key);
        }
    }

    /// The server could not carry the call on.
    pub(super) fn not_carried(&mut self, key: CallKey, server: ServerKey) {
        if let Some(call) = self.call_mut(key) {
            call.not_carried_by.push(server);
        }
        self.release(key);
    }

    /// Why the call, whose time is over, has no connection.
    pub(super) fn why_none(&mut self, key: CallKey) -> Refusal {
        // With its time, the pause is over too.
        let paused = self.call_mut(key).is_some_and(|call| !std::mem::take(&mut call.paused_on).is_empty());
        let Some(call) = self.call(key) else {
            return Refusal::Closed;
        };
        if call.given.is_some() {
            Refusal::Server(Failure::Opening)
        } else if paused && call.pause_step > 0 {
            Refusal::Server(Failure::ConnectBusy)
        } else if paused && self.pick(call).is_some() {
            Refusal::LastAttempt
        } else if let Some(refused) = call.refused_with {
            Refusal::Server(refused)
        } else if self.servers.iter().any(|server| server.state == ServerState::Up) {
            if call.ask.declared() { Refusal::NoReadableServer } else { Refusal::NoWritableServer }
        } else {
            self.servers_own_refusal().unwrap_or(Refusal::NoServerAnswered)
        }
    }

    /// The latest refusal of the user or of the client's trust among the servers that refused.
    fn servers_own_refusal(&self) -> Option<Refusal> {
        let refused = self.servers.iter().filter(|server| server.state == ServerState::Refused);
        refused
            .filter_map(|server| server.last_failure)
            .filter(|(failure, _)| matches!(failure, Failure::Credentials | Failure::Certificate))
            .max_by_key(|(_, at)| *at)
            .map(|(failure, _)| Refusal::Server(failure))
    }

    /// An attempt that had its connection ended, and `next` follows. Returns the pause after it, `unit` of its step, a
    /// number drawn from 0 up to 1, and `None` when nothing is sent again: after as many conflicts as `conflicts` allows, or
    /// once the time is over that attempts in a row have whose server changed or went away.
    ///
    /// The pause after [`Next::Again`] holds for every server, so the caller waits it out. Any other holds for the servers
    /// the work failed on alone, and the caller chooses at once: the moment another fits is not to be slept through.
    pub(crate) fn ended(
        &mut self,
        now: u64,
        attempts: &mut Attempts,
        next: Next,
        unit: f64,
        conflicts: RetryPolicy,
    ) -> Option<Duration> {
        self.act(now);
        let (now, timers) = (self.now, self.options.timers);
        let growing = RetryPolicy::default()
            .with_initial_delay(Duration::from_millis(timers.pause_first.into()))
            .with_max_delay(Duration::from_millis(timers.pause_most.into()));
        let over = |pause: Duration| Some(now + u64::try_from(pause.as_millis()).unwrap_or(u64::MAX / 4));
        match next {
            // A function that may run once never runs again, whatever ended it.
            Next::Again | Next::Changed if conflicts.max_attempts() == 1 => None,
            Next::Again => {
                *attempts = Attempts { counted: attempts.counted + 1, ..Attempts::default() };
                (attempts.counted < conflicts.max_attempts()).then(|| conflicts.pause(attempts.counted, unit))
            }
            Next::Changed => {
                let shared = attempts.time.filter(|_| attempts.changed > 0);
                let deadline = shared.map_or(now + timers.select, |time| time.deadline);
                if deadline <= now {
                    return None;
                }
                let changed = attempts.changed + 1;
                let pause = growing.pause(changed, unit);
                let counted = attempts.counted;
                *attempts = Attempts { counted, changed, paused_until: over(pause), ..Attempts::until(deadline) };
                Some(pause)
            }
            Next::Uncounted => {
                // The connection may only have been idle for too long. A server that ends each session as it begins is
                // not to be stormed.
                let pause =
                    if attempts.unwritten == 0 { Duration::ZERO } else { growing.pause(attempts.unwritten, unit) };
                attempts.unwritten += 1;
                attempts.paused_until = over(pause);
                Some(pause)
            }
            Next::OnWritable => {
                (attempts.unwritten, attempts.paused_until) = (0, None);
                attempts.time = attempts.time.filter(|_| attempts.changed > 0);
                Some(Duration::ZERO)
            }
            Next::Settle | Next::Unknown | Next::Fail => None,
        }
    }
}
