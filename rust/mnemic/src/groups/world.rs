// SPDX-License-Identifier: Apache-2.0

//! Random worlds of servers that start, stop, move, take over and are set up again, while connections outlive them and
//! old reports are read late. After every event the rules hold what must hold at any time, and when the world comes to
//! rest they find what is true of it.
//!
//! `MNEMIC_GROUP_WORLDS` sets how many worlds run, 400 steps each, and `MNEMIC_GROUP_SEED` the seed of the first.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use mnemic_protocol::{ListedServer, ServerFlags, ServerReport};

use super::choosing::Answer;
use super::sent_again::Next;
use super::traces::group;
use super::{
    Ask, Attempts, CallKey, Decision, Failure, Left, Link, Options, Rules, ServerKey, ServerState, State, Timers, Way,
};
use crate::address::{Reads, ServerAddress};
use crate::transaction::RetryPolicy;

const STEPS: usize = 400;

/// Small and repeatable: the same seed gives the same world.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % u64::try_from(n.max(1)).unwrap()).unwrap()
    }

    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }

    fn unit(&mut self) -> f64 {
        f64::from(u32::try_from(self.next() >> 32).unwrap()) / f64::from(u32::MAX) * 0.999_999
    }
}

/// What a server knows of its group.
#[derive(Clone)]
struct Knows {
    epoch: i64,
    writer: usize,
    list: Vec<ListedServer>,
    /// No two lists of the world share one, and those of a group set up again are lower.
    revision: u16,
}

/// A server of the world.
struct Sim {
    group: i64,
    instance: u8,
    number: i64,
    runs: bool,
    /// Whether it still claims writes it lost, as one that was cut off does.
    knows: Knows,
}

/// A connection the client has, or gave up while its answer was on the way.
struct Conn {
    link: Link,
    to: usize,
    unread: VecDeque<Arc<ServerReport>>,
    read: Option<Arc<ServerReport>>,
    /// Whether its server stopped, so that it ends once everything is read.
    ends: bool,
}

struct World {
    random: Random,
    now: u64,
    rules: Rules,
    given: Vec<ServerAddress>,
    sims: Vec<Sim>,
    truth: Knows,
    /// Which server answers at an address.
    network: BTreeMap<String, usize>,
    checks: BTreeMap<u64, Link>,
    /// Checks the client gave up, whose answers come all the same.
    given_up: Vec<(u64, Link)>,
    watches: BTreeMap<u64, Conn>,
    pool: Vec<Conn>,
    calls: BTreeMap<CallKey, (Answer, u64)>,
    /// The servers the work of a call failed on, and until when none of them is asked.
    paused: BTreeMap<CallKey, (Vec<ServerKey>, u64)>,
    left: Option<Left>,
    /// The servers asked for a sign of life within the short time, with the epoch of the takeover and when the group started
    /// again last, from where the epochs may come a second time.
    asked_shortly: HashSet<(ServerKey, i64, Option<u64>)>,
    last_call: CallKey,
    began: HashMap<ServerKey, u64>,
    checks_begun: usize,
    changes: usize,
    /// The check answered last, which the rules may end as well when its answer made them forget the server.
    answered: Option<u64>,
}

fn name(i: usize) -> String {
    char::from(b'a' + u8::try_from(i).unwrap()).to_string()
}

fn at(host: &str) -> ServerAddress {
    ServerAddress::new(host, 5150)
}

fn member(i: usize, host: &str) -> ListedServer {
    ListedServer { id: name(i), host: host.to_owned(), port: 5150, fingerprint: None }
}

impl World {
    fn new(seed: u64) -> Self {
        let mut random = Random(seed | 1);
        for _ in 0..8 {
            random.next();
        }
        let n = 1 + random.below(4);
        let list = (0..n).map(|i| member(i, &format!("{}.test", name(i)))).collect();
        let truth = Knows { epoch: 1, writer: 0, list, revision: 0xF000 };
        let mut network = BTreeMap::new();
        let mut sims = Vec::new();
        // The last two are of another group, and are met only after the client has its own.
        for i in 0..n + 3 {
            let of = if i < n + 1 { 1 } else { 2 };
            sims.push(Sim { group: of, instance: 1, number: 0, runs: !random.one_in(5), knows: truth.clone() });
            network.insert(format!("{}.test", name(i)), i);
        }
        let mut given: Vec<ServerAddress> = Vec::new();
        for i in 0..=random.below(3) {
            // A given address is a server's own, or a forwarded one that leads to one.
            let to = random.below(n);
            let host = if random.one_in(2) { format!("{}.test", name(to)) } else { format!("f{i}.test") };
            network.insert(host.clone(), to);
            if !given.iter().any(|known| known.host() == host) {
                given.push(at(&host));
            }
        }
        let options = Options {
            given: given.clone(),
            direct: false,
            group: random.one_in(4).then(|| group(1)),
            own_writes: true,
            trusts_fingerprints: false,
            timers: Timers::default(),
        };
        Self {
            random,
            now: 1_000,
            rules: Rules::new(options),
            given,
            sims,
            truth,
            network,
            checks: BTreeMap::new(),
            given_up: Vec::new(),
            watches: BTreeMap::new(),
            pool: Vec::new(),
            calls: BTreeMap::new(),
            paused: BTreeMap::new(),
            left: None,
            asked_shortly: HashSet::new(),
            last_call: 0,
            began: HashMap::new(),
            checks_begun: 0,
            changes: 0,
            answered: None,
        }
    }

    /// The server's next report, by what it knows.
    fn report(&mut self, i: usize) -> Arc<ServerReport> {
        let sim = &mut self.sims[i];
        sim.number += 1;
        let own = sim.knows.list.iter().position(|member| member.id == name(i));
        let writable = sim.knows.list.iter().position(|member| member.id == name(sim.knows.writer));
        let flags = match own {
            None => ServerFlags::NONE,
            Some(_) if own == writable => ServerFlags::TAKES_WRITES.with(ServerFlags::SERVES_CURRENT_READS),
            Some(_) => ServerFlags::SERVES_CURRENT_READS.with(ServerFlags::SERVES_STALE_READS),
        };
        let mut revision = [0; 16];
        revision[14..].copy_from_slice(&sim.knows.revision.to_be_bytes());
        let mut instance = [0; 8];
        (instance[0], instance[7]) = (u8::try_from(i).unwrap() + 1, sim.instance);
        Arc::new(ServerReport {
            group: group(sim.group),
            instance,
            number: sim.number,
            epoch: sim.knows.epoch,
            revision,
            flags,
            staleness_ms: Some(0),
            reason: String::new(),
            own,
            writable,
            servers: sim.knows.list.clone(),
        })
    }

    fn reached(&self, address: &ServerAddress) -> Option<usize> {
        let i = *self.network.get(address.host())?;
        // Which group the client follows depends on who answers first, so another one is met only later.
        let met = self.sims[i].group == 1 || self.rules.group().is_some();
        (self.sims[i].runs && met).then_some(i)
    }

    /// Carries out what was decided, as a pool does.
    fn carry_out(&mut self) {
        for decision in self.rules.take() {
            match decision {
                Decision::Check { server, address, watch } => {
                    if let Some(began) = self.began.insert(server, self.rules.now) {
                        assert!(self.rules.now >= began + 500, "two checks of {server:?} within the gap");
                    }
                    self.checks_begun += 1;
                    let link = Link { server, address, way: Way::Watch(watch) };
                    assert!(self.checks.insert(watch, link).is_none(), "the number {watch} was used twice");
                }
                Decision::Unwatch { watch } => {
                    let check = self.checks.remove(&watch);
                    let known = check.is_some() || self.watches.remove(&watch).is_some();
                    assert!(known || self.answered.take() == Some(watch), "{watch} is no watch");
                    self.given_up.extend(check.map(|link| (watch, link)));
                }
                Decision::Ping { watch, .. } => {
                    assert!(self.watches.contains_key(&watch), "a Ping on {watch}, which is not open");
                }
                Decision::Answer { call, answer } => {
                    if let Answer::Server { server, .. } = &answer
                        && let Some((failed_on, until)) = self.paused.get(&call)
                    {
                        let early = *until > self.rules.now && failed_on.contains(server) && !self.rules.alone();
                        assert!(!early, "a call got {server:?}, on which its work failed, before its pause is over");
                    }
                    if let Some(known) = self.calls.get_mut(&call) {
                        known.0 = answer.clone();
                    }
                    if matches!(answer, Answer::Refused(_)) {
                        self.calls.remove(&call);
                    }
                }
                Decision::Changed => self.changes += 1,
                Decision::ProbeShort { server, watch } => {
                    assert_ne!(self.rules.writable, Some(server), "the server that took over is asked");
                    let takeover = (server, self.rules.highest_epoch, self.rules.forgot_at);
                    assert!(self.asked_shortly.insert(takeover), "a server is asked twice");
                    let of = watch.and_then(|watch| self.watches.get(&watch)).map(|conn| conn.link.server);
                    assert!(of.is_none_or(|of| of == server), "the watch of another server is asked");
                }
                // Its connections still hold reports nobody read.
                Decision::Forget { .. }
                | Decision::Close { .. }
                | Decision::CloseThrough { .. }
                | Decision::Probe { .. } => {}
            }
        }
    }

    /// The answer to a check: its Connect-Ok, or that nothing answers.
    fn answer_check(&mut self, watch: u64, link: &Link) {
        self.checks.remove(&watch);
        self.answered = Some(watch);
        let part = 0.5 + self.random.unit() / 2.0;
        let Some(to) = self.reached(&link.address) else {
            self.rules.failed(self.now, link, Failure::Opening, part, None);
            self.carry_out();
            return;
        };
        if self.random.one_in(40) {
            self.rules.failed(self.now, link, Failure::Credentials, part, None);
            self.carry_out();
            return;
        }
        if self.random.one_in(20) {
            self.refused_for_now(link, part, None);
            return;
        }
        let report = self.report(to);
        // The watch is known before anything decided by its answer is carried out.
        if let Some(server) = self.rules.reported(self.now, link, Some(&report)) {
            let link = Link { server, ..link.clone() };
            let conn = Conn { link, to, unread: VecDeque::new(), read: Some(report), ends: false };
            self.watches.insert(watch, conn);
        }
        self.carry_out();
    }

    /// A server has no place for a connection, which stops nobody from using it.
    fn refused_for_now(&mut self, link: &Link, part: f64, call: Option<CallKey>) {
        let up = |rules: &Rules| rules.servers.iter().any(|s| s.key == link.server && s.state == ServerState::Up);
        let (before, alone) = (up(&self.rules), self.rules.alone());
        self.rules.failed(self.now, link, Failure::ConnectBusy, part, call);
        assert_eq!(up(&self.rules), before, "a server without a place is as good as before");
        self.carry_out();
        if let Some(call) = call.filter(|call| !alone && self.calls.contains_key(call)) {
            let (answer, _) = &self.calls[&call];
            let again = matches!(answer, Answer::Server { server, through: false, .. } if *server == link.server);
            assert!(!again || link.way == Way::Through, "it is asked again without a pause");
        }
    }

    /// An answer to a check the client gave up changes nothing.
    fn answer_given_up(&mut self) {
        if self.given_up.is_empty() {
            return;
        }
        let i = self.random.below(self.given_up.len());
        let (_, link) = self.given_up.swap_remove(i);
        self.rules.act(self.now);
        self.carry_out();
        let before = self.rules.view();
        if let Some(to) = self.reached(&link.address) {
            let report = self.report(to);
            assert_eq!(self.rules.reported(self.now, &link, Some(&report)), None);
        } else {
            self.rules.failed(self.now, &link, Failure::Opening, 1.0, None);
        }
        assert_eq!(self.rules.view(), before, "a check given up changed something");
        assert_eq!(self.rules.take(), []);
    }

    /// Whoever runs tells every connection it has, which reads it now or later.
    fn push(&mut self, i: usize) {
        let report = self.report(i);
        for conn in self.watches.values_mut().chain(&mut self.pool).filter(|conn| conn.to == i && !conn.ends) {
            conn.unread.push_back(Arc::clone(&report));
        }
    }

    /// Reads the next report of a connection, or its end.
    fn read(&mut self, watch: Option<u64>, i: usize) {
        let conn = match watch {
            Some(watch) => self.watches.get_mut(&watch).expect("a watch"),
            None => &mut self.pool[i],
        };
        let link = conn.link.clone();
        let Some(report) = conn.unread.pop_front() else {
            if conn.ends {
                match watch {
                    Some(watch) => drop(self.watches.remove(&watch)),
                    None => drop(self.pool.swap_remove(i)),
                }
                let by = match watch {
                    Some(_) if self.random.one_in(2) => Failure::WatchEnded,
                    _ => Failure::Ended,
                };
                self.rules.failed(self.now, &link, by, 1.0, None);
                self.carry_out();
            }
            return;
        };
        // The core passes over one that is not newer than the last on the same connection.
        if conn.read.as_ref().is_some_and(|read| read.instance == report.instance && read.number >= report.number) {
            return;
        }
        conn.read = Some(Arc::clone(&report));
        let kept = self.rules.reported(self.now, &link, Some(&report));
        match (watch, kept) {
            (Some(watch), Some(server)) => {
                self.watches.get_mut(&watch).expect("a watch").link.server = server;
            }
            (Some(watch), None) => {
                // The rules may say so too, when the report made them forget the server.
                self.carry_out();
                self.watches.remove(&watch);
            }
            (None, Some(server)) => self.pool[i].link.server = server,
            (None, None) => drop(self.pool.swap_remove(i)),
        }
        self.carry_out();
    }

    fn ask(&mut self) -> Ask {
        let reads = [Reads::Writable, Reads::PreferWritable, Reads::ReadOnly, Reads::PreferReadOnly, Reads::Nearest];
        let known: Vec<ServerKey> = self.rules.view().servers.iter().map(|s| s.key).collect();
        let left = self.left.take().filter(|_| self.random.one_in(2));
        let mut failed_on = left.as_ref().map(|left| left.failed_on.clone()).unwrap_or_default();
        if self.random.one_in(4) {
            failed_on.push(known[self.random.below(known.len())]);
        }
        Ask {
            reads: reads[self.random.below(reads.len())],
            staleness: self.random.one_in(2).then_some(5_000),
            database: "shop".to_owned(),
            failed_on,
            draw: (self.random.unit(), self.random.unit()),
            attempts: left.map(|left| self.after_an_attempt(left.attempts)).unwrap_or_default(),
            ..Ask::default()
        }
    }

    /// The attempt that had its connection ended somehow, and the call goes on, or anew when nothing is sent again.
    fn after_an_attempt(&mut self, mut attempts: Attempts) -> Attempts {
        let next = [Next::Again, Next::Changed, Next::Changed, Next::Uncounted, Next::OnWritable][self.random.below(5)];
        let unit = self.random.unit();
        if let Some(pause) = self.rules.ended(self.now, &mut attempts, next, unit, RetryPolicy::default()) {
            assert!(pause <= Duration::from_secs(1), "a pause of {pause:?}");
            return attempts;
        }
        assert!(matches!(next, Next::Again | Next::Changed), "{next:?} is sent again without an end");
        Attempts::default()
    }

    fn choose(&mut self) {
        self.last_call += 1;
        let (call, ask) = (self.last_call, self.ask());
        self.calls.insert(call, (Answer::Wait, self.now));
        if let Some(until) = ask.attempts.paused_until {
            self.paused.insert(call, (ask.failed_on.clone(), until));
        }
        self.rules.choose(self.now, call, ask);
        self.carry_out();
    }

    /// A call that was given a server opens a connection to it, which works or does not.
    fn open_for_a_call(&mut self) {
        let given: Vec<(CallKey, Link)> = self
            .calls
            .iter()
            .filter_map(|(call, (answer, _))| match answer {
                Answer::Server { server, address, through } => {
                    let way = if *through { Way::Through } else { Way::Pool };
                    Some((*call, Link { server: *server, address: address.clone(), way }))
                }
                _ => None,
            })
            .collect();
        if given.is_empty() {
            return;
        }
        let (call, link) = given[self.random.below(given.len())].clone();
        let failure = match self.random.below(30) {
            0 => Some(Failure::Credentials),
            1 => Some(Failure::ConnectRefused),
            _ => None,
        };
        let to = self.reached(&link.address);
        if to.is_some() && failure.is_none() && self.random.one_in(15) {
            let part = 0.5 + self.random.unit() / 2.0;
            self.refused_for_now(&link, part, Some(call));
            return;
        }
        if let (Some(to), None) = (to, failure) {
            let report = self.report(to);
            let kept = self.rules.reported(self.now, &link, Some(&report));
            self.carry_out();
            if let Some(server) = kept
                && link.way == Way::Pool
            {
                let link = Link { server, ..link.clone() };
                self.pool.push(Conn { link, to, unread: VecDeque::new(), read: Some(report), ends: false });
            }
            if self.calls.contains_key(&call) && kept == Some(link.server) {
                self.calls.remove(&call);
                self.left = self.rules.leave(self.now, call);
                // Its work fails there, if it goes on.
                if let Some(left) = self.left.as_mut().filter(|left| !left.failed_on.contains(&link.server)) {
                    left.failed_on.push(link.server);
                }
            }
        } else {
            let failure = failure.unwrap_or(Failure::Opening);
            self.rules.failed(self.now, &link, failure, 1.0, Some(call));
        }
        self.carry_out();
    }

    /// Something happens to the servers, which the client does not know yet.
    fn turn(&mut self) {
        let members = self.sims.len() - 2;
        let i = self.random.below(self.sims.len());
        match self.random.below(9) {
            0 => {
                // It stops, or starts anew and knows only what it kept.
                let sim = &mut self.sims[i];
                sim.runs = !sim.runs;
                if sim.runs {
                    sim.instance = sim.instance.wrapping_add(1).max(1);
                    sim.number = 0;
                }
                for conn in self.watches.values_mut().chain(&mut self.pool).filter(|conn| conn.to == i) {
                    conn.ends = true;
                }
            }
            1 | 2 => {
                // Another takes over, or two claim the same epoch.
                self.truth.writer = self.random.below(members);
                if !self.random.one_in(6) {
                    self.truth.epoch += 1;
                }
            }
            3 => {
                // A server joins, leaves or moves.
                let host =
                    if self.random.one_in(2) { format!("{}.test", name(i)) } else { format!("{}2.test", name(i)) };
                if i < members {
                    if self.truth.list.iter().any(|m| m.id == name(i)) && self.random.one_in(2) {
                        self.truth.list.retain(|m| m.id != name(i));
                    } else {
                        self.truth.list.retain(|m| m.id != name(i) && m.host != host);
                        self.truth.list.push(member(i, &host));
                        self.network.insert(host, i);
                    }
                    self.truth.revision += 1;
                }
            }
            4 if self.random.one_in(8) => {
                // The group is set up again under its old id.
                (self.truth.epoch, self.truth.revision) = (1, (self.truth.revision & 0xF800) - 0x800);
                for sim in self.sims.iter_mut().take(members) {
                    sim.knows = self.truth.clone();
                }
            }
            5 => {
                // A forwarded address leads elsewhere.
                let given = self.given[self.random.below(self.given.len())].host().to_owned();
                if given.starts_with('f') {
                    self.network.insert(given, i);
                }
            }
            6 => {
                // A server stopped names nobody after its start, or is told of nothing new.
                self.sims[i].knows.list.retain(|m| m.id != name(i));
            }
            _ => {
                if i < members {
                    self.sims[i].knows = self.truth.clone();
                }
            }
        }
        if self.sims[i].runs {
            self.push(i);
        }
    }

    fn step(&mut self) {
        match self.random.below(16) {
            0..=2 => {
                let now = self.now + u64::try_from(self.random.below(4_000)).unwrap();
                // One timer at a time, so that the world sees when each check begins.
                while let Some(due) = self.rules.due().filter(|due| *due <= now) {
                    self.rules.act(due);
                    self.carry_out();
                }
                self.now = now;
                self.rules.act(now);
            }
            3..=5 => {
                if let Some((watch, link)) = self.checks.iter().next().map(|(watch, link)| (*watch, link.clone())) {
                    self.answer_check(watch, &link);
                }
            }
            6 | 7 => self.turn(),
            8 => self.answer_given_up(),
            9 | 10 => {
                let watches: Vec<u64> = self.watches.keys().copied().collect();
                if !watches.is_empty() {
                    let watch = watches[self.random.below(watches.len())];
                    self.read(Some(watch), 0);
                }
            }
            11 => {
                if !self.pool.is_empty() {
                    let i = self.random.below(self.pool.len());
                    self.read(None, i);
                }
            }
            12 | 13 => self.choose(),
            14 => self.open_for_a_call(),
            _ => {
                if let Some(call) = self.calls.keys().next().copied() {
                    self.calls.remove(&call);
                    self.left = self.rules.leave(self.now, call);
                    self.carry_out();
                }
            }
        }
    }

    /// What holds after every event.
    fn check(&self) {
        let rules = &self.rules;
        assert!(rules.due().is_none_or(|due| due > rules.now), "something is due that was not acted on");
        assert!(!rules.servers.is_empty());
        let mut ids = BTreeSet::new();
        let mut open: BTreeSet<u64> = BTreeSet::new();
        for (i, server) in rules.servers.iter().enumerate() {
            assert!(server.id.as_ref().is_none_or(|id| ids.insert(id.clone())), "an id twice");
            assert!(server.place < server.addresses.len(), "an address in use that is none");
            let told = server.addresses.iter().filter(|entry| !entry.given).count();
            assert!(told <= 1, "{told} told addresses");
            assert!(server.addresses.iter().skip_while(|entry| entry.given).count() == told, "a told one goes last");
            assert!(rules.is_listed(i) || server.addresses.iter().any(|entry| entry.given), "nobody asked for it");
            assert_eq!(server.watch.is_some(), server.ping_due.is_some());
            open.extend(server.check.iter().chain(&server.watch));
            if !rules.alone() {
                assert!(!server.is_unwatched(), "{:?} is never asked again", server.key);
                assert!(server.state == ServerState::Up || server.watch.is_none(), "a watch of one that is not up");
                assert!(server.check_due.is_none_or(|due| due <= rules.now + 10_000), "a check too far off");
            }
        }
        let held: BTreeSet<u64> = self.checks.keys().chain(self.watches.keys()).copied().collect();
        assert_eq!(open, held, "the watches the rules hold are those that are open");
        for given in &self.given {
            let holders = rules.servers.iter().filter(|s| s.entry(given).is_some_and(|entry| entry.given)).count();
            assert_eq!(holders, 1, "{given} leads to {holders} servers");
        }
        let claims = rules.servers.iter().filter(|s| s.claims(rules.highest_epoch));
        assert_eq!(rules.writable.is_some(), claims.clone().next().is_some());
        assert!(rules.writable.is_none_or(|key| claims.clone().any(|s| s.key == key)));
        assert_eq!(rules.calls.len(), self.calls.len(), "a call is lost");
        for (answer, since) in self.calls.values() {
            assert!(rules.alone() || rules.now < since + 30_000, "a call waits longer than its time allows");
            if let Answer::Server { server, address, .. } = answer {
                let server = rules.servers.iter().find(|s| s.key == *server).expect("a call has a server nobody knows");
                assert!(server.entry(address).is_some(), "a call has an address that is not its server's");
                assert!(rules.alone() || server.state == ServerState::Up);
            }
        }
    }

    /// The world comes to rest: every server listed runs, all know the same, and everything unread is read. Then the
    /// client finds what is true, and does nothing more than send its Pings.
    fn rest(&mut self) {
        let members = self.sims.len() - 2;
        if self.truth.list.is_empty() {
            self.truth.list.push(member(0, "a.test"));
        }
        let listed: Vec<usize> = (0..members).filter(|i| self.truth.list.iter().any(|m| m.id == name(*i))).collect();
        self.truth.writer = listed[self.random.below(listed.len())];
        self.truth.epoch += 1;
        self.truth.revision += 1;
        for (i, sim) in self.sims.iter_mut().enumerate() {
            // One in no list goes on running, and names nobody.
            sim.runs = i < members;
            sim.knows = self.truth.clone();
        }
        let list = self.truth.list.clone();
        for (i, server) in listed.iter().map(|i| (*i, list.iter().find(|m| m.id == name(*i)).unwrap())) {
            self.network.insert(server.host.clone(), i);
        }
        for given in self.given.clone() {
            let to = self.network[given.host()];
            if !listed.contains(&to) {
                self.network.insert(given.host().to_owned(), listed[0]);
            }
        }
        for conn in self.watches.values_mut().chain(&mut self.pool) {
            conn.ends |= conn.to >= members;
        }
        for i in 0..members {
            self.push(i);
        }
        let end = self.now + 120_000;
        let mut quiet_since = (self.now, 0, 0);
        while self.now < end {
            while let Some((watch, link)) = self.checks.iter().next().map(|(watch, link)| (*watch, link.clone())) {
                self.now += 1;
                self.answer_check(watch, &link);
            }
            if self.rules.alone() {
                // With one address, the client finds the group by the calls that open it.
                self.choose();
                self.open_for_a_call();
            }
            let watches: Vec<u64> = self.watches.keys().copied().collect();
            for watch in watches {
                while self.watches.get(&watch).is_some_and(|conn| conn.ends || !conn.unread.is_empty()) {
                    self.read(Some(watch), 0);
                }
            }
            while let Some(i) = self.pool.iter().position(|conn| conn.ends || !conn.unread.is_empty()) {
                self.read(None, i);
            }
            self.now = self.rules.due().unwrap_or(end).max(self.now + 1).min(self.now + 10_000);
            self.rules.act(self.now);
            self.carry_out();
            self.check();
            if self.now < end - 60_000 {
                quiet_since = (self.now, self.checks_begun, self.changes);
            }
        }
        let rules = &self.rules;
        assert_eq!(rules.state(), State::Following);
        assert_eq!(rules.highest_epoch, self.truth.epoch, "the epoch");
        assert_eq!(rules.list, self.truth.list, "the list");
        let writable = rules.servers.iter().find(|s| Some(s.key) == rules.writable).and_then(|s| s.id.clone());
        assert_eq!(writable, Some(name(self.truth.writer)), "the server that takes writes");
        for i in &listed {
            let server = rules.servers.iter().find(|s| s.id == Some(name(*i))).expect("a listed server is known");
            assert_eq!(server.state, ServerState::Up, "{} is up", name(*i));
        }
        let since = (quiet_since.1, quiet_since.2);
        assert_eq!((self.checks_begun, self.changes), since, "a client at rest checks nothing and tells of no change");
        assert!(self.calls.values().all(|(answer, _)| *answer != Answer::Wait), "a call waits, and every server is up");
    }

    /// Nothing answers for two minutes, and nobody asks: the checks grow seldom.
    fn silence(&mut self) {
        for sim in &mut self.sims {
            sim.runs = false;
        }
        for conn in self.watches.values_mut().chain(&mut self.pool) {
            conn.unread.clear();
            conn.ends = true;
        }
        for call in std::mem::take(&mut self.calls).into_keys() {
            self.rules.leave(self.now, call);
        }
        let watches: Vec<u64> = self.watches.keys().copied().collect();
        for watch in watches {
            if self.watches.contains_key(&watch) {
                self.read(Some(watch), 0);
            }
        }
        let (before, end) = (self.checks_begun, self.now + 120_000);
        while self.now < end {
            while let Some((watch, link)) = self.checks.iter().next().map(|(watch, link)| (*watch, link.clone())) {
                self.answer_check(watch, &link);
            }
            self.now = self.rules.due().unwrap_or(end).max(self.now + 1);
            self.rules.act(self.now);
            self.carry_out();
            self.check();
        }
        let most = 40 * self.rules.servers.len();
        assert!(self.checks_begun - before <= most, "{} checks of silent servers", self.checks_begun - before);
    }

    fn close(&mut self) {
        self.rules.close(self.now);
        self.carry_out();
        assert!(self.checks.is_empty() && self.watches.is_empty() && self.calls.is_empty(), "the pool left something");
        assert_eq!(self.rules.due(), None);
        let view = self.rules.view();
        for conn in std::mem::take(&mut self.pool) {
            self.rules.failed(self.now, &conn.link, Failure::Ended, 1.0, None);
            let report = self.report(conn.to);
            assert_eq!(self.rules.reported(self.now, &conn.link, Some(&report)), None);
        }
        self.rules.act(self.now + 60_000);
        assert_eq!((self.rules.view(), self.rules.take()), (view, Vec::new()), "a closed pool changed");
    }
}

#[test]
fn random_worlds_keep_what_must_hold() {
    let number = |name: &str, unset: u64| std::env::var(name).ok().map_or(unset, |v| v.parse().expect(name));
    let (worlds, first) = (number("MNEMIC_GROUP_WORLDS", 150), number("MNEMIC_GROUP_SEED", 0x5eed_0000));
    let mut followed = 0;
    for seed in first..first + worlds {
        // The seed is what a failure is repeated with, so it is printed first; a test that passes shows nothing.
        println!("seed {seed}");
        let mut world = World::new(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        world.rules.start(world.now);
        world.carry_out();
        for _ in 0..STEPS {
            world.step();
            // A call that opened its address alone is over its time once there is a group.
            world.rules.act(world.now);
            world.carry_out();
            world.check();
        }
        followed += usize::from(world.rules.follows());
        if world.random.one_in(4) {
            world.silence();
        } else {
            world.rest();
        }
        world.close();
    }
    assert!(followed * 2 > usize::try_from(worlds).unwrap(), "only {followed} worlds followed a group");
}
