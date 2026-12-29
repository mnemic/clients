// SPDX-License-Identifier: Apache-2.0

//! Every trace of `group-rules.json` played to the rules, compared after each step, and every combination of the table
//! of what is sent again (`conformance.md#group-rulesjson`).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

use mnemic_kit::{Json, Map, int_of, json, read, str_of};
use mnemic_protocol::{ErrorClass, ListedServer, Position, ServerFlags, ServerReport, Uuid};

use super::choosing::Answer;
use super::sent_again::{Asked, End, Next, Settled, Told, Work, after, keeps_its_server, settled};
use super::servers::Server;
use super::{Ask, Attempts, CallKey, Decision, Failure, Left, Link, Options, Refusal, Rules};
use super::{ServerKey, State, Timers, Way};
use crate::address::{Reads, ServerAddress};
use crate::transaction::RetryPolicy;

const PORT: u16 = 5150;

/// The address a letter stands for.
pub(super) fn address(letter: &str) -> ServerAddress {
    ServerAddress::new(format!("{letter}.test"), PORT)
}

fn letter_of(address: &ServerAddress) -> &str {
    address.host().strip_suffix(".test").expect("an address of the kit")
}

pub(super) fn group(number: i64) -> Uuid {
    Uuid::from_u128(0x4000_8000_0000_0000_0000 | u128::try_from(number).expect("a group"))
}

/// A server of a list: `b`, `b@x`, or an object with its fingerprint.
fn listed(entry: &Json) -> ListedServer {
    let (name, fingerprint) = match entry {
        Json::Object(fields) => {
            let hex = str_of(&fields["fingerprint"]);
            let bytes: crate::CertificateFingerprint = hex.parse().expect("a fingerprint");
            (str_of(&fields["server"]), Some(*bytes.as_bytes()))
        }
        name => (str_of(name), None),
    };
    let (id, host) = name.split_once('@').unwrap_or((name, name));
    let at = address(host);
    ListedServer { id: id.to_owned(), host: at.host().to_owned(), port: at.port(), fingerprint }
}

fn timers(kit: &Json) -> Timers {
    let ms = |name: &str| u64::try_from(int_of(&kit["timers"][name])).expect("a time");
    let short = |name: &str| u32::try_from(ms(name)).expect("a short time");
    Timers {
        heartbeat: ms("heartbeatMs"),
        check_gap: ms("checkGapMs"),
        down_first: ms("downFirstMs"),
        down_most: ms("downMostMs"),
        refused: ms("refusedMs"),
        select: ms("selectMs"),
        latency_window: f64::from(short("latencyWindowMs")),
        stale_floor: short("staleFloorMs"),
        pause_first: short("pauseFirstMs"),
        pause_most: short("pauseMostMs"),
    }
}

/// One trace under way.
struct Player<'a> {
    trace: &'a Json,
    rules: Rules,
    /// The number of the last report of each server and instance.
    numbers: HashMap<(String, i64), i64>,
    /// The name of every server ever seen, which a forgotten one keeps.
    names: HashMap<ServerKey, String>,
    /// Where each check began.
    checks: HashMap<u64, ServerAddress>,
    /// What was decided at this step.
    decisions: Vec<Decision>,
    asks: HashMap<CallKey, Ask>,
    /// What each call that has its connection, or whose attempt ended, left for the next attempt.
    left: HashMap<CallKey, Left>,
    answers: HashMap<CallKey, Answer>,
}

impl<'a> Player<'a> {
    fn new(kit: &Json, trace: &'a Json) -> Self {
        let options = &trace["options"];
        let is = |name: &str, unset: bool| options.get(name).and_then(Json::as_bool).unwrap_or(unset);
        let given = trace["given"].as_array().expect("given").iter().map(|a| address(str_of(a))).collect();
        let rules = Rules::new(Options {
            given,
            direct: is("direct", false),
            group: options.get("group").map(|g| group(int_of(g))),
            own_writes: is("ownWrites", true),
            trusts_fingerprints: is("trustsFingerprints", false),
            timers: timers(kit),
        });
        let mut player = Self {
            trace,
            rules,
            numbers: HashMap::new(),
            names: HashMap::new(),
            checks: HashMap::new(),
            decisions: Vec::new(),
            asks: HashMap::new(),
            left: HashMap::new(),
            answers: HashMap::new(),
        };
        player.note_names();
        player
    }

    /// Acts on the timers that are due, as the driver of the rules does before it reads what they hold.
    fn act(&mut self, now: u64) {
        self.rules.act(now);
        self.collect();
    }

    fn collect(&mut self) {
        for decision in self.rules.take() {
            match &decision {
                Decision::Answer { call, answer } => {
                    self.answers.insert(*call, answer.clone());
                }
                Decision::Check { address, watch, .. } => {
                    self.checks.insert(*watch, address.clone());
                }
                _ => {}
            }
            self.decisions.push(decision);
        }
        self.note_names();
    }

    /// The server the client reaches at an address.
    fn reached_at(&self, at: &ServerAddress) -> Option<ServerKey> {
        let servers = &self.rules.servers;
        let in_use = servers.iter().find(|s| s.address().same(at));
        in_use.or_else(|| servers.iter().find(|s| s.entry(at).is_some())).map(|s| s.key)
    }

    fn note_names(&mut self) {
        for server in self.rules.view().servers {
            let name = server.id.clone().unwrap_or_else(|| letter_of(&server.address).to_owned());
            self.names.insert(server.key, name);
        }
    }

    /// The server a letter names: the one with the id, or else the one reached there.
    fn server(&self, letter: &str) -> Option<ServerKey> {
        let servers = self.rules.view().servers;
        let by_id = servers.iter().find(|s| s.id.as_deref() == Some(letter));
        by_id.map(|s| s.key).or_else(|| self.reached_at(&address(letter)))
    }

    /// The connection a report came by: its check, one of the pool, or one to be carried on.
    fn link(&self, fields: &Json) -> Link {
        let (from, over) = (str_of(&fields["from"]), fields.get("over").map(str_of));
        let at = address(from);
        // Another server may have the address by now.
        let opened_for = fields.get("openedFor").map(|letter| self.server(str_of(letter)).expect("a server"));
        let checked =
            self.rules.servers.iter().find(|s| {
                opened_for.is_none_or(|key| key == s.key) && s.check.is_some_and(|n| self.checks[&n].same(&at))
            });
        if let (None, Some(server)) = (over, checked) {
            return Link { server: server.key, address: at, way: Way::Watch(server.check.expect("a check")) };
        }
        let server = opened_for.or_else(|| self.reached_at(&at)).or_else(|| self.server(from));
        let server = server.unwrap_or_else(|| {
            // One the client forgot, whose connections are still there.
            *self.names.iter().find(|(_, name)| *name == from).unwrap_or_else(|| panic!("no server {from}")).0
        });
        let way = match over {
            Some("connection") | None => Way::Pool,
            Some("through") => Way::Through,
            Some(other) => panic!("over {other}"),
        };
        Link { server, address: at, way }
    }

    fn report(&mut self, fields: &Json) -> ServerReport {
        let from = str_of(&fields["from"]);
        let int = |name: &str| fields.get(name).map_or(1, int_of);
        let own = fields.get("self").map_or(Some(from), Json::as_str);
        let instance = int("instance");
        let of = own.unwrap_or(from);
        let last = self.numbers.get(&(of.to_owned(), instance)).copied().unwrap_or(0);
        let number = fields.get("number").map_or(last + 1, int_of);
        self.numbers.insert((of.to_owned(), instance), number);
        let flags = fields["flags"].as_array().expect("flags").iter().fold(ServerFlags::NONE, |flags, name| {
            flags.with(match str_of(name) {
                "writes" => ServerFlags::TAKES_WRITES,
                "reads" => ServerFlags::SERVES_CURRENT_READS,
                "staleReads" => ServerFlags::SERVES_STALE_READS,
                "outcomes" => ServerFlags::ANSWERS_OUTCOMES,
                other => panic!("the flag {other}"),
            })
        });
        let servers = fields.get("servers").unwrap_or(&self.trace["servers"]).as_array().expect("servers");
        let servers: Vec<ListedServer> = servers.iter().map(listed).collect();
        let place = |id: Option<&str>| id.and_then(|id| servers.iter().position(|server| server.id == id));
        let writes = flags.contains(ServerFlags::TAKES_WRITES);
        let writable = fields.get("writable").map_or(own.filter(|_| writes), Json::as_str);
        // No two servers share an instance, so the letter is a part of it.
        let mut start = [0; 8];
        start[0] = of.bytes().next().unwrap_or_default();
        start[7] = u8::try_from(instance).expect("an instance");
        let mut revision = [0; 16];
        revision[15] = u8::try_from(int("revision")).expect("a revision");
        ServerReport {
            group: group(int("group")),
            instance: start,
            number,
            epoch: int_of(&fields["epoch"]),
            revision,
            flags,
            staleness_ms: match fields.get("stalenessMs") {
                None => Some(0),
                Some(ms) => ms.as_u64().map(|ms| u32::try_from(ms).expect("a staleness")),
            },
            reason: fields.get("reason").map(str_of).unwrap_or_default().to_owned(),
            own: place(own),
            writable: place(writable),
            servers,
        }
    }

    fn ask(&self, fields: &Json) -> Ask {
        let failed_on = fields.get("failedOn").and_then(Json::as_array).map(Vec::as_slice).unwrap_or_default();
        let draw = fields
            .get("draw")
            .and_then(Json::as_array)
            .map_or((0.0, 0.0), |draw| (draw[0].as_f64().expect("a draw"), draw[1].as_f64().expect("a draw")));
        let before = fields.get("goesOnFrom").map(|call| &self.left[&call.as_u64().expect("a call")]);
        let named = failed_on.iter().filter_map(|server| self.server(str_of(server)));
        Ask {
            reads: fields.get("reads").map_or(Reads::Writable, |reads| str_of(reads).parse().expect("reads")),
            staleness: fields.get("stalenessMs").map(|ms| u32::try_from(int_of(ms)).expect("a staleness")),
            database: fields.get("database").map_or("shop", str_of).to_owned(),
            after: fields.get("after").map(|after| str_of(after).parse::<Position>().expect("a position")),
            failed_on: before.map_or_else(|| named.collect(), |before| before.failed_on.clone()),
            draw,
            writable_decides: before.is_some_and(|before| before.writable_decides),
            attempts: before.map_or_else(Attempts::default, |before| before.attempts),
        }
    }

    /// The attempt of a call ended on its server. Returns the whole milliseconds of the pause that follows.
    fn ended(&mut self, now: u64, fields: &Json) -> Option<u64> {
        let call = fields["call"].as_u64().expect("a call");
        let (next, unit) = (next_of(str_of(&fields["next"])), fields["unit"].as_f64().expect("a unit"));
        let attempts = fields.get("attempts").map_or(5, |n| u32::try_from(int_of(n)).expect("a number"));
        let Some(Answer::Server { server, .. }) = self.answers.get(&call) else {
            panic!("the call {call} has no server");
        };
        let left = self.left.get_mut(&call).expect("a call that has its connection");
        // A conflict says nothing about the server that answered it.
        if next != Next::Again && !left.failed_on.contains(server) {
            left.failed_on.push(*server);
        }
        let conflicts = RetryPolicy::default().with_max_attempts(attempts);
        let pause = self.rules.ended(now, &mut left.attempts, next, unit, conflicts);
        pause.map(|pause| u64::try_from(pause.as_millis()).expect("a pause"))
    }

    /// Plays one step's event, and returns the length of the pause that follows, if it was the end of an attempt.
    fn play(&mut self, now: u64, step: &Json) -> Option<u64> {
        let part = self.trace.get("random").and_then(Json::as_f64).unwrap_or(1.0);
        let field = |name: &str| step.get(name);
        let ms = |v: &Json| u64::try_from(int_of(v)).expect("a time");
        if field("start").is_some() {
            self.rules.start(now);
        } else if let Some(fields) = field("report") {
            // The time comes first, since a check that begins at this step reads the report.
            self.act(now);
            let link = self.link(fields);
            let report = Arc::new(self.report(fields));
            self.rules.reported(now, &link, Some(&report));
        } else if let Some(fields) = field("noReport") {
            self.act(now);
            let link = self.link(fields);
            self.rules.reported(now, &link, None);
        } else if let Some(fields) = field("failed") {
            self.act(now);
            self.failed(now, fields, part);
        } else if let Some(fields) = field("pong") {
            self.act(now);
            let server = self.server(str_of(&fields["from"])).expect("a server");
            let watch = self.known(server).watch.expect("a watch");
            let link = Link { server, address: address(str_of(&fields["from"])), way: Way::Watch(watch) };
            self.rules.ponged(now, &link, fields["roundTripMs"].as_f64().expect("a round trip"));
        } else if let Some(fields) = field("inUse") {
            self.rules.act(now);
            for (letter, count) in fields.as_object().expect("inUse") {
                let server = self.server(letter).expect("a server");
                self.rules.in_use(server, usize::try_from(int_of(count)).expect("a count"));
            }
        } else if let Some(fields) = field("choose") {
            self.act(now);
            let (call, ask) = (ms(&fields["call"]), self.ask(fields));
            self.asks.insert(call, ask.clone());
            self.rules.choose(now, call, ask);
        } else if let Some(fields) = field("left") {
            let call = ms(&fields["call"]);
            if let Some(left) = self.rules.leave(now, call) {
                self.left.insert(call, left);
            }
        } else if let Some(fields) = field("ended") {
            return self.ended(now, fields);
        } else if let Some(fields) = field("position") {
            let database = str_of(&fields["database"]);
            if fields.get("lost").is_some() {
                self.rules.write_lost(now, database, Duration::from_millis(now));
            } else {
                let current = fields.get("current").and_then(Json::as_bool).unwrap_or(false);
                let sent = fields.get("sentAt").map_or(now, ms);
                self.rules.positioned(now, database, int_of(&fields["value"]), current, Duration::from_millis(sent));
            }
        } else if field("close").is_some() {
            self.rules.close(now);
        } else {
            // An answer to a statement tells a client with watches nothing, and a wait is time alone.
            assert!(field("wait").is_some() || field("answer").is_some(), "an event unknown: {step}");
            self.rules.act(now);
        }
        None
    }

    fn known(&self, key: ServerKey) -> &Server {
        self.rules.servers.iter().find(|s| s.key == key).expect("a known server")
    }

    fn failed(&mut self, now: u64, fields: &Json, part: f64) {
        let letter = str_of(&fields["server"]);
        let call = fields.get("call").map(|call| call.as_u64().expect("a call"));
        let failure = match str_of(&fields["by"]) {
            "opening" => Failure::Opening,
            "ping" => Failure::Ping,
            "ended" => Failure::Ended,
            "watchEnded" => Failure::WatchEnded,
            "credentials" => Failure::Credentials,
            "certificate" => Failure::Certificate,
            "connectRefused" => Failure::ConnectRefused,
            "connectBusy" => Failure::ConnectBusy,
            other => panic!("a failure by {other}"),
        };
        let given = call.and_then(|call| match self.answers.get(&call) {
            Some(Answer::Server { server, address, through }) => {
                let way = if *through { Way::Through } else { Way::Pool };
                Some(Link { server: *server, address: address.clone(), way })
            }
            _ => None,
        });
        let link = given.unwrap_or_else(|| {
            let server = self.server(letter).unwrap_or_else(|| panic!("no server {letter}"));
            let known = self.known(server);
            let watch = match failure {
                Failure::Ping | Failure::WatchEnded => known.watch,
                Failure::Ended => None,
                _ => known.check,
            };
            let at = watch.and_then(|n| self.checks.get(&n)).unwrap_or(known.address());
            Link { server, address: at.clone(), way: watch.map_or(Way::Pool, Way::Watch) }
        });
        self.rules.failed(now, &link, failure, part, call);
    }

    /// What the step decided and what the rules hold after it, in the members `then` has.
    fn seen(&mut self, then: &Json, pause: Option<u64>) -> Json {
        self.collect();
        let decisions = std::mem::take(&mut self.decisions);
        let view = self.rules.view();
        let name = |key: ServerKey| self.names[&key].clone();
        let named = |of: &dyn Fn(&Decision) -> Option<String>| -> Json {
            json!(decisions.iter().filter_map(of).collect::<BTreeSet<_>>())
        };
        // An address names a server only until that has an id.
        let of = |letter: &str| view.servers.iter().find(|s| name(s.key) == letter);
        let each = |member: &str, of: &dyn Fn(&str) -> Json| -> Json {
            let letters = then[member].as_object().expect("an object").keys();
            letters.map(|letter| (letter.clone(), of(letter))).collect::<Map<_, _>>().into()
        };
        let mut out = Map::new();
        for member in then.as_object().expect("then").keys() {
            let seen = match member.as_str() {
                "group" => json!(match view.state {
                    State::Finding => "Finding",
                    State::Single => "Single",
                    State::Following => "Following",
                    State::Split => "Split",
                }),
                "states" => each(member, &|letter| of(letter).map_or(Json::Null, |s| json!(format!("{:?}", s.state)))),
                "writable" => json!(view.servers.iter().find(|s| s.takes_writes).map(|s| name(s.key))),
                "check" => named(&|d| match d {
                    Decision::Check { server, address, .. } if name(*server) == letter_of(address) => {
                        Some(name(*server))
                    }
                    Decision::Check { server, address, .. } => {
                        Some(format!("{}@{}", name(*server), letter_of(address)))
                    }
                    _ => None,
                }),
                "ping" => named(&|d| if let Decision::Ping { server, .. } = d { Some(name(*server)) } else { None }),
                "probe" => named(&|d| if let Decision::Probe { server } = d { Some(name(*server)) } else { None }),
                "probeShort" => {
                    named(&|d| if let Decision::ProbeShort { server, .. } = d { Some(name(*server)) } else { None })
                }
                "close" => named(&|d| if let Decision::Close { server } = d { Some(name(*server)) } else { None }),
                "closeThrough" => {
                    named(&|d| if let Decision::CloseThrough { server } = d { Some(name(*server)) } else { None })
                }
                "forget" => named(&|d| if let Decision::Forget { server } = d { Some(name(*server)) } else { None }),
                "chosen" => {
                    let mut chosen: BTreeMap<String, Json> = BTreeMap::new();
                    for decision in &decisions {
                        if let Decision::Answer { call, answer } = decision {
                            chosen.insert(call.to_string(), shown(answer, &name));
                        }
                    }
                    json!(chosen)
                }
                "bounds" => {
                    let chosen = decisions.iter().rev().find_map(|d| match d {
                        Decision::Answer { call, .. } => Some(call),
                        _ => None,
                    });
                    self.rules.bounds(&self.asks[chosen.expect("a call chosen")]).map_or(Json::Null, |bounds| {
                        json!({"maxStalenessMs": bounds.max_staleness_ms, "minPosition": bounds.min_position.unwrap_or(-1)})
                    })
                }
                "trusts" => each(member, &|letter| {
                    let told = of(letter).and_then(|s| self.rules.told_fingerprint(s.key));
                    json!(told.map(|f| f.iter().fold(String::new(), |mut hex, b| {
                        let _ = write!(hex, "{b:02X}");
                        hex
                    })))
                }),
                "roundTrips" => each(member, &|letter| json!(of(letter).and_then(|s| s.round_trip))),
                "changed" => json!(decisions.contains(&Decision::Changed)),
                "pauseMs" => json!(pause),
                other => panic!("then.{other}"),
            };
            out.insert(member.clone(), seen);
        }
        Json::Object(out)
    }
}

/// An answer as `chosen` writes it.
fn shown(answer: &Answer, name: &dyn Fn(ServerKey) -> String) -> Json {
    {
        match answer {
            Answer::Wait => json!("wait"),
            Answer::Server { server, through: true, .. } => json!({"through": name(*server)}),
            Answer::Server { server, address, .. } => {
                let name = name(*server);
                if name == letter_of(address) { json!(name) } else { json!(format!("{name}@{}", letter_of(address))) }
            }
            Answer::Refused(why) => json!({"error": match why {
                Refusal::NoWritableServer => "NO_WRITABLE_SERVER",
                Refusal::NoReadableServer => "NO_READABLE_SERVER",
                Refusal::NoServerAnswered => "NO_SERVER_ANSWERED",
                Refusal::ServersNotOneGroup => "SERVERS_NOT_ONE_GROUP",
                Refusal::Server(Failure::Credentials) => "credentials",
                Refusal::Server(Failure::Certificate) => "certificate",
                Refusal::Server(Failure::ConnectRefused) => "connectRefused",
                Refusal::Server(Failure::ConnectBusy) => "connectBusy",
                Refusal::Server(_) => "opening",
                Refusal::LastAttempt => "last",
                Refusal::PositionOfAnother => "after",
                Refusal::Closed => "closed",
            }}),
        }
    }
}

/// Numbers compare by value and texts as they are, so that `1.0` is `1`.
fn same(a: &Json, b: &Json) -> bool {
    match (a, b) {
        (Json::Number(a), Json::Number(b)) => a.as_f64().zip(b.as_f64()).is_some_and(|(a, b)| (a - b).abs() < 1e-6),
        (Json::Object(a), Json::Object(b)) => {
            a.len() == b.len() && a.iter().all(|(k, v)| b.get(k).is_some_and(|w| same(v, w)))
        }
        (Json::Array(a), Json::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b)),
        _ => a == b,
    }
}

/// Plays a trace, and returns the first step that went another way.
fn played(kit: &Json, trace: &Json) -> Option<String> {
    let mut player = Player::new(kit, trace);
    for (i, step) in trace["steps"].as_array().expect("steps").iter().enumerate() {
        let now = u64::try_from(int_of(&step["at"])).expect("a time");
        let pause = player.play(now, step);
        let (want, got) = (&step["then"], player.seen(&step["then"], pause));
        if !same(want, &got) {
            return Some(format!("{} [{i}]: {step}\n      got {got}", str_of(&trace["name"])));
        }
    }
    None
}

/// The kit's "a split whose server answers elsewhere" with h answering first, which must come out the same.
#[test]
fn a_split_ends_whichever_address_of_the_server_answered_first() {
    let trace = json!({
        "name": "a split whose server answered elsewhere",
        "given": ["a", "g", "h"],
        "servers": ["a", "b@g"],
        "options": {"group": 1},
        "steps": [
            {"at": 0, "start": true, "then": {"check": ["a", "g", "h"]}},
            {"at": 1, "report": {"from": "h", "epoch": 7, "flags": ["reads", "staleReads"], "self": "b", "writable": "a",
                "servers": ["a", "b@h"]}, "then": {"group": "Following", "states": {"b": "Up"}}},
            {"at": 2, "report": {"from": "g", "group": 2, "epoch": 3, "flags": ["writes"], "servers": ["g"]},
                "then": {"group": "Split", "states": {"g": "Refused"}}},
            {"at": 3, "report": {"from": "a", "epoch": 7, "flags": ["writes", "reads", "staleReads"], "revision": 2},
                "then": {"group": "Following", "states": {"a": "Up", "b": "Up", "g": null}}},
            {"at": 4, "choose": {"call": 1, "reads": "read-only"}, "then": {"chosen": {"1": "b@h"}}}
        ]
    });
    assert_eq!(played(&read("group-rules.json"), &trace), None);
}

/// A server without a place for its watch works on, and when a connection to it ends then, it is checked at once and not
/// when its watch was to be opened again.
#[test]
fn a_suspect_server_is_checked_at_once() {
    let trace = json!({
        "name": "a suspect server whose watch waits",
        "given": ["a", "b"],
        "servers": ["a", "b"],
        "options": {},
        "steps": [
            {"at": 0, "start": true, "then": {"check": ["a", "b"]}},
            {"at": 1, "report": {"from": "a", "epoch": 7, "flags": ["writes", "reads", "staleReads"]},
                "then": {"writable": "a"}},
            {"at": 2, "report": {"from": "b", "epoch": 7, "flags": ["reads", "staleReads"], "writable": "a"}, "then": {}},
            {"at": 2000, "failed": {"server": "a", "by": "watchEnded"}, "then": {"check": ["a"]}},
            {"at": 2003, "failed": {"server": "a", "by": "connectBusy"}, "then": {"states": {"a": "Up"}, "check": []}},
            {"at": 2503, "wait": true, "then": {"check": ["a"]}},
            {"at": 2504, "failed": {"server": "a", "by": "connectBusy"}, "then": {"states": {"a": "Up"}, "check": []}},
            {"at": 3100, "failed": {"server": "a", "by": "ended"},
                "then": {"states": {"a": "Suspect"}, "check": ["a"], "probe": ["a"]}},
            {"at": 3101, "failed": {"server": "a", "by": "opening"}, "then": {"states": {"a": "Down"}, "check": []}},
            {"at": 3601, "wait": true, "then": {"check": ["a"]}}
        ]
    });
    assert_eq!(played(&read("group-rules.json"), &trace), None);
}

/// "None of them is asked before the pause is over" is said of every server the work failed on, so of one that carried it on
/// too. Another that can carry it on gets it at once.
#[test]
fn a_server_that_carries_a_call_on_is_held_back_by_the_pause() {
    let trace = json!({
        "name": "calls that fail on the servers that carry them on",
        "given": ["a", "b", "c"],
        "servers": ["a", "b", "c"],
        "options": {},
        "steps": [
            {"at": 0, "start": true, "then": {"check": ["a", "b", "c"]}},
            {"at": 1, "report": {"from": "b", "epoch": 7, "flags": ["reads", "staleReads"], "writable": "a"}, "then": {}},
            {"at": 2, "report": {"from": "c", "epoch": 7, "flags": ["reads", "staleReads"], "writable": "a"}, "then": {}},
            {"at": 3, "failed": {"server": "a", "by": "opening"}, "then": {"states": {"a": "Down"}}},
            {"at": 10, "choose": {"call": 1}, "then": {"chosen": {"1": {"through": "b"}}}},
            {"at": 11, "left": {"call": 1}, "then": {}},
            {"at": 12, "ended": {"call": 1, "next": "changed", "unit": 0.5}, "then": {"pauseMs": 10}},
            {"at": 12, "choose": {"call": 2, "goesOnFrom": 1}, "then": {"chosen": {"2": {"through": "c"}}}},
            {"at": 13, "left": {"call": 2}, "then": {}},
            {"at": 14, "ended": {"call": 2, "next": "changed", "unit": 0.5}, "then": {"pauseMs": 20}},
            {"at": 14, "choose": {"call": 3, "goesOnFrom": 2}, "then": {"chosen": {"3": "wait"}}},
            {"at": 33, "wait": true, "then": {"chosen": {}}},
            {"at": 34, "wait": true, "then": {"chosen": {"3": {"through": "b"}}}}
        ]
    });
    assert_eq!(played(&read("group-rules.json"), &trace), None);
}

/// "The servers this call already failed on count only when no other fits" is said of those that carry it on too, whatever is
/// drawn, when no pause follows the attempt and when it is over.
#[test]
fn a_server_that_carried_a_call_on_and_failed_goes_last() {
    let draws = [[0.0, 0.0], [0.0, 0.9], [0.9, 0.0], [0.9, 0.9]];
    let ends = [("uncounted", 0, 12), ("changed", 10, 40)];
    for (draw, (next, pause, then)) in draws.iter().flat_map(|draw| ends.map(|end| (draw, end))) {
        let trace = json!({
            "name": "a call that failed on one of two servers that carry it on",
            "given": ["a", "b", "c"],
            "servers": ["a", "b", "c"],
            "options": {},
            "steps": [
                {"at": 0, "start": true, "then": {"check": ["a", "b", "c"]}},
                {"at": 1, "report": {"from": "b", "epoch": 7, "flags": ["reads", "staleReads"], "writable": "a"}, "then": {}},
                {"at": 2, "report": {"from": "c", "epoch": 7, "flags": ["reads", "staleReads"], "writable": "a"}, "then": {}},
                {"at": 3, "failed": {"server": "a", "by": "opening"}, "then": {"states": {"a": "Down"}}},
                {"at": 10, "choose": {"call": 1}, "then": {"chosen": {"1": {"through": "b"}}}},
                {"at": 11, "left": {"call": 1}, "then": {}},
                {"at": 12, "ended": {"call": 1, "next": next, "unit": 0.5}, "then": {"pauseMs": pause}},
                {"at": then, "choose": {"call": 2, "goesOnFrom": 1, "draw": draw},
                    "then": {"chosen": {"2": {"through": "c"}}}}
            ]
        });
        assert_eq!(played(&read("group-rules.json"), &trace), None, "{draw:?}, {next}");
    }
}

/// The first attempt of which nothing was written is followed by the next at once, and the second in a row by a pause.
#[test]
fn a_second_attempt_in_a_row_that_was_not_written_is_followed_by_a_pause() {
    let trace = json!({
        "name": "a server that ends each session",
        "given": ["a", "b"],
        "servers": ["a", "b"],
        "options": {},
        "steps": [
            {"at": 0, "start": true, "then": {"check": ["a", "b"]}},
            {"at": 1, "report": {"from": "a", "epoch": 7, "flags": ["writes", "reads", "staleReads"]},
                "then": {"writable": "a"}},
            {"at": 2, "report": {"from": "b", "epoch": 7, "flags": ["reads", "staleReads"], "writable": "a"}, "then": {}},
            {"at": 10, "choose": {"call": 1}, "then": {"chosen": {"1": "a"}}},
            {"at": 11, "left": {"call": 1}, "then": {}},
            {"at": 12, "ended": {"call": 1, "next": "uncounted", "unit": 0.5}, "then": {"pauseMs": 0}},
            {"at": 12, "choose": {"call": 2, "goesOnFrom": 1}, "then": {"chosen": {"2": "a"}}},
            {"at": 13, "left": {"call": 2}, "then": {}},
            {"at": 14, "ended": {"call": 2, "next": "uncounted", "unit": 0.5}, "then": {"pauseMs": 10}},
            {"at": 14, "choose": {"call": 3, "goesOnFrom": 2}, "then": {"chosen": {"3": "wait"}}},
            {"at": 23, "wait": true, "then": {"chosen": {}}},
            {"at": 24, "wait": true, "then": {"chosen": {"3": "a"}}}
        ]
    });
    assert_eq!(played(&read("group-rules.json"), &trace), None);
}

#[test]
fn every_trace_is_followed() {
    let kit = read("group-rules.json");
    let mut wrong = String::new();
    let mut count = 0;
    for trace in kit["traces"].as_array().expect("traces") {
        // This client always has a runtime or a thread for its watches.
        if trace["options"].get("watches") == Some(&Json::Bool(false)) {
            continue;
        }
        count += 1;
        if let Some(step) = played(&kit, trace) {
            let _ = writeln!(wrong, "{step}");
        }
    }
    assert!(wrong.is_empty(), "\n{wrong}");
    assert_eq!(count, 147, "the traces of a client that has watches");
}

/// What follows by the kit's word for it.
fn next_of(word: &str) -> Next {
    match word {
        "again" => Next::Again,
        "changed" => Next::Changed,
        "uncounted" => Next::Uncounted,
        "onWritable" => Next::OnWritable,
        "settle" => Next::Settle,
        "unknown" => Next::Unknown,
        "fail" => Next::Fail,
        other => panic!("next {other}"),
    }
}

/// The values a member of a row stands for: its list, its one value, or every one when it is left out.
fn row_has(row: &Json, member: &str, value: &Json) -> bool {
    match row.get(member) {
        None => true,
        Some(Json::Array(values)) => values.contains(value),
        Some(one) => one == value,
    }
}

const CLASSES: [(&str, Option<ErrorClass>); 11] = [
    ("User", Some(ErrorClass::User)),
    ("Transient", Some(ErrorClass::Transient)),
    ("Conflict", Some(ErrorClass::Conflict)),
    ("Cancellation", Some(ErrorClass::Cancellation)),
    ("Validation", Some(ErrorClass::Validation)),
    ("ResourcePressure", Some(ErrorClass::ResourcePressure)),
    ("StructuralCorruption", Some(ErrorClass::StructuralCorruption)),
    ("ContractViolation", Some(ErrorClass::ContractViolation)),
    ("PluginFault", Some(ErrorClass::PluginFault)),
    ("Internal", Some(ErrorClass::Internal)),
    ("unknown", None),
];

/// Every end of an attempt, with the members that name it in a row.
fn ends() -> Vec<(End, Vec<(&'static str, Json)>)> {
    let mut ends = vec![
        (End::NotWritten, vec![("end", json!("notWritten"))]),
        (End::NotRun, vec![("end", json!("notRun"))]),
        (End::Lost, vec![("end", json!("lost"))]),
    ];
    for (name, class) in CLASSES {
        for (told, outcome) in [(Told::Nothing, json!(0)), (Told::InDoubt, json!(1)), (Told::Unsaid, Json::Null)] {
            for refused_user in [false, true] {
                ends.push((
                    End::Answered { class, told, refused_user },
                    vec![
                        ("end", json!("answered")),
                        ("class", json!(name)),
                        ("outcome", outcome.clone()),
                        ("refusedUser", json!(refused_user)),
                    ],
                ));
            }
        }
    }
    ends
}

#[test]
fn every_combination_of_what_is_sent_again_is_the_tables() {
    let kit = read("group-rules.json");
    let rows = kit["sentAgain"].as_array().expect("sentAgain");
    let works = [
        (Work::Statement, "statement", Json::Null),
        (Work::DeclaredRead, "declaredRead", Json::Null),
        (Work::Transaction { commit_written: false }, "transaction", json!(false)),
        (Work::Transaction { commit_written: true }, "transaction", json!(true)),
        (Work::Pinned, "pinned", Json::Null),
    ];
    let mut tested = BTreeSet::new();
    for (work, name, commit_written) in works {
        for (end, members) in ends() {
            // Only a declared read is refused a user on a server that only reads.
            if matches!(end, End::Answered { refused_user: true, .. }) && work != Work::DeclaredRead {
                continue;
            }
            for handed in [false, true] {
                let mut value = members.clone();
                value.extend([
                    ("work", json!(name)),
                    ("rows", json!(handed)),
                    ("commitWritten", commit_written.clone()),
                ]);
                let of = |row: &&Json| value.iter().all(|(member, value)| row_has(row, member, value));
                let found: Vec<&Json> = rows.iter().filter(of).collect();
                assert_eq!(found.len(), 1, "{value:?} is in {} rows", found.len());
                assert_eq!(after(work, end, handed), next_of(str_of(&found[0]["next"])), "{value:?}");
                tested.insert(rows.iter().position(|row| std::ptr::eq(row, found[0])));
            }
        }
    }
    assert_eq!(tested.len(), rows.len(), "every row was reached");
}

#[test]
fn a_lost_commit_is_settled_as_the_table_says() {
    let kit = read("group-rules.json");
    let keeps = kit["keepsServer"].as_array().expect("keepsServer");
    for (name, class) in CLASSES {
        assert_eq!(keeps_its_server(class), keeps.contains(&json!(name)), "{name}");
    }
    let mut refused = 0;
    for row in kit["settled"].as_array().expect("settled") {
        let want = match str_of(&row["next"]) {
            "return" => Settled::Return,
            "changed" => Settled::Changed,
            "ask" => Settled::Ask,
            "unknown" => Settled::Unknown,
            other => panic!("next {other}"),
        };
        if let Some(word) = row.get("answer") {
            assert_eq!(settled(Asked::Word(str_of(word))), want, "{row}");
        } else if row.get("lost").is_some() {
            assert_eq!(settled(Asked::Lost), want, "{row}");
        } else if row.get("notAnswered").is_some() {
            assert_eq!(settled(Asked::NotAnswered), want, "{row}");
        } else {
            for (name, class) in CLASSES.iter().filter(|(name, _)| row_has(row, "refused", &json!(name))) {
                assert_eq!(settled(Asked::Refused(*class)), want, "{name}");
                refused += 1;
            }
        }
    }
    assert_eq!(refused, CLASSES.len());
}
