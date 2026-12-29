// SPDX-License-Identifier: Apache-2.0

//! Plays the scenarios of the conformance kit's `groups.json` to the pools of both APIs, against scripted servers on
//! loopback (`conformance.md#groupsjson`).

use std::cell::Cell;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use mnemic_kit::{Json, from_hex, int_of, str_of};

use super::Timers;
use super::hub::OpeningOver;
use crate::Uuid;
use crate::address::Reads;
use crate::config::Config;
use crate::error::{Error, Result};
use crate::known::TransactionOutcome;
use crate::pool_state::{GroupTimers, PoolConfig};
use crate::statement::Statement;
use crate::transaction::TransactionOptions;

pub(super) fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// What a request was: its text up to the first space, and the bounds of a declared read.
type Received = (String, Option<(u32, i64)>);

/// The connections a server pushes its reports to.
type Listeners = Vec<Arc<Mutex<TcpStream>>>;

/// One scripted server.
struct Server {
    letter: String,
    port: u16,
    fields: Json,
    /// What it tells of itself, and the number of its newest report.
    tells: Mutex<(Option<Json>, i64)>,
    /// The server a new connection to this address reaches, where that is another.
    leads: Mutex<Option<String>>,
    listeners: Mutex<Listeners>,
    /// How many connections without a database it let in.
    watches: AtomicUsize,
    received: Mutex<Vec<Received>>,
    arrivals: Mutex<HashMap<String, usize>>,
    sessions: AtomicUsize,
    open: AtomicUsize,
    /// The highest number of connections that were signing in at once.
    signing_in: AtomicUsize,
    most_signing_in: AtomicUsize,
    /// Whether it reads and answers nothing any more.
    silent: AtomicBool,
}

/// The servers of one scenario.
pub(super) struct Play {
    kit: Arc<Json>,
    scenario: Json,
    servers: Vec<Arc<Server>>,
    over: AtomicBool,
    /// The ports of the servers that are dead.
    _dead: Vec<socket2::Socket>,
    began: Instant,
    /// What the servers saw, and when, for the report of a failure.
    seen: Mutex<Vec<String>>,
    /// What no client may send.
    wrong: Mutex<Vec<String>>,
}

/// In place of a refusal, a `Connect` nobody answers.
pub(super) const NO_ANSWER: &str = "(no answer)";
/// A `ResetSession` among the statements of a connection.
const RESET: &str = "(reset)";

fn frame(opcode: u8, body: &[u8]) -> Vec<u8> {
    let mut frame = u32::try_from(body.len() + 1).unwrap().to_le_bytes().to_vec();
    frame.push(opcode);
    frame.extend_from_slice(body);
    frame
}

struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    fn take(&mut self, n: usize) -> &'a [u8] {
        let (taken, rest) = self.0.split_at(n);
        self.0 = rest;
        taken
    }
    fn u16(&mut self) -> usize {
        usize::from(u16::from_le_bytes(self.take(2).try_into().unwrap()))
    }
    fn u32(&mut self) -> u32 {
        u32::from_le_bytes(self.take(4).try_into().unwrap())
    }
    fn text(&mut self) -> String {
        let n = self.u16();
        String::from_utf8(self.take(n).to_vec()).unwrap()
    }
}

/// A connection as its server sees it.
struct Session {
    out: Arc<Mutex<TcpStream>>,
    features: AtomicU32,
    in_transaction: AtomicBool,
    closed: AtomicBool,
    deaf: AtomicBool,
}

impl Session {
    fn write(&self, bytes: &[u8]) -> bool {
        lock(&self.out).write_all(bytes).is_ok()
    }
}

/// What a server reads, at most so many bytes of it in a second.
struct Paced(TcpStream, Option<u32>);

impl Read for Paced {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let Some(most) = self.1 else {
            return self.0.read(buf);
        };
        let some = buf.len().min(16 * 1024);
        let n = self.0.read(&mut buf[..some])?;
        std::thread::sleep(Duration::from_secs(1) * u32::try_from(n).unwrap() / most);
        Ok(n)
    }
}

impl Play {
    pub(super) fn new(kit: Arc<Json>, scenario: Json) -> Arc<Self> {
        let (mut listeners, mut dead) = (Vec::new(), Vec::new());
        let servers = scenario["servers"].as_object().unwrap().iter().map(|(letter, fields)| {
            // Nobody listens at the port of a dead server, and nobody else gets it either.
            let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
            socket.bind(&std::net::SocketAddr::from(([127, 0, 0, 1], 0)).into()).unwrap();
            let port = socket.local_addr().unwrap().as_socket().unwrap().port();
            if fields.get("dead").and_then(Json::as_bool).unwrap_or_default() {
                dead.push(socket);
                listeners.push(None);
            } else {
                if fields.get("readsBytesPerSecond").is_some() {
                    socket.set_recv_buffer_size(64 * 1024).unwrap();
                }
                socket.listen(128).unwrap();
                listeners.push(Some(TcpListener::from(socket)));
            }
            Arc::new(Server {
                letter: letter.clone(),
                port,
                fields: fields.clone(),
                tells: Mutex::new((fields.get("tells").filter(|t| !t.is_null()).cloned(), 0)),
                leads: Mutex::new(fields.get("leadsTo").map(|to| str_of(to).to_owned())),
                listeners: Mutex::default(),
                watches: AtomicUsize::new(0),
                received: Mutex::default(),
                arrivals: Mutex::default(),
                sessions: AtomicUsize::new(0),
                open: AtomicUsize::new(0),
                signing_in: AtomicUsize::new(0),
                most_signing_in: AtomicUsize::new(0),
                silent: AtomicBool::new(fields.get("silent").and_then(Json::as_bool).unwrap_or_default()),
            })
        });
        let servers: Vec<_> = servers.collect();
        let play = Arc::new(Self {
            kit,
            scenario,
            servers,
            over: AtomicBool::new(false),
            _dead: dead,
            began: Instant::now(),
            seen: Mutex::default(),
            wrong: Mutex::default(),
        });
        for (server, listener) in play.servers.iter().zip(listeners) {
            let Some(listener) = listener else {
                continue;
            };
            let (play, server) = (Arc::clone(&play), Arc::clone(server));
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    if play.over.load(Ordering::SeqCst) {
                        return;
                    }
                    let (play, server, stream) = (Arc::clone(&play), play.behind(&server), stream.unwrap());
                    std::thread::spawn(move || {
                        server.open.fetch_add(1, Ordering::SeqCst);
                        play.note(&server, "accepted");
                        play.serve(&server, &stream);
                        play.note(&server, "closed");
                        server.open.fetch_sub(1, Ordering::SeqCst);
                    });
                }
            });
        }
        play
    }

    fn complain(&self, what: String) {
        lock(&self.wrong).push(what);
    }

    /// What the client sent and may not.
    pub(super) fn wrong(&self) -> Vec<String> {
        lock(&self.wrong).clone()
    }

    /// What the servers saw, and when.
    pub(super) fn seen(&self) -> String {
        lock(&self.seen).join(", ")
    }

    /// Whether every connection is closed now.
    pub(super) fn is_quiet_now(&self) -> bool {
        self.servers.iter().all(|server| server.open.load(Ordering::SeqCst) == 0)
    }

    fn note(&self, server: &Server, what: &str) {
        lock(&self.seen).push(format!("{} {} {what}", self.began.elapsed().as_millis(), server.letter));
    }

    pub(super) fn port(&self, letter: &str) -> u16 {
        self.server(letter).port
    }

    /// How many connections with a database asked to sign in.
    pub(super) fn sessions(&self, letter: &str) -> usize {
        self.server(letter).sessions.load(Ordering::SeqCst)
    }

    /// How many connections without a database the server let in.
    pub(super) fn watches(&self, letter: &str) -> usize {
        self.server(letter).watches.load(Ordering::SeqCst)
    }

    /// Ends every connection a server let in, as one that stops does.
    pub(super) fn end_connections(&self, letter: &str) {
        for connection in std::mem::take(&mut *lock(&self.server(letter).listeners)) {
            let mut connection = lock(&connection);
            let _ = connection.write_all(&self.frame("SessionTerminated", 0));
            let _ = connection.shutdown(Shutdown::Both);
        }
    }

    /// The first words of the statements a server received.
    pub(super) fn received(&self, letter: &str) -> Vec<String> {
        lock(&self.server(letter).received).iter().map(|(word, _)| word.clone()).collect()
    }

    /// The first words of every statement all servers received, `ROLLBACK` included, in order.
    pub(super) fn statements(&self) -> Vec<String> {
        let words =
            lock(&self.seen).iter().filter_map(|seen| seen.split(' ').nth(2).map(str::to_owned)).collect::<Vec<_>>();
        words.into_iter().filter(|word| word.chars().all(char::is_uppercase)).collect()
    }

    /// The bounds of the same statements, as declared reads.
    pub(super) fn declared(&self, letter: &str) -> Vec<Option<(u32, i64)>> {
        lock(&self.server(letter).received).iter().map(|(_, read)| *read).collect()
    }

    fn server(&self, letter: &str) -> &Arc<Server> {
        self.servers.iter().find(|server| server.letter == letter).expect("a server of the scenario")
    }

    /// The server that a new connection to the address of `server` reaches.
    fn behind(&self, server: &Arc<Server>) -> Arc<Server> {
        let leads = lock(&server.leads).clone();
        Arc::clone(leads.as_deref().map_or(server, |letter| self.server(letter)))
    }

    /// The server's report as it is now, numbered anew.
    fn report(&self, server: &Server) -> Option<Vec<u8>> {
        let (fields, number) = {
            let mut tells = lock(&server.tells);
            tells.1 += 1;
            (tells.0.clone()?, tells.1)
        };
        let flags = fields["flags"].as_array().unwrap().iter().fold(0u8, |flags, name| {
            flags
                | match str_of(name) {
                    "writes" => 1,
                    "reads" => 2,
                    "staleReads" => 4,
                    "outcomes" => 8,
                    other => panic!("the flag {other}"),
                }
        });
        let every: Vec<&str> = match fields.get("servers") {
            Some(listed) => listed.as_array().unwrap().iter().map(str_of).collect(),
            None => self.servers.iter().map(|server| server.letter.as_str()).collect(),
        };
        let place = |letter: Option<&str>| {
            letter.and_then(|l| every.iter().position(|e| *e == l)).map_or(255, |i| u8::try_from(i).unwrap())
        };
        let writable = match fields.get("writable") {
            Some(letter) => letter.as_str(),
            None => (flags & 1 != 0).then_some(server.letter.as_str()),
        };
        let group = super::traces::group(fields.get("group").map_or(1, int_of));
        let mut body = group.as_bytes().to_vec();
        body.extend_from_slice(&[server.letter.as_bytes()[0], 0, 0, 0, 0, 0, 0, 1]);
        body.extend_from_slice(&number.to_le_bytes());
        body.extend_from_slice(&int_of(&fields["epoch"]).to_le_bytes());
        body.extend_from_slice(&[7; 16]);
        body.push(flags);
        let staleness = fields.get("stalenessMs").map_or(Some(0), Json::as_u64);
        body.extend_from_slice(&staleness.map_or(u32::MAX, |ms| u32::try_from(ms).unwrap()).to_le_bytes());
        let reason = fields.get("reason").map(str_of).unwrap_or_default();
        body.push(u8::try_from(reason.len()).unwrap());
        body.extend_from_slice(reason.as_bytes());
        body.extend_from_slice(&[place(Some(&server.letter)), place(writable), u8::try_from(every.len()).unwrap()]);
        for letter in every {
            body.push(1);
            body.extend_from_slice(letter.as_bytes());
            body.push(9);
            body.extend_from_slice(b"127.0.0.1");
            body.extend_from_slice(&self.server(letter).port.to_le_bytes());
            body.push(0);
        }
        Some(body)
    }

    /// Has the server take this report as its own and push it.
    fn push(&self, letter: &str, fields: &Json) {
        let server = self.server(letter);
        lock(&server.tells).0 = Some(fields.clone());
        let body = self.report(server).unwrap();
        for listener in lock(&server.listeners).iter() {
            let _ = lock(listener).write_all(&frame(0x78, &body));
        }
    }

    /// Waits until the client follows the servers that are about to change: a statement can arrive before that on a busy
    /// machine, and the client would learn of the change only as it signs in. For the time a call waits for a server at most.
    fn await_followers(&self, change: &Json) {
        let until = Instant::now() + Duration::from_millis(self.time("selectMs") / 2);
        for letter in change.as_object().unwrap().keys() {
            while lock(&self.server(letter).listeners).is_empty() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }

    pub(super) fn change(&self, change: &Json) {
        for (letter, fields) in change.as_object().unwrap() {
            self.push(letter, fields);
        }
    }

    /// A frame of the kit, answering the request `id`.
    fn frame(&self, name: &str, id: u32) -> Vec<u8> {
        let mut bytes = from_hex(self.kit["frames"][name].as_str().unwrap_or_else(|| panic!("the frame {name}")));
        if bytes[4] >= 0x80 {
            bytes[5..9].copy_from_slice(&id.to_le_bytes());
        }
        bytes
    }

    fn serve(self: &Arc<Self>, server: &Arc<Server>, stream: &TcpStream) {
        stream.set_nodelay(true).unwrap();
        let pace = server.fields.get("readsBytesPerSecond").map(|most| u32::try_from(int_of(most)).unwrap());
        let mut reader = Paced(stream.try_clone().unwrap(), pace);
        let session = Arc::new(Session {
            out: Arc::new(Mutex::new(stream.try_clone().unwrap())),
            features: AtomicU32::new(0),
            in_transaction: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            deaf: AtomicBool::new(false),
        });
        let (ask, asked) = mpsc::channel::<(u32, String, _)>();
        let worker = {
            let (play, server, session) = (Arc::clone(self), Arc::clone(server), Arc::clone(&session));
            std::thread::spawn(move || {
                for (id, mql, read) in asked {
                    // Behind a (close) it neither answers nor counts what came with the statement before.
                    if session.closed.load(Ordering::SeqCst) || server.silent.load(Ordering::SeqCst) {
                        continue;
                    }
                    let word = mql.split(' ').next().unwrap();
                    if !matches!(word, "ROLLBACK" | RESET) {
                        lock(&server.received).push((word.to_owned(), read));
                    }
                    play.answer(&server, &session, id, &mql);
                }
            })
        };
        loop {
            let mut length = [0; 4];
            if reader.read_exact(&mut length).is_err() {
                break;
            }
            let mut body = vec![0; u32::from_le_bytes(length) as usize];
            if reader.read_exact(&mut body).is_err() {
                break;
            }
            if server.silent.load(Ordering::SeqCst) {
                continue;
            }
            if !matches!(body[0], 0x60 | 0x63 | 0xA0) {
                self.note(server, &format!("{:#x}", body[0]));
            }
            let mut fields = Fields(&body[1..]);
            match body[0] {
                0x60 | 0x63 => self.connect(server, &session, &mut fields),
                // After the statements before it, whose transaction it ends.
                0x61 => ask.send((fields.u32(), RESET.to_owned(), None)).unwrap(),
                0x70 if !session.deaf.load(Ordering::SeqCst) => drop(session.write(&frame(0x71, fields.0))),
                0xA0 => {
                    let (id, flags) = (fields.u32(), fields.take(1)[0]);
                    fields.take(if flags & 0x04 != 0 { 8 } else { 0 } + if flags & 0x10 != 0 { 16 } else { 0 });
                    let read = (flags & 0x20 != 0)
                        .then(|| (fields.u32(), i64::from_le_bytes(fields.take(8).try_into().unwrap())));
                    let n = fields.u32() as usize;
                    let mql = String::from_utf8(fields.take(n).to_vec()).unwrap();
                    let word = mql.split(' ').next().unwrap().to_owned();
                    // On a server of a group, an answer says whether anything may have taken effect.
                    let follows = !str_of(&self.scenario["url"]).contains("direct=true");
                    let of_a_group = follows && lock(&server.tells).0.is_some();
                    let named = flags & 0x10 != 0 || read.is_some() || session.in_transaction.load(Ordering::SeqCst);
                    let own = matches!(word.as_str(), "BEGIN" | "COMMIT" | "ROLLBACK" | "SHOW");
                    if of_a_group && flags & 0x08 == 0 {
                        self.complain(format!("{mql} asked for no outcome"));
                    }
                    // What a batch sends at once may end its transaction on the way, so nothing in it names one.
                    if of_a_group && !named && !own && !self.sends_batches() {
                        self.complain(format!("{mql} names no transaction"));
                    }
                    if flags & 0x10 != 0 && session.in_transaction.load(Ordering::SeqCst) {
                        self.complain(format!("{mql} commits alone inside a transaction somebody left open"));
                    }
                    self.note(server, &word);
                    ask.send((id, mql, read)).unwrap();
                }
                _ => {}
            }
        }
        drop(ask);
        let _ = stream.shutdown(Shutdown::Both);
        lock(&server.listeners).retain(|listener| !Arc::ptr_eq(listener, &session.out));
        worker.join().unwrap();
    }

    fn connect(&self, server: &Server, session: &Session, fields: &mut Fields<'_>) {
        let id = fields.u32();
        fields.u16();
        let database = fields.text();
        let (_, password) = (fields.text(), fields.text());
        assert_eq!(password, "secret");
        self.note(server, if database.is_empty() { "watch" } else { "session" });
        let features = if fields.0.is_empty() { 0 } else { fields.u32() };
        session.features.store(features, Ordering::SeqCst);
        assert_eq!(features & 0x13, 0x13, "every Connect asks for StatementDrained, SessionEnded and ServerGroup");
        if let Some(late) = server.fields.get("watchAfterMs").filter(|_| database.is_empty()) {
            std::thread::sleep(Duration::from_millis(late.as_u64().unwrap()));
        }
        let refusal = if database.is_empty() {
            server.fields["refuses"].get("watch").cloned()
        } else {
            let nth = server.sessions.fetch_add(1, Ordering::SeqCst);
            if self.scenario.get("signsIn").and_then(Json::as_u64).is_some_and(|most| nth as u64 >= most) {
                return;
            }
            server.fields["refuses"].get("session").map(|refuses| match refuses.as_array() {
                Some(each) => each[nth.min(each.len() - 1)].clone(),
                None => refuses.clone(),
            })
        };
        if refusal.as_ref().and_then(Json::as_str) == Some(NO_ANSWER) {
            return;
        }
        if let Some(name) = refusal.filter(|refusal| !refusal.is_null()) {
            session.write(&self.frame(str_of(&name), id));
            return;
        }
        let now = server.signing_in.fetch_add(1, Ordering::SeqCst) + 1;
        server.most_signing_in.fetch_max(now, Ordering::SeqCst);
        let mut ok = id.to_le_bytes().to_vec();
        ok.extend_from_slice(&[0, 0, 0, 0, 1, 0, 3, 0]);
        ok.extend_from_slice(b"kit");
        // Whoever listens is told of a change after this report and never before it.
        let mut listeners = lock(&server.listeners);
        ok.extend(self.report(server).unwrap_or_default());
        let mut answer = frame(0x80, &ok);
        let ends = server.fields.get("endsSessions").filter(|_| !database.is_empty());
        if ends.is_some_and(|with| str_of(with) == "with a notice") {
            answer.extend(self.frame("SessionTerminated", 0));
        }
        session.write(&answer);
        listeners.push(Arc::clone(&session.out));
        if database.is_empty() {
            server.watches.fetch_add(1, Ordering::SeqCst);
        }
        server.signing_in.fetch_sub(1, Ordering::SeqCst);
        if ends.is_some() {
            let _ = lock(&session.out).shutdown(Shutdown::Both);
        }
    }

    /// Whether the application gives the pool a batch.
    fn sends_batches(&self) -> bool {
        let steps = self.scenario.get("run").and_then(Json::as_array);
        steps.is_some_and(|steps| steps.iter().any(|step| step.get("batch").is_some()))
    }

    /// The answer to the `nth` arrival of a statement.
    fn script(&self, server: &Server, word: &str) -> Option<Vec<Json>> {
        let own = server.fields.get("answers").and_then(|answers| answers.get(word));
        let answer = own.or_else(|| self.kit["answers"].get(word))?.as_array().unwrap().clone();
        if !answer.first().is_some_and(Json::is_array) {
            return Some(answer);
        }
        let across = self.scenario.get("countsAnswersAcross").and_then(Json::as_array);
        let counter = across.filter(|all| all.iter().any(|l| str_of(l) == server.letter));
        let counter = counter.map_or(server, |all| self.server(str_of(&all[0])));
        let nth = {
            let mut arrivals = lock(&counter.arrivals);
            let nth = arrivals.entry(word.to_owned()).or_default();
            *nth += 1;
            *nth - 1
        };
        answer[nth.min(answer.len() - 1)].as_array().cloned()
    }

    fn answer(&self, server: &Server, session: &Session, id: u32, mql: &str) {
        let word = mql.split(' ').next().unwrap();
        if word == RESET {
            session.in_transaction.store(false, Ordering::SeqCst);
            session.write(&self.frame("reset", id));
            return;
        }
        if word == "SHOW" && self.scenario.get("asksItself").is_none() && !self.is_fit(server, mql) {
            session.write(&self.frame("User/INVALID_STATEMENT, nothing in doubt", id));
            return;
        }
        let ends = matches!(word, "COMMIT" | "ROLLBACK");
        if word == "BEGIN" && session.in_transaction.swap(true, Ordering::SeqCst) {
            self.complain("a transaction began inside another".into());
        }
        if ends {
            // Before the answer, which the client's next statement may follow at once.
            session.in_transaction.store(false, Ordering::SeqCst);
        }
        for entry in self.script(server, word).unwrap_or_default() {
            if server.silent.load(Ordering::SeqCst) {
                return;
            }
            let written = match &entry {
                Json::String(name) => match name.as_str() {
                    "(close)" => {
                        session.closed.store(true, Ordering::SeqCst);
                        let _ = lock(&session.out).shutdown(Shutdown::Both);
                        return;
                    }
                    "(deaf)" => {
                        session.deaf.store(true, Ordering::SeqCst);
                        true
                    }
                    "(silent)" => {
                        server.silent.store(true, Ordering::SeqCst);
                        return;
                    }
                    name if name.contains("STATEMENT_DRAINED") && session.features.load(Ordering::SeqCst) & 1 == 0 => {
                        true
                    }
                    "done" => {
                        let inside = session.in_transaction.load(Ordering::SeqCst) && !ends;
                        session.write(
                            &self.frame(if inside { "done, in the transaction" } else { "done, no transaction" }, id),
                        )
                    }
                    name => session.write(&self.frame(name, id)),
                },
                Json::Object(entry) => {
                    if let Some(report) = entry.get("push") {
                        self.push(&server.letter, report);
                    }
                    if let Some(change) = entry.get("change") {
                        self.await_followers(change);
                        self.change(change);
                    }
                    if let Some(ms) = entry.get("waitMs") {
                        std::thread::sleep(Duration::from_millis(ms.as_u64().unwrap()));
                    }
                    match entry.get("frame") {
                        Some(name) => {
                            let one = self.frame(str_of(name), id);
                            let times = usize::try_from(int_of(&entry["times"])).unwrap();
                            let some = one.repeat(times.min(1000));
                            (0..times.div_ceil(1000)).all(|_| session.write(&some))
                        }
                        None => true,
                    }
                }
                other => panic!("the entry {other}"),
            };
            if !written {
                break;
            }
        }
    }

    /// Whether a question about a transaction asks for the right one, with an age and a wait that fit.
    fn is_fit(&self, server: &Server, mql: &str) -> bool {
        let quoted: Vec<&str> = mql.split('\'').collect();
        let needs_no_wait = server.fields.get("needsNoWait").and_then(Json::as_bool).unwrap_or_default();
        let (id, age, given, wait) = match quoted.as_slice() {
            [_, id, age, given, wait, waited, _] => (id, age, given, Some((wait, waited))),
            [_, id, age, given, _] if needs_no_wait => (id, age, given, None),
            _ => return false,
        };
        let ms = |text: &str| {
            text.strip_suffix("ms")
                .map(|n| n.parse::<u64>().unwrap())
                .or_else(|| text.strip_suffix('s').map(|n| n.parse::<u64>().unwrap() * 1000))
        };
        let least = server.fields.get("leastAgeMs").and_then(Json::as_u64).unwrap_or(1);
        let settle = self.time("settleMs");
        *id == "0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13"
            && age.trim() == "OPTION(AGE"
            && ms(given).is_some_and(|age| age >= least)
            && wait.is_none_or(|(word, waited)| {
                word.trim() == ", WAIT" && ms(waited).is_some_and(|wait| wait <= settle.min(5000))
            })
    }

    /// A time of the scenario's client in milliseconds, the kit's unless the scenario has its own.
    fn time(&self, name: &str) -> u64 {
        let own = self.scenario.get("times").and_then(|times| times.get(name));
        own.unwrap_or(&self.kit["times"][name]).as_u64().unwrap()
    }

    /// The configuration of the scenario's pool.
    pub(super) fn config(&self) -> PoolConfig {
        self.config_for(str_of(&self.scenario["url"]))
    }

    /// The same for another URL, where `{a}` is the address of the server `a`.
    pub(super) fn config_for(&self, url: &str) -> PoolConfig {
        let mut url = url.to_owned();
        for server in &self.servers {
            url = url.replace(&format!("{{{}}}", server.letter), &format!("127.0.0.1:{}", server.port));
        }
        let ms = |name: &str| Duration::from_millis(self.time(name));
        let whole = |name: &str| self.time(name);
        let own_writes = self.scenario.get("ownWrites").and_then(Json::as_bool).unwrap_or(true);
        let config = Config::parse(&url)
            .unwrap()
            .with_select_timeout(ms("selectMs"))
            .with_cancel_grace(self.kit["times"].get("graceMs").map_or(Duration::from_millis(300), |_| ms("graceMs")));
        let mut config = PoolConfig::new(config).with_settle_timeout(ms("settleMs")).with_own_writes(own_writes);
        config.timers = GroupTimers {
            rules: Timers {
                heartbeat: whole("heartbeatMs"),
                check_gap: whole("checkGapMs"),
                down_first: whole("downFirstMs"),
                down_most: whole("downMostMs"),
                refused: whole("refusedMs"),
                ..Timers::default()
            },
            liveness: ms("heartbeatMs"),
            silence: ms("pongMs"),
            short_silence: ms("shortPongMs"),
            check: ms("checkMs"),
            sign_in: ms("signInMs"),
        };
        config
    }

    /// Whether every connection to every server is closed, waited for up to half a minute.
    pub(super) fn is_quiet(&self) -> bool {
        let until = Instant::now() + Duration::from_secs(30);
        while Instant::now() < until {
            if self.is_quiet_now() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }
}

/// What a call gave.
pub(super) struct Given {
    pub(super) error: Option<Error>,
    pub(super) rows: usize,
    pub(super) runs: usize,
}

pub(super) fn outcome(error: Option<&Error>) -> String {
    match error {
        None => "success".into(),
        Some(Error::TransactionOutcomeUnknown(unknown)) => {
            assert_eq!(unknown.transaction_id().to_string().len(), 36);
            "unknown".into()
        }
        Some(Error::Connection(_)) => "connection".into(),
        Some(Error::Cancelled(_)) => "cancelled".into(),
        Some(Error::Refused(refusal)) if refusal.message.contains("closed") => format!("refused: {}", refusal.message),
        Some(Error::Refused(_)) => "refused".into(),
        Some(Error::NoServer(none)) => none.code().into(),
        Some(error) => match error.server_error() {
            Some(server) => format!("{}/{}", server.class().as_str(), server.code()),
            None => format!("{error:?}"),
        },
    }
}

/// One of the two APIs.
/// An error of an application's own, which says where the client's came from.
#[derive(Debug)]
pub(super) struct Placed(pub(super) &'static str, pub(super) Error);

impl From<Error> for Placed {
    fn from(error: Error) -> Self {
        Self("nowhere", error)
    }
}

impl std::fmt::Display for Placed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.0, self.1)
    }
}

impl std::error::Error for Placed {}

pub(super) trait Client: Sized + Sync {
    const NAME: &'static str;
    /// How often a test that looks for a race is repeated.
    const ROUNDS: u64;
    type Lease: Send + Sync;
    fn open(config: PoolConfig) -> Self;
    fn execute(&self, statement: Statement, cancel: Option<Duration>) -> Given;
    fn query(&self, statement: Statement, pause: Duration) -> Given {
        self.query_until(statement, pause, None)
    }
    /// The same, which its caller cancels after a while.
    fn query_until(&self, statement: Statement, pause: Duration, cancel: Option<Duration>) -> Given;
    /// Runs the statements in a transaction function, which its caller cancels after a while.
    fn transaction(&self, statements: &[String], cancel: Option<Duration>) -> Given {
        self.transaction_with(TransactionOptions::default(), statements, cancel)
    }
    fn transaction_with(&self, options: TransactionOptions, statements: &[String], cancel: Option<Duration>) -> Given;
    /// A transaction function whose statements succeed and which then fails with this error.
    fn transaction_failing(&self, statements: &[&str], error: &(dyn Fn() -> Error + Sync)) -> Given;
    /// A transaction function of one statement, whose failure it tells as one from `place`.
    fn transaction_telling(&self, statement: &str, place: &'static str) -> std::result::Result<(), Placed>;
    fn batch(&self, statements: &[&str]) -> Result<()> {
        self.batch_on(false, statements.iter().map(|text| Statement::new(*text)).collect(), None)
    }
    /// Runs a batch on the pool or on a lease of the caller's, who gives up on it after a while: by dropping its future, or by
    /// a timeout of its statements in the blocking API.
    fn batch_on(&self, lease: bool, statements: Vec<Statement>, cancel: Option<Duration>) -> Result<()>;
    fn outcome_of(&self, transaction: Uuid, age: Option<Duration>) -> Result<TransactionOutcome>;
    /// Runs statements on one lease and gives it back.
    fn on_a_lease(&self, statements: Vec<Statement>);
    fn hold(&self) -> Self::Lease;
    fn give_back(&self, lease: Self::Lease);
    /// Whether the system holds little of what the lease's connection wrote and it has not sent.
    fn has_little_unsent(&self, lease: &Self::Lease) -> bool;
    /// Runs a statement on a lease, beside others.
    fn runs_on(&self, lease: &Self::Lease, text: &str) -> Given;
    /// Reads so many rows of a query and drops the rest.
    fn leave_after(&self, statement: Statement, rows: usize) -> Given;
    /// Runs a query on a lease for reading.
    fn on_a_read_lease(&self, reads: Reads, text: &str);
    /// Has the pool's timers panic once.
    fn trip(&self);
    fn is_tripped(&self) -> bool;
    /// Has `then` run once when the next opening for a call is over.
    fn when_opening_is_over(&self, then: OpeningOver);
    /// Everything the pool shows of itself.
    fn shown(&self) -> String;
    /// Has this many calls run at once and says how each ended.
    fn many(&self, calls: usize) -> Vec<String>;
    /// Closes the pool in the background.
    fn start_close(&self);
    fn position(&self) -> Option<String>;
    fn writable(&self) -> Option<String>;
    fn close(self);
}

pub(super) struct Async(tokio::runtime::Runtime, crate::Pool);

impl Client for Async {
    const NAME: &'static str = "async";
    const ROUNDS: u64 = 100;
    type Lease = crate::Lease;

    fn open(config: PoolConfig) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let pool = runtime.block_on(async { crate::Pool::with_config(config).unwrap() });
        Self(runtime, pool)
    }

    fn execute(&self, statement: Statement, cancel: Option<Duration>) -> Given {
        let ran = self.0.block_on(async {
            let run = self.1.execute(statement);
            match cancel {
                Some(after) => tokio::time::timeout(after, run).await,
                None => Ok(run.await),
            }
        });
        let error = match ran {
            Ok(ran) => ran.err(),
            Err(_) => Some(cancelled()),
        };
        Given { error, rows: 0, runs: 0 }
    }

    fn query_until(&self, statement: Statement, pause: Duration, cancel: Option<Duration>) -> Given {
        let mut given = Given { error: None, rows: 0, runs: 0 };
        let reading = async {
            match self.1.query(statement).await {
                Ok(mut rows) => {
                    while let Some(row) = rows.next().await {
                        match row {
                            Ok(_) => given.rows += 1,
                            Err(e) => given.error = Some(e),
                        }
                        if given.rows == 1 && !pause.is_zero() {
                            tokio::time::sleep(pause).await;
                        }
                    }
                }
                Err(e) => given.error = Some(e),
            }
        };
        let over = self.0.block_on(async {
            if let Some(after) = cancel {
                return tokio::time::timeout(after, reading).await.is_err();
            }
            reading.await;
            false
        });
        if over {
            given.error = Some(cancelled());
        }
        given
    }

    fn leave_after(&self, statement: Statement, rows: usize) -> Given {
        self.0.block_on(async {
            let mut reading = self.1.query(statement).await.unwrap();
            for _ in 0..rows {
                reading.next().await.unwrap().unwrap();
            }
        });
        Given { error: None, rows, runs: 0 }
    }

    fn transaction_with(&self, options: TransactionOptions, statements: &[String], cancel: Option<Duration>) -> Given {
        let runs = Cell::new(0);
        let run = self.1.transaction(options, async |tx: &crate::Transaction<'_>| {
            runs.set(runs.get() + 1);
            for statement in statements {
                tx.execute(statement.as_str()).await?;
            }
            Ok::<_, Error>(runs.get())
        });
        let ran = self.0.block_on(async {
            match cancel {
                Some(after) => tokio::time::timeout(after, run).await.unwrap_or_else(|_| Err(cancelled())),
                None => run.await,
            }
        });
        let runs = runs.get();
        if let Ok(value) = &ran {
            assert_eq!(*value, runs, "the value of another run");
        }
        Given { error: ran.err(), rows: 0, runs }
    }

    fn position(&self) -> Option<String> {
        self.1.position().map(|position| position.to_string())
    }

    fn writable(&self) -> Option<String> {
        self.1.servers().iter().find(|s| s.takes_writes()).and_then(|s| s.id().map(str::to_owned))
    }

    fn transaction_failing(&self, statements: &[&str], error: &(dyn Fn() -> Error + Sync)) -> Given {
        let runs = Cell::new(0);
        let ran =
            self.0.block_on(self.1.transaction(TransactionOptions::default(), async |tx: &crate::Transaction<'_>| {
                runs.set(runs.get() + 1);
                for statement in statements {
                    tx.execute(*statement).await?;
                }
                Err::<(), _>(error())
            }));
        Given { error: ran.err(), rows: 0, runs: runs.get() }
    }

    fn transaction_telling(&self, statement: &str, place: &'static str) -> std::result::Result<(), Placed> {
        self.0.block_on(self.1.transaction(TransactionOptions::default(), async |tx: &crate::Transaction<'_>| {
            tx.execute(statement).await.map(drop).map_err(|error| Placed(place, error))
        }))
    }

    fn batch_on(&self, lease: bool, statements: Vec<Statement>, cancel: Option<Duration>) -> Result<()> {
        let run = async {
            if !lease {
                return self.1.batch(statements).await.map(drop);
            }
            let lease = self.1.acquire().await?;
            let ran = lease.batch(statements).await.map(drop);
            lease.release().await;
            ran
        };
        self.0.block_on(async {
            match cancel {
                Some(after) => tokio::time::timeout(after, run).await.unwrap_or_else(|_| Err(cancelled())),
                None => run.await,
            }
        })
    }

    fn outcome_of(&self, transaction: Uuid, age: Option<Duration>) -> Result<TransactionOutcome> {
        self.0.block_on(self.1.transaction_outcome(transaction, age))
    }

    fn on_a_lease(&self, statements: Vec<Statement>) {
        self.0.block_on(async {
            let lease = self.1.acquire().await.unwrap();
            for statement in statements {
                let _ = lease.execute(statement).await;
            }
            lease.release().await;
        });
    }

    fn hold(&self) -> crate::Lease {
        self.0.block_on(self.1.acquire()).unwrap()
    }

    fn on_a_read_lease(&self, reads: Reads, text: &str) {
        self.0.block_on(async {
            let lease = self.1.acquire_read(reads).await.unwrap();
            let mut rows = lease.query(text).await.unwrap();
            while let Some(row) = rows.next().await {
                row.unwrap();
            }
            drop(rows);
            lease.release().await;
        });
    }

    fn trip(&self) {
        self.1.hub().trips.store(true, Ordering::SeqCst);
    }

    fn is_tripped(&self) -> bool {
        self.1.hub().trips.load(Ordering::SeqCst)
    }

    fn when_opening_is_over(&self, then: OpeningOver) {
        *lock(&self.1.hub().opening_over) = Some(then);
    }

    fn shown(&self) -> String {
        let pool = &self.1;
        let servers = pool.servers();
        let texts: Vec<String> = servers.iter().map(ToString::to_string).collect();
        format!("{pool:?} {:?} {:?} {servers:?} {texts:?}", pool.config(), pool.stats())
    }

    fn runs_on(&self, lease: &crate::Lease, text: &str) -> Given {
        Given { error: self.0.block_on(lease.execute(text)).err(), rows: 0, runs: 0 }
    }

    fn has_little_unsent(&self, lease: &crate::Lease) -> bool {
        lease.conn().has_little_unsent()
    }

    fn give_back(&self, lease: crate::Lease) {
        self.0.block_on(lease.release());
    }

    fn many(&self, calls: usize) -> Vec<String> {
        let calls: Vec<_> = (0..calls)
            .map(|_| {
                let pool = self.1.clone();
                self.0.spawn(async move { outcome(pool.execute("WORK").await.err().as_ref()) })
            })
            .collect();
        let ended = async {
            let mut ended = Vec::new();
            for call in calls {
                ended.push(match tokio::time::timeout(Duration::from_secs(20), call).await {
                    Ok(text) => text.unwrap(),
                    Err(_) => "it never ended".into(),
                });
            }
            ended
        };
        self.0.block_on(ended)
    }

    fn start_close(&self) {
        let pool = self.1.clone();
        self.0.spawn(async move { pool.close().await });
    }

    fn close(self) {
        self.0.block_on(self.1.close());
    }
}

pub(super) struct Blocking(crate::blocking::Pool);

impl Client for Blocking {
    const NAME: &'static str = "blocking";
    const ROUNDS: u64 = 25;
    type Lease = crate::blocking::Lease;

    fn open(config: PoolConfig) -> Self {
        Self(crate::blocking::Pool::with_config(config).unwrap())
    }

    fn execute(&self, statement: Statement, cancel: Option<Duration>) -> Given {
        let statement = match cancel {
            Some(after) => statement.with_timeout(after),
            None => statement,
        };
        Given { error: self.0.execute(statement).err(), rows: 0, runs: 0 }
    }

    fn query_until(&self, statement: Statement, pause: Duration, cancel: Option<Duration>) -> Given {
        let mut given = Given { error: None, rows: 0, runs: 0 };
        let statement = match cancel {
            Some(after) => statement.with_timeout(after),
            None => statement,
        };
        match self.0.query(statement) {
            Ok(rows) => {
                for row in rows {
                    match row {
                        Ok(_) => given.rows += 1,
                        Err(e) => given.error = Some(e),
                    }
                    if given.rows == 1 {
                        std::thread::sleep(pause);
                    }
                }
            }
            Err(e) => given.error = Some(e),
        }
        given
    }

    fn transaction_with(&self, options: TransactionOptions, statements: &[String], cancel: Option<Duration>) -> Given {
        let mut runs = 0;
        let options = cancel.map_or(options, |after| options.with_timeout(after));
        let ran = self.0.transaction(options, |tx| {
            runs += 1;
            for statement in statements {
                tx.execute(statement.as_str())?;
            }
            Ok::<_, Error>(runs)
        });
        Given { error: ran.err(), rows: 0, runs }
    }

    fn position(&self) -> Option<String> {
        self.0.position().map(|position| position.to_string())
    }

    fn writable(&self) -> Option<String> {
        self.0.servers().iter().find(|s| s.takes_writes()).and_then(|s| s.id().map(str::to_owned))
    }

    fn transaction_failing(&self, statements: &[&str], error: &(dyn Fn() -> Error + Sync)) -> Given {
        let mut runs = 0;
        let ran = self.0.transaction(TransactionOptions::default(), |tx| {
            runs += 1;
            for statement in statements {
                tx.execute(*statement)?;
            }
            Err::<(), _>(error())
        });
        Given { error: ran.err(), rows: 0, runs }
    }

    fn transaction_telling(&self, statement: &str, place: &'static str) -> std::result::Result<(), Placed> {
        self.0.transaction(TransactionOptions::default(), |tx| {
            tx.execute(statement).map(drop).map_err(|error| Placed(place, error))
        })
    }

    fn batch_on(&self, lease: bool, statements: Vec<Statement>, cancel: Option<Duration>) -> Result<()> {
        let statements = statements.into_iter().map(|statement| match cancel {
            Some(after) => statement.with_timeout(after),
            None => statement,
        });
        if !lease {
            return self.0.batch(statements).map(drop);
        }
        let lease = self.0.acquire()?;
        let ran = lease.batch(statements).map(drop);
        lease.release();
        ran
    }

    fn outcome_of(&self, transaction: Uuid, age: Option<Duration>) -> Result<TransactionOutcome> {
        self.0.transaction_outcome(transaction, age)
    }

    fn on_a_lease(&self, statements: Vec<Statement>) {
        let lease = self.0.acquire().unwrap();
        for statement in statements {
            let _ = lease.execute(statement);
        }
        lease.release();
    }

    fn hold(&self) -> crate::blocking::Lease {
        self.0.acquire().unwrap()
    }

    fn on_a_read_lease(&self, reads: Reads, text: &str) {
        let lease = self.0.acquire_read(reads).unwrap();
        for row in lease.query(text).unwrap() {
            row.unwrap();
        }
        lease.release();
    }

    fn trip(&self) {
        self.0.hub().trips.store(true, Ordering::SeqCst);
    }

    fn is_tripped(&self) -> bool {
        self.0.hub().trips.load(Ordering::SeqCst)
    }

    fn when_opening_is_over(&self, then: OpeningOver) {
        *lock(&self.0.hub().opening_over) = Some(then);
    }

    fn shown(&self) -> String {
        let pool = &self.0;
        let servers = pool.servers();
        let texts: Vec<String> = servers.iter().map(ToString::to_string).collect();
        format!("{pool:?} {:?} {:?} {servers:?} {texts:?}", pool.config(), pool.stats())
    }

    fn runs_on(&self, lease: &crate::blocking::Lease, text: &str) -> Given {
        Given { error: lease.execute(text).err(), rows: 0, runs: 0 }
    }

    fn leave_after(&self, statement: Statement, rows: usize) -> Given {
        let mut reading = self.0.query(statement).unwrap();
        for _ in 0..rows {
            reading.next().unwrap().unwrap();
        }
        Given { error: None, rows, runs: 0 }
    }

    fn has_little_unsent(&self, lease: &crate::blocking::Lease) -> bool {
        lease.conn().has_little_unsent()
    }

    fn give_back(&self, lease: crate::blocking::Lease) {
        lease.release();
    }

    fn many(&self, calls: usize) -> Vec<String> {
        let (done, ended) = mpsc::channel();
        for _ in 0..calls {
            let (pool, done) = (self.0.clone(), done.clone());
            std::thread::spawn(move || done.send(outcome(pool.execute("WORK").err().as_ref())));
        }
        let end = Instant::now() + Duration::from_secs(20);
        (0..calls)
            .map(|_| {
                let left = end.saturating_duration_since(Instant::now());
                ended.recv_timeout(left).unwrap_or_else(|_| "it never ended".into())
            })
            .collect()
    }

    fn start_close(&self) {
        let pool = self.0.clone();
        std::thread::spawn(move || pool.close());
    }

    fn close(self) {
        self.0.close();
    }
}

fn cancelled() -> Error {
    Error::Cancelled(crate::error::Cancelled {
        reason: crate::error::CancelReason::Abandoned,
        sent: true,
        server: None,
        session_state: None,
    })
}

fn routed(text: &str, read: Option<&Json>) -> Statement {
    let mut statement = Statement::new(text);
    let Some(read) = read else {
        return statement;
    };
    if let Some(reads) = read.get("reads") {
        statement = statement.with_reads(match str_of(reads) {
            "writable" => Reads::Writable,
            "prefer-writable" => Reads::PreferWritable,
            "read-only" => Reads::ReadOnly,
            "prefer-read-only" => Reads::PreferReadOnly,
            "nearest" => Reads::Nearest,
            other => panic!("the reads {other}"),
        });
    }
    if let Some(ms) = read.get("stalenessMs") {
        statement = statement.with_staleness(Duration::from_millis(ms.as_u64().unwrap()));
    }
    if let Some(after) = read.get("after") {
        statement = statement.with_after(str_of(after));
    }
    statement
}

/// Has the whole process stand still, its timers and its reading too.
#[cfg(unix)]
fn stand_still(time: Duration) {
    let me = std::process::id();
    let script = format!("kill -STOP {me}; sleep {}; kill -CONT {me}", time.as_secs_f64());
    assert!(std::process::Command::new("sh").args(["-c", &script]).status().unwrap().success());
}

/// The steps of a scenario as they are run.
struct Steps<'a, C> {
    play: &'a Arc<Play>,
    client: &'a C,
    /// The transaction whose outcome a step left unknown.
    unknown: Mutex<Option<Uuid>>,
    wrong: Mutex<Vec<String>>,
}

impl<C: Client> Steps<'_, C> {
    /// Has the application do what the step says, and returns what a call gave it, and the answer to a question.
    fn act(&self, at: &str, step: &Json) -> (Option<Given>, Option<&'static str>) {
        let client = self.client;
        let ms = |name: &str| step.get(name).and_then(Json::as_u64).map(Duration::from_millis);
        let texts = |list: &Json| list.as_array().unwrap().iter().map(|s| str_of(s).to_owned()).collect::<Vec<_>>();
        let read = step.get("read");
        let given = if let Some(text) = step.get("execute") {
            let mut statement = routed(str_of(text), read);
            if let Some(bytes) = step.get("parameterBytes") {
                statement = statement.bind("Big", &"x".repeat(usize::try_from(int_of(bytes)).unwrap()));
            }
            client.execute(statement, ms("cancelAfterMs"))
        } else if let Some(text) = step.get("query") {
            let statement = routed(str_of(text), read);
            match step.get("leaveAfterRows") {
                Some(rows) => client.leave_after(statement, usize::try_from(int_of(rows)).unwrap()),
                None => client.query_until(statement, ms("pauseMs").unwrap_or_default(), ms("cancelAfterMs")),
            }
        } else if let Some(statements) = step.get("transaction") {
            client.transaction(&texts(statements), ms("cancelAfterMs"))
        } else if let Some(statements) = step.get("batch") {
            let texts = texts(statements);
            let given = client.batch(&texts.iter().map(String::as_str).collect::<Vec<_>>());
            Given { error: given.err(), rows: 0, runs: 0 }
        } else if let Some(statements) = step.get("lease") {
            client.on_a_lease(texts(statements).into_iter().map(Statement::new).collect());
            return (None, None);
        } else if let Some(asked) = step.get("transactionOutcome") {
            let transaction = lock(&self.unknown).expect("a step before left an outcome unknown");
            let answer = client.outcome_of(transaction, asked["ageMs"].as_u64().map(Duration::from_millis));
            let word = answer.as_ref().ok().map(|answer| match answer {
                TransactionOutcome::Committed(_) => "committed",
                TransactionOutcome::NotCommitted => "not-committed",
                TransactionOutcome::Running => "running",
                TransactionOutcome::Unknown(_) => "unknown",
            });
            return (Some(Given { error: answer.err(), rows: 0, runs: 0 }), word);
        } else if let Some(steps) = step.get("together") {
            std::thread::scope(|scope| {
                for (one, step) in steps.as_array().unwrap().iter().enumerate() {
                    scope.spawn(move || self.run(&format!("{at}, the one at {one}"), step));
                }
            });
            return (None, None);
        } else if let Some(leads) = step.get("leads") {
            for (address, to) in leads.as_object().unwrap() {
                *lock(&self.play.server(address).leads) = Some(str_of(to).to_owned());
            }
            return (None, None);
        } else if let Some(change) = step.get("change") {
            self.play.change(change);
            return (None, None);
        } else {
            panic!("the step {step}");
        };
        (Some(given), None)
    }

    fn run(&self, at: &str, step: &Json) {
        let during = step.get("during").cloned().map(|during| {
            let play = Arc::clone(self.play);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(during["afterMs"].as_u64().unwrap()));
                if let Some(change) = during.get("change") {
                    play.change(change);
                }
                #[cfg(unix)]
                if let Some(time) = during.get("standStillMs") {
                    stand_still(Duration::from_millis(time.as_u64().unwrap()));
                }
            })
        });
        let started = Instant::now();
        let (given, answer) = self.act(at, step);
        let took = started.elapsed();
        if let Some(during) = during {
            during.join().unwrap();
        }
        let then = &step["then"];
        let check = |what: &str, got: Json, want: &Json| {
            if got != *want {
                lock(&self.wrong).push(format!("step {at}: {what} is {got} and not {want}"));
            }
        };
        if let Some(given) = &given {
            if let Some(want) = then.get("outcome") {
                let got = outcome(given.error.as_ref());
                // Any error, where clients report the same end in different ways.
                let failed = want == "failed" && given.error.is_some();
                check("the outcome", if failed { want.clone() } else { got.into() }, want);
            }
            if let Some(want) = then.get("rows") {
                check("the number of rows", given.rows.into(), want);
            }
            if let Some(want) = then.get("runs") {
                check("the number of runs", given.runs.into(), want);
            }
            if let Some(want) = then.get("answer") {
                check("the answer", answer.into(), want);
            }
            if let Some(error) = &given.error {
                assert!(!format!("{error} {error:?}").contains("secret"), "{error:?}");
                if let Error::TransactionOutcomeUnknown(unknown) = error {
                    *lock(&self.unknown) = Some(unknown.transaction_id());
                }
            }
        }
        if let Some(want) = then.get("position") {
            check("the position", self.client.position().into(), want);
        }
        if let Some(want) = then.get("writable") {
            let until = Instant::now() + Duration::from_secs(1);
            while self.client.writable().as_deref() != want.as_str() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
            check("the server that takes writes", self.client.writable().into(), want);
        }
        let bound = |name: &str| step.get(name).and_then(Json::as_u64).map(Duration::from_millis);
        if let Some(within) = bound("withinMs").filter(|within| took > *within) {
            lock(&self.wrong).push(format!("step {at}: it took {took:?} and not {within:?}"));
        }
        if let Some(least) = bound("atLeastMs").filter(|least| took < *least) {
            lock(&self.wrong).push(format!("step {at}: it took {took:?} and not at least {least:?}"));
        }
    }
}

/// Plays one scenario and says what went wrong.
fn play<C: Client>(kit: &Arc<Json>, scenario: &Json) -> Result<(), String> {
    let play = Play::new(Arc::clone(kit), scenario.clone());
    let client = C::open(play.config());
    let steps = Steps { play: &play, client: &client, unknown: Mutex::default(), wrong: Mutex::default() };
    for (at, step) in scenario["run"].as_array().unwrap().iter().enumerate() {
        steps.run(&at.to_string(), step);
    }
    let mut wrong = steps.wrong.into_inner().unwrap();
    client.close();
    if !play.is_quiet() {
        wrong.push("a connection is open after the pool closed".into());
    }
    let received = |letters: &str| {
        let mut all = Vec::new();
        for letter in letters.split(" or ") {
            all.extend(lock(&play.server(letter).received).clone());
        }
        all
    };
    let then = |name: &str| scenario["then"].get(name).and_then(Json::as_object).into_iter().flatten();
    for (letters, want) in then("received") {
        let got = Json::from(received(letters).into_iter().map(|(word, _)| word).collect::<Vec<_>>());
        if got != *want {
            wrong.push(format!("{letters} received {got} and not {want}"));
        }
    }
    for (letters, most) in then("atMost") {
        let got = received(letters).len();
        if got as u64 > most.as_u64().unwrap() {
            wrong.push(format!("{letters} received {got} statements and not at most {most}"));
        }
    }
    for (letters, want) in then("declared") {
        let got: Vec<_> = received(letters).into_iter().map(|(_, read)| read).collect();
        let bounds = |read: &Json| {
            let position = |read: &Json| read["minPosition"].as_i64().unwrap_or(-1);
            read.is_object().then(|| (u32::try_from(int_of(&read["maxStalenessMs"])).unwrap(), position(read)))
        };
        let want: Vec<_> = want.as_array().unwrap().iter().map(bounds).collect();
        if got != want {
            wrong.push(format!("{letters} was sent {got:?} and not {want:?}"));
        }
    }
    for server in &play.servers {
        let most = server.most_signing_in.load(Ordering::SeqCst);
        if most > 3 {
            wrong.push(format!("{} was signed in to by {most} at once", server.letter));
        }
    }
    play.over.store(true, Ordering::SeqCst);
    for server in &play.servers {
        drop(TcpStream::connect(("127.0.0.1", server.port)));
    }
    wrong.extend(play.wrong());
    if wrong.is_empty() { Ok(()) } else { Err(format!("{}\n    [{}]", wrong.join("; "), play.seen())) }
}

/// Plays a scenario in which the process stands still in a process of its own, for the other tests do not.
#[cfg(unix)]
fn play_apart<C: Client>(name: &str) -> Result<(), String> {
    let test = format!("groups::scenarios::every_scenario_passes_in_the_{}_api", C::NAME);
    let mut process = std::process::Command::new(std::env::current_exe().unwrap());
    let ran = process.args([&test, "--exact"]).env("SCENARIO", name).env(APART, "1").output().unwrap();
    let said = String::from_utf8_lossy(&ran.stdout);
    if ran.status.success() && said.contains("1 passed") { Ok(()) } else { Err(said.into_owned()) }
}

#[cfg(not(unix))]
fn play_apart<C: Client>(_: &str) -> Result<(), String> {
    // The player cannot hold its own process there, and the kit lets it pass the scenario over.
    Ok(())
}

/// Runs `play` and says by how much, at worst, the machine woke a thread too late meanwhile. The kit's times are a few
/// milliseconds, so a scenario says nothing about the client when the machine does not keep them.
fn with_lateness<T>(play: impl FnOnce() -> T) -> (T, Duration) {
    let over = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let watch = scope.spawn(|| {
            let (nap, mut worst) = (Duration::from_millis(1), Duration::ZERO);
            while !over.load(Ordering::SeqCst) {
                let began = Instant::now();
                std::thread::sleep(nap);
                worst = worst.max(began.elapsed().saturating_sub(nap));
            }
            worst
        });
        let played = play();
        over.store(true, Ordering::SeqCst);
        (played, watch.join().unwrap())
    })
}

/// Set in a process that plays one scenario alone.
const APART: &str = "MNEMIC_SCENARIO_APART";

fn play_all<C: Client>() {
    let _alone = super::faults::undisturbed();
    let kit = Arc::new(mnemic_kit::read("groups.json"));
    let only = std::env::var("SCENARIO").ok();
    let mut scenarios: Vec<Json> = kit["scenarios"].as_array().unwrap().clone();
    assert_eq!(scenarios.len(), 94, "the scenarios of the kit");
    // A function that is given a connection without a transaction: this client offers none.
    scenarios.retain(|scenario| scenario["run"].as_array().unwrap().iter().all(|step| step.get("function").is_none()));
    let count = scenarios.len();
    assert_eq!(count, 92, "every other scenario is for this client");
    let apart = std::env::var_os(APART).is_some();
    // The first scenario of a process that runs in an emulator pays for the translation of the code, which no time of the
    // kit allows for.
    let _ = play::<C>(&kit, &scenarios[0]);
    let next = AtomicUsize::new(0);
    let failed = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                while let Some(scenario) = scenarios.get(next.fetch_add(1, Ordering::SeqCst)) {
                    let name = str_of(&scenario["name"]);
                    if only.as_ref().is_some_and(|only| !name.contains(only.as_str())) {
                        continue;
                    }
                    let stands_still = scenario.to_string().contains("standStillMs") && !apart;
                    let once = || {
                        let (done, played) = mpsc::channel();
                        let (kit, scenario) = (Arc::clone(&kit), scenario.clone());
                        std::thread::spawn(move || {
                            done.send(if stands_still {
                                play_apart::<C>(str_of(&scenario["name"]))
                            } else {
                                play::<C>(&kit, &scenario)
                            })
                        });
                        played.recv_timeout(Duration::from_secs(60)).unwrap_or_else(|e| {
                            Err(match e {
                                mpsc::RecvTimeoutError::Timeout => "it hangs".into(),
                                mpsc::RecvTimeoutError::Disconnected => "it panicked".into(),
                            })
                        })
                    };
                    let (mut played, mut late) = with_lateness(once);
                    for _ in 0..4 {
                        if played.as_ref().err().is_none_or(|wrong| wrong == "it hangs")
                            || late < Duration::from_millis(3)
                        {
                            break;
                        }
                        eprintln!("{name}, {}: the machine was {late:?} late, played again: {played:?}", C::NAME);
                        (played, late) = with_lateness(once);
                    }
                    if let Err(wrong) = played {
                        lock(&failed).push(format!("{name}: {wrong}"));
                    }
                }
            });
        }
    });
    let failed = failed.into_inner().unwrap();
    assert!(failed.is_empty(), "{} of {count} scenarios failed, {}:\n{}", failed.len(), C::NAME, failed.join("\n"));
}

#[test]
fn every_scenario_passes_in_the_async_api() {
    play_all::<Async>();
}

#[test]
fn every_scenario_passes_in_the_blocking_api() {
    play_all::<Blocking>();
}
