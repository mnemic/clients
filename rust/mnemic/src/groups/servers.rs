// SPDX-License-Identifier: Apache-2.0

//! What is known of each server: its state, its addresses, its checks and reports, and the server list they tell.

use std::sync::Arc;

use mnemic_protocol::{ListedServer, ServerFlags, ServerReport, Uuid};

use super::rules::{Decision, Rules};
use crate::address::ServerAddress;

/// How many replaced starts of a server the client remembers. A connection seldom outlives one.
const REPLACED_STARTS: usize = 4;

/// Names a server for as long as the rules live. No two servers ever share one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct ServerKey(pub(super) u32);

/// What the client holds true of the servers together (`server-groups.md#states`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum State {
    /// No address has answered yet.
    #[default]
    Finding,
    /// One server, which the client works with as with any server alone.
    Single,
    /// A server told of the client's group.
    Following,
    /// The addresses are not those of one group, so every call fails.
    Split,
}

/// What a client holds true of one server (`server-groups.md#states`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum ServerState {
    /// Not asked yet.
    #[default]
    New,
    /// It answers, and gets work.
    Up,
    /// It failed a moment ago, and is asked again at once.
    Suspect,
    /// It does not answer, and is asked again ever more seldom, up to every 10 seconds.
    Down,
    /// It answers and is none the client can use: it refused the user or the password, its certificate is not trusted, or
    /// it tells of another server group or of none. It is asked again every 10 seconds.
    Refused,
}

/// What failed on a server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    /// A connection could not be opened.
    Opening,
    /// No Pong came in time.
    Ping,
    /// A connection ended in use, or read that its session is over.
    Ended,
    /// A watch ended while nothing was asked of it.
    WatchEnded,
    /// The server refused the user or the password.
    Credentials,
    /// The client does not trust the server's certificate.
    Certificate,
    /// The server told of another group, or of none.
    AnotherGroup,
    /// The server refused a `Connect` for good and not for its user, as for a database it does not have.
    ConnectRefused,
    /// The server refused a `Connect` for a reason that passes, as when its places are taken.
    ConnectBusy,
}

/// What a connection was opened for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Way {
    /// For calls, asking that the server serve the session itself.
    Pool,
    /// To check the server and then to watch it, by the number the check has.
    Watch(u64),
    /// For a call another server is to carry on.
    Through,
}

/// A connection, as the rules know it.
#[derive(Clone, Debug)]
pub(crate) struct Link {
    pub(crate) server: ServerKey,
    /// The address it was opened at.
    pub(crate) address: ServerAddress,
    pub(crate) way: Way,
}

/// An address a server is reached by.
#[derive(Clone, Debug)]
pub(super) struct Entry {
    pub(super) address: ServerAddress,
    /// Whether the application gave it, rather than a report.
    pub(super) given: bool,
    /// Whether a server of the client's group ever answered there.
    pub(super) answered_for_the_group: bool,
    /// Whether the last answer there told of another group or of none, and none was ever of the client's.
    pub(super) tells_of_another: bool,
}

impl Entry {
    pub(super) fn new(address: ServerAddress, given: bool) -> Self {
        Self { address, given, answered_for_the_group: false, tells_of_another: false }
    }
}

#[derive(Debug)]
pub(super) struct Server {
    pub(super) key: ServerKey,
    /// Its name in the group, once it is known.
    pub(super) id: Option<String>,
    /// The given addresses that led to it, in the order they were found, and then the one the list names. Never empty.
    pub(super) addresses: Vec<Entry>,
    /// The place of the address in use.
    pub(super) place: usize,
    /// The fingerprint the list names for it.
    pub(super) fingerprint: Option<[u8; 32]>,
    pub(super) state: ServerState,
    /// Whether it was `Up` since its idle connections closed, so that it may have some.
    pub(super) had_connections: bool,
    /// Its own newest report.
    pub(super) report: Option<Arc<ServerReport>>,
    /// The start that named it last.
    named_start: Option<[u8; 8]>,
    /// Its starts that told something and may run still, in the order they were heard of.
    starts: Vec<[u8; 8]>,
    /// Its last starts that a later one replaced. What one of them still tells is old.
    replaced: Vec<[u8; 8]>,
    /// The average round trip, in milliseconds.
    pub(super) round_trip: Option<f64>,
    pub(super) in_use: usize,
    pub(super) last_failure: Option<(Failure, u64)>,
    /// The number of the check that runs.
    pub(super) check: Option<u64>,
    /// The number of the watch that is open.
    pub(super) watch: Option<u64>,
    pub(super) check_began: Option<u64>,
    pub(super) check_due: Option<u64>,
    /// The wait after its last failed check, 0 before the first.
    pub(super) step: u64,
    /// When its watch sends the next Ping.
    pub(super) ping_due: Option<u64>,
    /// The place of its newest report among all.
    pub(super) report_order: u64,
    /// The place of the report that first claimed the writes of its epoch.
    pub(super) claim_order: u64,
    /// Whether it was asked to carry calls on.
    pub(super) carries: bool,
}

impl Server {
    pub(super) fn new(key: ServerKey, id: Option<String>) -> Self {
        Self {
            key,
            id,
            addresses: Vec::new(),
            place: 0,
            fingerprint: None,
            state: ServerState::New,
            had_connections: false,
            report: None,
            named_start: None,
            starts: Vec::new(),
            replaced: Vec::new(),
            round_trip: None,
            in_use: 0,
            last_failure: None,
            check: None,
            watch: None,
            check_began: None,
            check_due: None,
            step: 0,
            ping_due: None,
            report_order: 0,
            claim_order: 0,
            carries: false,
        }
    }

    /// The address a connection to it is opened at now.
    pub(super) fn address(&self) -> &ServerAddress {
        &self.addresses[self.place].address
    }

    pub(super) fn entry(&self, address: &ServerAddress) -> Option<&Entry> {
        self.addresses.iter().find(|entry| entry.address.same(address))
    }

    pub(super) fn entry_mut(&mut self, address: &ServerAddress) -> Option<&mut Entry> {
        self.addresses.iter_mut().find(|entry| entry.address.same(address))
    }

    pub(super) fn set_up(&mut self) {
        self.state = ServerState::Up;
        self.had_connections = true;
    }

    /// Whether it says that it takes writes, in this epoch.
    pub(super) fn claims(&self, epoch: i64) -> bool {
        self.state == ServerState::Up
            && self.report.as_ref().is_some_and(|r| r.flags.contains(ServerFlags::TAKES_WRITES) && r.epoch == epoch)
    }

    /// Lets go of the check or the watch `way` names, which is over.
    pub(super) fn drop_link(&mut self, way: Way) {
        let Way::Watch(number) = way else {
            return;
        };
        self.check = self.check.filter(|check| *check != number);
        if self.watch == Some(number) {
            (self.watch, self.ping_due) = (None, None);
        }
    }

    /// Whether it has neither a watch nor a check that runs or is to come.
    pub(super) fn is_unwatched(&self) -> bool {
        self.check.is_none() && self.check_due.is_none() && self.watch.is_none()
    }

    /// Keeps the addresses `keep` says yes to, and the one in use when it is among them.
    fn retain_addresses(&mut self, keep: impl Fn(&Entry) -> bool) {
        let in_use = self.address().clone();
        self.addresses.retain(keep);
        self.place = self.addresses.iter().position(|entry| entry.address.same(&in_use)).unwrap_or(0);
    }

    /// Has it reached by a given address too, ahead of the one its group tells.
    fn give(&mut self, entry: Entry) {
        self.addresses.retain(|known| !known.address.same(&entry.address));
        let given = self.addresses.iter().filter(|known| known.given).count();
        self.addresses.insert(given, entry);
        self.place = 0;
    }

    /// Whether the report is newer than its last one: a higher number of the same start, or any of another start that
    /// was not replaced.
    pub(super) fn is_news(&self, report: &ServerReport) -> bool {
        self.report.as_ref().is_none_or(|last| {
            !self.replaced.contains(&report.instance)
                && (last.instance != report.instance || report.number > last.number)
        })
    }

    fn keep(&mut self, report: &Arc<ServerReport>, order: u64) {
        let claims = |r: &ServerReport| r.flags.contains(ServerFlags::TAKES_WRITES).then_some(r.epoch);
        let before = self.report.as_deref().and_then(claims);
        if let Some(epoch) = claims(report)
            && before != Some(epoch)
        {
            self.claim_order = order;
        }
        self.report_order = order;
        self.report = Some(Arc::clone(report));
        let place = self.starts.iter().position(|start| *start == report.instance).unwrap_or_else(|| {
            self.starts.push(report.instance);
            self.starts.len() - 1
        });
        if report.own.is_none() {
            // It may be another server's start, so it replaces none of this one's.
            if self.starts.len() > REPLACED_STARTS {
                self.starts.remove(0);
            }
            return;
        }
        self.named_start = Some(report.instance);
        // One first heard of after this one may run already, though it named nobody yet.
        self.replaced.extend(self.starts.drain(..place));
        let old = self.replaced.len().saturating_sub(REPLACED_STARTS);
        self.replaced.drain(..old);
    }
}

/// What an application is shown of a server: a copy, which changes no more.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ServerView {
    pub(crate) key: ServerKey,
    pub(crate) id: Option<String>,
    pub(crate) address: ServerAddress,
    pub(crate) state: ServerState,
    pub(crate) takes_writes: bool,
    pub(crate) epoch: Option<i64>,
    pub(crate) staleness_ms: Option<u32>,
    pub(crate) reason: String,
    pub(crate) round_trip: Option<f64>,
    pub(crate) last_failure: Option<(Failure, u64)>,
}

/// What an application is shown of all of them, in the order the client learned of them.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct View {
    pub(crate) state: State,
    pub(crate) group: Option<Uuid>,
    pub(crate) servers: Vec<ServerView>,
}

impl View {
    /// Whether both tell an application the same. A round trip and a failure that changed no state are no news, or a
    /// healthy group would tell of a change with every Ping.
    pub(super) fn tells_the_same_as(&self, other: &Self) -> bool {
        let told = |view: &Self| {
            let mut view = view.clone();
            for server in &mut view.servers {
                (server.round_trip, server.last_failure) = (None, None);
            }
            view
        };
        told(self) == told(other)
    }
}

/// This part, a number from 0.5 to 1, of a step in milliseconds.
#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss)]
pub(super) fn part_of(step: u64, part: f64) -> u64 {
    (step as f64 * part) as u64
}

impl Rules {
    pub(super) fn at(&self, key: ServerKey) -> Option<usize> {
        self.servers.iter().position(|server| server.key == key)
    }

    pub(super) fn with_id(&self, id: &str) -> Option<usize> {
        self.servers.iter().position(|server| server.id.as_deref() == Some(id))
    }

    /// What the list says of the server, by its id.
    fn listed(&self, i: usize) -> Option<&ListedServer> {
        let id = self.servers[i].id.as_deref()?;
        self.list.iter().find(|member| member.id == id)
    }

    pub(super) fn is_listed(&self, i: usize) -> bool {
        self.listed(i).is_some()
    }

    /// The fingerprint the list names for the server, which a client that trusts by fingerprint trusts for it too.
    pub(crate) fn told_fingerprint(&self, key: ServerKey) -> Option<[u8; 32]> {
        self.at(key).filter(|_| self.options.trusts_fingerprints).and_then(|i| self.servers[i].fingerprint)
    }

    /// What an application is shown now.
    pub(crate) fn view(&self) -> View {
        let shown = |server: &Server| ServerView {
            key: server.key,
            id: server.id.clone(),
            address: server.address().clone(),
            state: server.state,
            takes_writes: self.writable == Some(server.key),
            epoch: server.report.as_ref().map(|report| report.epoch),
            staleness_ms: server.report.as_ref().and_then(|report| report.staleness_ms),
            reason: server.report.as_ref().map(|report| report.reason.clone()).unwrap_or_default(),
            round_trip: server.round_trip,
            last_failure: server.last_failure,
        };
        View { state: self.state(), group: self.group, servers: self.servers.iter().map(shown).collect() }
    }

    fn new_server(&mut self, id: Option<String>) -> usize {
        self.servers.push(Server::new(ServerKey(self.next_server), id));
        self.next_server += 1;
        self.servers.len() - 1
    }

    /// Has the server checked now, or as soon as the gap since its last check began is over.
    pub(super) fn check_soon(&mut self, i: usize) {
        if self.servers[i].check.is_none() && self.servers[i].check_due.is_none_or(|due| due > self.now) {
            self.check_at(i, self.now);
        }
    }

    fn check_at(&mut self, i: usize, due: u64) {
        let gap = self.options.timers.check_gap;
        let server = &mut self.servers[i];
        server.check_due = Some(server.check_began.map_or(due, |began| due.max(began + gap)));
    }

    /// Sends a Ping on the watch, and the next one after a heartbeat.
    pub(super) fn ping(&mut self, i: usize) {
        let server = &mut self.servers[i];
        if let Some(watch) = server.watch {
            server.ping_due = Some(self.now + self.options.timers.heartbeat);
            self.decisions.push(Decision::Ping { server: server.key, watch });
        }
    }

    /// Closes the server's watch and gives up the check that runs.
    pub(super) fn let_go(&mut self, i: usize) {
        let server = &mut self.servers[i];
        server.ping_due = None;
        for watch in [server.check.take(), server.watch.take()].into_iter().flatten() {
            self.decisions.push(Decision::Unwatch { watch });
        }
    }

    /// Takes in the report of the client's group that a server gave on `link`. Returns the server the connection belongs
    /// to, when it is of use.
    pub(super) fn told(
        &mut self,
        link: &Link,
        report: &Arc<ServerReport>,
        checked: bool,
        watched: bool,
    ) -> Option<ServerKey> {
        self.group = Some(report.group);
        let expected = self.at(link.server)?;
        if self.options.direct {
            let server = &mut self.servers[expected];
            server.set_up();
            if server.is_news(report) {
                self.reports += 1;
                server.keep(report, self.reports);
                self.highest_epoch = report.epoch;
            }
            return Some(link.server);
        }
        if checked {
            self.servers[expected].check = None;
        }
        let Some(owner) = self.identify(expected, &link.address, report) else {
            // The list names this address for one server and another answered there, so the one it names was not reached.
            self.servers[expected].drop_link(link.way);
            if checked {
                self.servers[expected].last_failure = Some((Failure::Opening, self.now));
                self.could_not_reach(expected, &link.address, 1.0);
            } else if self.servers[expected].entry(&link.address).is_some() {
                self.suspect(expected);
            }
            return None;
        };
        let key = self.servers[owner].key;
        if (checked || watched)
            && key != link.server
            && let Some(before) = self.at(link.server)
        {
            // Whoever holds the watch closes it, and each of the two servers gets its own. A check told nothing of the
            // server it was for, so that one is asked again, also when it has a watch from before.
            self.servers[before].drop_link(link.way);
            self.check_soon(before);
        }
        self.following = true;
        let server = &mut self.servers[owner];
        if let Some(place) = server.addresses.iter().position(|entry| entry.address.same(&link.address)) {
            server.place = place;
            server.addresses[place].answered_for_the_group = true;
        }
        let news = server.is_news(report);
        if news {
            self.reports += 1;
            server.keep(report, self.reports);
        }
        if news || checked {
            self.accept(key, news);
        }
        self.ask_the_one_before(key);
        let owner = self.at(key)?;
        let server = &mut self.servers[owner];
        for entry in &mut server.addresses {
            entry.tells_of_another = false;
        }
        if let (true, Way::Watch(watch)) = (checked, link.way) {
            server.set_up();
            server.step = 0;
            server.check_due = None;
            if let Some(other) = server.check.take() {
                self.decisions.push(Decision::Unwatch { watch: other });
            }
            if server.watch.is_some() {
                return None;
            }
            server.watch = Some(watch);
            self.ping(owner);
        } else if watched && key != link.server {
            return None;
        } else if news && server.state != ServerState::Refused {
            if server.state != ServerState::Up {
                server.step = 0;
            }
            server.set_up();
        }
        Some(key)
    }

    /// The server that answered at `address`, where the one at `expected` was, by what its report says of itself; `None`
    /// when only the list names the address for that one and another server answered. A given address belongs from then on
    /// to the server that answered, though the connection was opened for another
    /// (`server-groups.md#which-server-answered`).
    fn identify(&mut self, expected: usize, address: &ServerAddress, report: &ServerReport) -> Option<usize> {
        let own = report.own_server().map(|server| server.id.as_str());
        let holder = self.servers.iter().position(|s| s.entry(address).is_some_and(|entry| entry.given));
        let same = match (self.servers[expected].id.as_deref(), own) {
            (None, None) => true,
            (Some(id), Some(own)) => id == own,
            (Some(_), None) => !self.would_name_itself(expected, report),
            (None, Some(_)) => false,
        };
        let owner = if same {
            expected
        } else if let (None, Some(own), None) = (&self.servers[expected].id, own, own.and_then(|own| self.with_id(own)))
        {
            self.servers[expected].id = Some(own.to_owned());
            expected
        } else if holder.is_none() || self.servers[expected].entry(address).is_some_and(|entry| !entry.given) {
            return None;
        } else {
            own.and_then(|own| self.with_id(own)).unwrap_or_else(|| self.new_server(own.map(str::to_owned)))
        };
        let Some(holder) = holder.filter(|holder| *holder != owner) else {
            return Some(owner);
        };
        let key = self.servers[owner].key;
        self.move_address(address, holder, owner);
        self.at(key)
    }

    /// Whether the server, which has an id, would name itself in this report, which names nobody: a list names it, and the
    /// report is not of the start that named it last. The last report taken for it may be another server's, from a time
    /// when no list named it.
    fn would_name_itself(&self, i: usize, report: &ServerReport) -> bool {
        let server = &self.servers[i];
        let named = |id: &str| report.servers.iter().any(|member| member.id == id);
        server.named_start != Some(report.instance) && (self.is_listed(i) || server.id.as_deref().is_some_and(named))
    }

    /// Has the given address lead to `owner`, which answered there, and to `holder` no more.
    fn move_address(&mut self, address: &ServerAddress, holder: usize, owner: usize) {
        let Some(entry) = self.servers[holder].entry(address).cloned() else {
            return;
        };
        self.servers[owner].give(entry);
        if self.servers[holder].addresses.len() > 1 {
            self.servers[holder].retain_addresses(|known| !known.address.same(address));
        } else if let Some(member) = self.listed(holder) {
            let told = ServerAddress::new(member.host.clone(), member.port);
            self.servers[holder].addresses = vec![Entry::new(told, false)];
            // Whoever answers there now, it is not this one, which nobody reaches until it names itself again.
            self.suspect(holder);
        } else {
            self.forget(holder);
        }
    }

    /// Takes what a server told into what is known of the group, `news` when it told it just now. An old report counts
    /// again when a check brings it, since the epoch and the list may have started again.
    fn accept(&mut self, key: ServerKey, news: bool) {
        let Some(report) = self.at(key).and_then(|i| self.servers[i].report.clone()) else {
            return;
        };
        self.highest_epoch = self.highest_epoch.max(report.epoch);
        if self.revision.is_none_or(|revision| report.revision > revision) {
            self.take_list(&report);
        }
        if news
            && report.epoch == self.highest_epoch
            && let Some(named) = report.writable_server().and_then(|server| self.with_id(&server.id))
            && self.servers[named].state == ServerState::Down
        {
            self.servers[named].step = 0;
            self.check_soon(named);
        }
    }

    /// The server that the newest report of the highest epoch names as taking writes.
    pub(super) fn named(&self) -> Option<usize> {
        let of_highest =
            self.servers.iter().filter(|s| s.report.as_ref().is_some_and(|r| r.epoch == self.highest_epoch));
        let newest = of_highest.max_by_key(|s| s.report_order)?.report.as_ref()?;
        self.with_id(&newest.writable_server()?.id)
    }

    /// When `teller` names another server as taking writes, in a higher epoch than the one that took them before did, asks
    /// that one whether it still answers. It may have frozen or been cut off, and what is under way there would otherwise
    /// wait for the next Ping of its watch. One that said so itself has just answered.
    fn ask_the_one_before(&mut self, teller: ServerKey) {
        let Some((before, epoch)) = self.took_writes else {
            return;
        };
        if self.highest_epoch <= epoch || self.named().is_none_or(|named| self.servers[named].key == before) {
            return;
        }
        self.took_writes = None;
        // The next list may name it no more, and its connections are there still.
        let known = self.at(before).map(|i| (self.servers[i].state, self.servers[i].watch));
        let (state, watch) = known.unwrap_or((ServerState::Up, None));
        if teller != before && matches!(state, ServerState::Up | ServerState::Suspect) {
            self.decisions.push(Decision::ProbeShort { server: before, watch });
        }
    }

    /// A server answered on `link` and is not of the client's group.
    pub(super) fn told_of_another(&mut self, link: &Link) {
        let Some(i) = self.at(link.server) else {
            return;
        };
        self.servers[i].last_failure = Some((Failure::AnotherGroup, self.now));
        if self.options.direct {
            self.refuse_all();
            return;
        }
        self.servers[i].drop_link(link.way);
        // Though the list names it too: which group the client follows depends on who answered first, and the outcome
        // must not.
        if let Some(entry) = self.servers[i].entry_mut(&link.address)
            && entry.given
            && !entry.answered_for_the_group
        {
            entry.tells_of_another = true;
        }
        self.cannot_use(i, &link.address);
    }

    /// A server that worked failed: it gets no new work, and is checked at once.
    pub(super) fn suspect(&mut self, i: usize) {
        if self.servers[i].state != ServerState::Up {
            return;
        }
        self.servers[i].state = ServerState::Suspect;
        if let Some(watch) = self.servers[i].watch.take() {
            self.decisions.push(Decision::Unwatch { watch });
        }
        self.servers[i].ping_due = None;
        self.decisions.push(Decision::Probe { server: self.servers[i].key });
        self.check_soon(i);
    }

    /// The server's check, which runs no more, could not reach it. `part` is the drawn part of the step it waits.
    pub(super) fn could_not_reach(&mut self, i: usize, address: &ServerAddress, part: f64) {
        self.turn_from(i, address);
        if self.servers[i].state == ServerState::Up {
            self.suspect(i);
            return;
        }
        let goes_on = self.servers[i].state == ServerState::Down && self.servers[i].step > 0;
        self.stop_using(i, ServerState::Down);
        self.wait_a_step(i, goes_on, part);
    }

    /// The server had no place for its check, which runs no more. One that is up goes on working, and has its watch after
    /// the waits of one that is down.
    pub(super) fn no_place_for_a_check(&mut self, i: usize, address: &ServerAddress, part: f64) {
        if self.servers[i].state != ServerState::Up {
            self.could_not_reach(i, address, part);
            return;
        }
        let step = self.servers[i].step;
        self.wait_a_step(i, step > 0, part);
    }

    /// Has the server checked after the next step, which doubles while it `goes_on`, or after the first one.
    fn wait_a_step(&mut self, i: usize, goes_on: bool, part: f64) {
        let timers = self.options.timers;
        let step = if goes_on { (self.servers[i].step * 2).min(timers.down_most) } else { timers.down_first };
        self.servers[i].step = step;
        self.check_at(i, self.now + part_of(step, part));
    }

    /// The server answered and is none the client can use. It is asked again after a longer while.
    pub(super) fn cannot_use(&mut self, i: usize, address: &ServerAddress) {
        self.turn_from(i, address);
        let refused = self.servers[i].state == ServerState::Refused;
        self.stop_using(i, ServerState::Refused);
        self.servers[i].step = 0;
        // What a connection opened earlier still brings does not put the next check off.
        if !refused || self.servers[i].check_due.is_none() {
            self.servers[i].check_due = Some(self.now + self.options.timers.refused);
        }
    }

    fn stop_using(&mut self, i: usize, state: ServerState) {
        self.close_idle(i);
        self.let_go(i);
        let server = &mut self.servers[i];
        server.state = state;
        server.had_connections = false;
        server.round_trip = None;
    }

    fn close_idle(&mut self, i: usize) {
        if self.servers[i].had_connections {
            self.decisions.push(Decision::Close { server: self.servers[i].key });
        }
    }

    /// Has the server asked next at the address after the one that failed, when that one is in use.
    fn turn_from(&mut self, i: usize, failed: &ServerAddress) {
        let server = &mut self.servers[i];
        if server.address().same(failed) {
            server.place = (server.place + 1) % server.addresses.len();
        }
    }

    /// Follows the server list of a report: checks who is new in it, and forgets who is gone from it.
    pub(super) fn take_list(&mut self, report: &ServerReport) {
        let mut gone: Vec<ServerKey> =
            (0..self.servers.len()).filter(|i| self.is_listed(*i)).map(|i| self.servers[i].key).collect();
        self.revision = Some(report.revision);
        self.list.clone_from(&report.servers);
        for member in &report.servers {
            let address = ServerAddress::new(member.host.clone(), member.port);
            let unnamed =
                self.servers.iter().position(|s| s.id.is_none() && s.entry(&address).is_some_and(|entry| entry.given));
            let i = match (self.with_id(&member.id), unnamed) {
                (Some(known), Some(unnamed)) => self.merge(known, unnamed),
                (Some(known), None) => known,
                (None, Some(unnamed)) => {
                    self.servers[unnamed].id = Some(member.id.clone());
                    unnamed
                }
                (None, None) => self.new_server(Some(member.id.clone())),
            };
            self.servers[i].fingerprint = member.fingerprint;
            self.tell_address(i, address);
            // Taken for it while no list named it, what answered last may be another server.
            if self.servers[i].report.as_ref().is_some_and(|report| report.own.is_none()) {
                self.check_soon(i);
            }
        }
        gone.retain(|key| self.at(*key).is_some_and(|i| !self.is_listed(i)));
        for key in gone {
            let Some(i) = self.at(key) else {
                continue;
            };
            self.servers[i].fingerprint = None;
            if self.servers[i].addresses.iter().any(|entry| entry.given) {
                self.servers[i].retain_addresses(|entry| entry.given);
                self.close_idle(i);
            } else {
                self.forget(i);
            }
        }
    }

    /// The list names the given address of `unnamed`, where nobody named itself, for a server known by another one.
    /// Returns that server's place.
    fn merge(&mut self, known: usize, unnamed: usize) -> usize {
        let key = self.servers[known].key;
        let in_use = self.servers[known].address().clone();
        let entries = std::mem::take(&mut self.servers[unnamed].addresses);
        for mut entry in entries {
            // What another group told there splits nothing while the server is reached at another address.
            entry.tells_of_another &= self.servers[known].state != ServerState::Up;
            self.servers[known].give(entry);
        }
        self.forget(unnamed);
        let known = if unnamed < known { known - 1 } else { known };
        debug_assert_eq!(self.servers[known].key, key);
        let server = &mut self.servers[known];
        if server.state == ServerState::Up {
            server.place = server.addresses.iter().position(|entry| entry.address.same(&in_use)).unwrap_or(0);
        } else {
            server.step = 0;
            self.check_soon(known);
        }
        known
    }

    /// The list names `address` for the server, in place of the one it named before.
    fn tell_address(&mut self, i: usize, address: ServerAddress) {
        let server = &mut self.servers[i];
        if server.entry(&address).is_some() {
            server.retain_addresses(|entry| entry.given || entry.address.same(&address));
            return;
        }
        let known = server.addresses.len();
        server.addresses.retain(|entry| entry.given);
        let moved = server.addresses.len() < known;
        server.addresses.push(Entry::new(address, false));
        if moved {
            server.place = 0;
            if server.state != ServerState::Up {
                server.step = 0;
                self.check_soon(i);
            }
        }
    }

    fn forget(&mut self, i: usize) {
        self.let_go(i);
        let server = self.servers.remove(i);
        if !matches!(server.state, ServerState::Up | ServerState::Suspect) {
            // It did not answer before the next one took over, so nobody asks it then.
            self.took_writes = self.took_writes.filter(|(key, _)| *key != server.key);
        }
        self.decisions.push(Decision::Forget { server: server.key });
    }
}
