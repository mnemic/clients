// SPDX-License-Identifier: Apache-2.0

//! The blocking API, over `std::net` and rustls's synchronous connection, with no async runtime behind it: a
//! [`Connection`], its [`Rows`] and [`Subscription`]s, transactions and batches, and a [`Pool`].
//!
//! Each connection has one reader thread, which reads the socket, feeds the core and runs the timers (request
//! timeouts, the cancellation grace and the heartbeat); callers write their own requests, so writes never wait for
//! reads. TLS runs on a `rustls::ClientConnection` the reader and the writers share under a lock held only to encrypt
//! or decrypt, never across a socket call, so one thread can read while another writes.

use std::borrow::Cow;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, TryLockError, mpsc};
use std::task::Poll;
use std::time::{Duration, Instant};

use mnemic_protocol::{ExecuteMql, ResultSchema, ServerReport, SessionState, SubscriptionKind};

use crate::address::Reads;
use crate::config::{Config, Opening, hold_little_unsent, tune};
use crate::decode::Row;
use crate::error::{ConnectionError, Error, RequestOutcome, Result};
use crate::groups::hub::Stop;
use crate::notification::Notification;
use crate::outcome::Outcome;
use crate::pool_state::Hold;
use crate::session::{CarryOut, Session, Started, Terminal, Witness};
use crate::statement::Statement;
use crate::telemetry::{Operation, Recording, Telemetry, leading_keyword};
use crate::tls;
use crate::transaction::Sender;

mod pool;
mod tx;

pub use pool::{Lease, Pool};
pub use tx::{Transaction, TransactionRows};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The socket, and TLS when it runs.
struct Io {
    socket: TcpStream,
    tls: Option<Mutex<rustls::ClientConnection>>,
    /// Held while bytes are taken from the session and written, so they reach the socket in the order taken.
    write_lock: Mutex<()>,
    /// Whether the system was told to hold little of what has not left.
    bounded: AtomicBool,
}

/// The bytes written at once: a server that takes no more of a long statement is noticed between two pieces.
const PIECE: usize = 64 * 1024;

impl Io {
    /// Writes plaintext: encrypted under the TLS lock, written to the socket without it. `leaving` is called after each
    /// piece but the last.
    fn write(&self, data: &[u8], leaving: impl Fn()) -> io::Result<()> {
        let send = |data: &[u8]| {
            for (i, piece) in data.chunks(PIECE).enumerate() {
                if i > 0 {
                    leaving();
                }
                (&self.socket).write_all(piece)?;
            }
            Ok(())
        };
        match &self.tls {
            None => send(data),
            Some(tls) => {
                let mut records = Vec::with_capacity(data.len() + 64);
                {
                    let mut tls = lock(tls);
                    tls.writer().write_all(data)?;
                    while tls.wants_write() {
                        tls.write_tls(&mut records)?;
                    }
                }
                send(&records)
            }
        }
    }

    /// Writes the TLS records the connection wants to send on its own, such as alerts and key updates.
    fn write_pending_tls(&self) -> io::Result<()> {
        self.write(&[], || {})
    }

    /// Decrypts bytes read from the socket, returning the plaintext and whether the stream ended; `data` empty is
    /// the end of the TCP stream.
    fn decrypt(&self, data: &[u8], plain: &mut Vec<u8>) -> io::Result<(bool, bool)> {
        let Some(tls) = &self.tls else {
            plain.extend_from_slice(data);
            return Ok((data.is_empty(), false));
        };
        let mut tls = lock(tls);
        let mut input = data;
        let mut ended = false;
        let mut chunk = [0u8; 16 * 1024];
        loop {
            // An empty read hands rustls the end of the TCP stream.
            tls.read_tls(&mut input)?;
            tls.process_new_packets().map_err(io::Error::other)?;
            // The plaintext is taken after each batch of records, so its buffer never fills.
            loop {
                match tls.reader().read(&mut chunk) {
                    Ok(0) => {
                        ended = true;
                        break;
                    }
                    Ok(n) => plain.extend_from_slice(&chunk[..n]),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    // The end of the stream at a frame boundary is the close, with or without a close_notify.
                    Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                        ended = true;
                        break;
                    }
                    Err(e) => return Err(e),
                }
            }
            if input.is_empty() || ended {
                break;
            }
        }
        Ok((ended || data.is_empty(), tls.wants_write()))
    }

    /// Ends the client's side: a TLS `close_notify` when TLS runs, then the end of the TCP stream both ways.
    fn shutdown(&self) {
        let writing = self.write_lock.try_lock();
        // A thread that writes to a server which reads no more is freed by the end of the socket, and by nothing else.
        if let (Ok(_), Some(tls)) = (&writing, &self.tls) {
            let _ = self.socket.set_write_timeout(Some(Duration::from_secs(1)));
            let mut records = Vec::new();
            {
                let mut tls = lock(tls);
                tls.send_close_notify();
                while tls.wants_write() {
                    if tls.write_tls(&mut records).is_err() {
                        break;
                    }
                }
            }
            let _ = (&self.socket).write_all(&records);
        }
        let _ = self.socket.shutdown(Shutdown::Both);
    }
}

pub(crate) struct Inner {
    session: Mutex<Session>,
    /// Signalled whenever the session changed: an answer arrived, a buffer has room, the connection stopped.
    changed: Condvar,
    io: Io,
    host: String,
    port: u16,
    /// The bound database, empty for a server-level connection.
    database: String,
    telemetry: Option<Arc<dyn Telemetry>>,
    /// Where a query of its own goes, and how old its data may be.
    reads: (Reads, Option<Duration>),
    /// Who is told what the connection reads.
    witness: Option<Arc<dyn Witness>>,
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, Session> {
        lock(&self.session)
    }

    /// The attributes of an operation on this connection.
    pub(crate) fn operation<'a>(
        &'a self,
        name: Option<Cow<'a, str>>,
        batch_size: Option<usize>,
        text: Option<Cow<'a, str>>,
    ) -> Operation<'a> {
        Operation {
            name,
            batch_size,
            namespace: (!mnemic_protocol::is_blank(&self.database)).then_some(self.database.as_str()),
            server_address: &self.host,
            server_port: self.port,
            text,
        }
    }

    /// Starts recording one statement as an operation, when the connection reports to a telemetry implementation.
    pub(crate) fn record(&self, text: &str) -> Recording {
        Recording::start(self.telemetry.as_ref(), || {
            self.operation(leading_keyword(text).map(Cow::Borrowed), None, Some(Cow::Borrowed(text)))
        })
    }

    /// Runs `f` on the session, tells every waiting thread, and writes what it produced.
    fn with<R>(&self, f: impl FnOnce(&mut Session, Instant) -> R) -> R {
        self.with_writer(f, Self::flush)
    }

    /// [`with`](Self::with) for the reader thread, which never waits for a thread that writes: it alone notices that the
    /// server takes no more bytes.
    fn read_with<R>(&self, f: impl FnOnce(&mut Session, Instant) -> R) -> R {
        self.with_writer(f, Self::flush_or_leave)
    }

    fn with_writer<R>(&self, f: impl FnOnce(&mut Session, Instant) -> R, flush: impl FnOnce(&Self)) -> R {
        let (result, write, after) = {
            let mut session = self.lock();
            let result = f(&mut session, Instant::now());
            let (session, after) = self.tell(session);
            (result, session.core().has_outgoing(), after)
        };
        self.changed.notify_all();
        if write {
            flush(self);
        }
        carry_out(after);
        result
    }

    /// Has the session ask with a Ping whether its server is there, without waiting for a thread that writes: that one, or
    /// the reader, sends it.
    fn ask_whether_there(&self, awaiting: bool, within: Option<Duration>) {
        let after = {
            let mut session = self.lock();
            session.probe(awaiting, within, Instant::now());
            self.tell(session).1
        };
        self.changed.notify_all();
        self.flush_or_leave();
        carry_out(after);
    }

    /// Tells the handler of statement answers what the session has for it, without the lock, and the witness what it read,
    /// before anyone else sees it. The caller carries the second out once the lock is gone.
    fn tell<'a>(
        &'a self,
        mut session: MutexGuard<'a, Session>,
    ) -> (MutexGuard<'a, Session>, Option<Arc<dyn CarryOut>>) {
        let witnessed = |session: &mut Session| {
            let notices = session.take_notices();
            if notices.is_empty() { None } else { self.witness.as_ref()?.told(notices) }
        };
        while let Some((token, handler, answer)) = session.take_telling() {
            let after = witnessed(&mut session);
            drop(session);
            carry_out(after);
            self.changed.notify_all();
            handler.call(&answer);
            session = self.lock();
            session.told(token, Instant::now());
        }
        let after = witnessed(&mut session);
        (session, after)
    }

    /// Writes whatever the session holds to write, in order.
    fn flush(&self) {
        let guard = lock(&self.io.write_lock);
        self.flush_held(&guard);
        drop(guard);
        self.flush_or_leave();
    }

    /// [`flush`](Self::flush) that leaves the bytes to a thread that is writing, which looks for more once it is done.
    fn flush_or_leave(&self) {
        while self.lock().core().has_outgoing() {
            let guard = match self.io.write_lock.try_lock() {
                Ok(guard) => guard,
                Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
                Err(TryLockError::WouldBlock) => return,
            };
            self.flush_held(&guard);
        }
    }

    /// [`flush`](Self::flush) with the lock of the writers held.
    fn flush_held(&self, _guard: &MutexGuard<'_, ()>) {
        let (out, counts) = {
            let mut session = self.lock();
            (session.take_outgoing(), session.counts_silence())
        };
        if out.is_empty() {
            return;
        }
        if counts && !self.io.bounded.swap(true, Ordering::Relaxed) {
            hold_little_unsent(&socket2::SockRef::from(&self.io.socket));
        }
        let written = self.io.write(&out, || self.lock().leaving(Instant::now()));
        let after = {
            let mut session = self.lock();
            match written {
                Ok(()) => session.sent(Instant::now()),
                Err(e) => session.lost(e, Instant::now()),
            }
            self.tell(session).1
        };
        self.changed.notify_all();
        carry_out(after);
    }

    /// Waits until `poll` is ready, or until `deadline`. A waiting thread runs the timers that fall due while it
    /// waits, as the reader thread does, so a request's timeout is kept to the moment.
    fn wait<T>(&self, deadline: Option<Instant>, mut poll: impl FnMut(&mut Session) -> Poll<T>) -> Option<T> {
        let mut session = self.lock();
        loop {
            if let Poll::Ready(value) = poll(&mut session) {
                let resume = session.take_resume();
                drop(session);
                if resume {
                    self.changed.notify_all();
                }
                return Some(value);
            }
            let now = Instant::now();
            if deadline.is_some_and(|at| at <= now) {
                return None;
            }
            if session.next_deadline().is_some_and(|at| at <= now) {
                session.on_timer(now);
                let (session_after, after) = self.tell(session);
                drop(session_after);
                carry_out(after);
                self.changed.notify_all();
                self.flush_or_leave();
                session = self.lock();
                continue;
            }
            let until = [deadline, session.next_deadline(), Some(now + Duration::from_secs(1))]
                .into_iter()
                .flatten()
                .min()
                .unwrap_or(now);
            let wait = until.saturating_duration_since(now).max(Duration::from_millis(1));
            session = self.changed.wait_timeout(session, wait).unwrap_or_else(PoisonError::into_inner).0;
        }
    }
}

/// Does what the witness left to do, with no lock held.
fn carry_out(after: Option<Arc<dyn CarryOut>>) {
    if let Some(after) = after {
        after.carry_out();
    }
}

/// How long the reader thread may block in one read: until the next timer, at most a second, so a close is seen.
fn read_timeout(next: Option<Instant>, now: Instant) -> Duration {
    next.map_or(Duration::from_secs(1), |at| at.saturating_duration_since(now))
        .clamp(Duration::from_millis(1), Duration::from_secs(1))
}

fn read_loop(inner: &Inner, mut socket: TcpStream) {
    let mut raw = vec![0u8; 64 * 1024];
    let mut plain = Vec::with_capacity(64 * 1024);
    loop {
        let (stopped, held, next) = inner.read_with(|s, now| {
            s.on_timer(now);
            s.process(now);
            (s.is_stopped(), s.is_paused() || s.saw_end(), s.next_deadline())
        });
        if stopped {
            break;
        }
        if held {
            // Reading stops while a result's unread rows fill its buffer, so the server waits for a slow reader.
            let session = inner.lock();
            if session.is_paused() || session.saw_end() {
                let wait = read_timeout(next, Instant::now());
                drop(inner.changed.wait_timeout(session, wait).unwrap_or_else(PoisonError::into_inner));
            }
            continue;
        }
        if socket.set_read_timeout(Some(read_timeout(next, Instant::now()))).is_err() {
            inner.read_with(|s, now| s.lost(io::Error::other("the socket refused a read timeout"), now));
            break;
        }
        let read = match socket.read(&mut raw) {
            Ok(n) => n,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(e) => {
                inner.read_with(|s, now| s.lost(e, now));
                break;
            }
        };
        plain.clear();
        match inner.io.decrypt(&raw[..read], &mut plain) {
            Ok((ended, wants_write)) => {
                inner.read_with(|s, now| {
                    if !plain.is_empty() {
                        s.receive(&plain, now);
                    }
                    if ended {
                        s.end_of_stream(now);
                    }
                });
                if wants_write {
                    let _guard = lock(&inner.io.write_lock);
                    if let Err(e) = inner.io.write_pending_tls() {
                        inner.read_with(|s, now| s.lost(e, now));
                    }
                }
            }
            Err(e) => inner.read_with(|s, now| s.lost(e, now)),
        }
    }
    inner.io.shutdown();
    inner.changed.notify_all();
}

/// How a host's name is looked up: the system's resolver, through the standard library, which takes no timeout.
type Lookup = fn(&str, u16) -> io::Result<Vec<SocketAddr>>;

/// How one address is tried, within a share of the time left.
type Attempt = fn(&SocketAddr, Duration) -> io::Result<TcpStream>;

fn system_lookup(host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    (host, port).to_socket_addrs().map(Iterator::collect)
}

/// The addresses of `host`: an address literal as itself, with no lookup, and a name through `lookup` on a thread of
/// its own, waited for until `deadline`, since the standard library's resolver takes no timeout. `None` when the
/// deadline passes first; the lookup's thread then finishes on its own and its answer is dropped.
fn resolve(host: &str, port: u16, deadline: Instant, lookup: Lookup) -> Option<io::Result<Vec<SocketAddr>>> {
    if let Ok(address) = host.parse::<IpAddr>() {
        return Some(Ok(vec![SocketAddr::new(address, port)]));
    }
    let (answer, answered) = mpsc::sync_channel(1);
    let name = host.to_owned();
    let spawned = std::thread::Builder::new().name("mnemic-resolver".into()).spawn(move || {
        // The caller may have stopped waiting, so nobody may receive the answer.
        let _ = answer.send(lookup(&name, port));
    });
    if let Err(e) = spawned {
        return Some(Err(e));
    }
    match answered.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(addresses) => Some(addresses),
        Err(mpsc::RecvTimeoutError::Timeout) => None,
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Some(Err(io::Error::other("the lookup's thread ended without an answer")))
        }
    }
}

/// Resolves the host and races the addresses it resolves to, as RFC 8305 (Happy Eyeballs v2) has it: the families
/// interleaved, each attempt on a thread of its own, the next started when the last fails or `ATTEMPT_DELAY` after it
/// started, and the first to connect kept, all within `deadline`, the connect timeout's end (`conventions.md#defaults`);
/// past it the connection fails as that timeout, as the async API's does. An attempt that connects once the race is
/// decided finds nobody to hand its connection to, and closes it.
fn dial(config: &Config, deadline: Instant, stop: &Stop) -> Result<TcpStream> {
    dial_with(config, deadline, system_lookup, TcpStream::connect_timeout, stop)
}

fn dial_with(config: &Config, deadline: Instant, lookup: Lookup, attempt: Attempt, stop: &Stop) -> Result<TcpStream> {
    let (host, port) = (config.host.as_str(), config.port);
    let missed = || timed_out(config, "the TCP connection", config.connect_timeout);
    let addresses = resolve(host, port, deadline, lookup).ok_or_else(missed)?.map_err(|e| {
        Error::Connection(
            ConnectionError::new(format!("the host {host} does not resolve"), RequestOutcome::NotSent).with_source(e),
        )
    })?;
    let addresses = crate::race::interleave(addresses);
    let (outcome, outcomes) = mpsc::channel::<io::Result<TcpStream>>();
    let given_up = outcome.clone();
    stop.on_raise(move || drop(given_up.send(Err(io::ErrorKind::Interrupted.into()))));
    let mut last = None;
    let mut started = 0;
    let mut running = 0usize;
    let mut next_start = Instant::now();
    loop {
        let now = Instant::now();
        if now >= deadline || stop.is_raised() {
            return Err(missed());
        }
        if started < addresses.len() && (running == 0 || now >= next_start) {
            let address = addresses[started];
            started += 1;
            let left = deadline.saturating_duration_since(now);
            let sender = outcome.clone();
            match std::thread::Builder::new().name("mnemic-connect".into()).spawn(move || {
                // Once the race is decided nobody receives, and the connection drops, closed.
                let _ = sender.send(attempt(&address, left));
            }) {
                Ok(_) => {
                    running += 1;
                    next_start = now + crate::race::ATTEMPT_DELAY;
                }
                Err(e) => {
                    last = Some(e);
                    next_start = now;
                }
            }
            continue;
        }
        if running == 0 {
            break;
        }
        let wake = if started < addresses.len() { next_start.min(deadline) } else { deadline };
        match outcomes.recv_timeout(wake.saturating_duration_since(Instant::now())) {
            Ok(Ok(stream)) => return Ok(stream),
            Ok(Err(e)) => {
                running = running.saturating_sub(1);
                last = Some(e);
                // A failed attempt starts the next at once.
                next_start = Instant::now();
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    if Instant::now() >= deadline {
        return Err(missed());
    }
    let error =
        ConnectionError::new(format!("no address of {host}:{port} accepted the connection"), RequestOutcome::NotSent);
    Err(Error::Connection(match last {
        Some(e) => error.with_source(e),
        None => error,
    }))
}

fn timed_out(config: &Config, what: &str, bound: Duration) -> Error {
    Error::Connection(
        ConnectionError::new(
            format!("{what} to {}:{} did not finish within {bound:?}", config.host, config.port),
            RequestOutcome::NotSent,
        )
        .timed_out(),
    )
}

/// A `Connect` that failed without its answer is a connection failure: it has no committed outcome, so nothing of
/// it is unknown (`connection.md#connect`).
fn connect_failure(error: Error) -> Error {
    match error {
        Error::Connection(mut c) => {
            c.outcome = RequestOutcome::NotSent;
            Error::Connection(c)
        }
        Error::Protocol(mut p) => {
            p.outcome = Some(RequestOutcome::NotSent);
            Error::Protocol(p)
        }
        other => other,
    }
}

/// Runs the TLS handshake on the socket within the deadline.
fn handshake(config: &Config, socket: &TcpStream, deadline: Instant) -> Result<rustls::ClientConnection> {
    let refused = |e: io::Error| tls::handshake_error(&config.host, config.port, e);
    let mut tls = rustls::ClientConnection::new(tls::client_config(config)?, tls::server_name(&config.host)?)
        .map_err(|e| refused(io::Error::other(e)))?;
    tls.set_buffer_limit(None);
    while tls.is_handshaking() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(timed_out(config, "the TLS handshake", config.tls_handshake_timeout));
        }
        socket.set_read_timeout(Some(left)).map_err(refused)?;
        socket.set_write_timeout(Some(left)).map_err(refused)?;
        match tls.complete_io(&mut &*socket) {
            Ok(_) => {}
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                return Err(timed_out(config, "the TLS handshake", config.tls_handshake_timeout));
            }
            Err(e) => return Err(refused(e)),
        }
    }
    socket.set_write_timeout(None).map_err(refused)?;
    Ok(tls)
}

/// Closes the connection when the last handle to it, a [`Connection`], its [`Rows`] or a [`Subscription`], is
/// dropped.
pub(crate) struct Handle {
    pub(crate) inner: Arc<Inner>,
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.inner.with(|s, now| s.close(None, now));
        self.inner.io.shutdown();
    }
}

/// A blocking connection to a Mnemic server. A `Connection` is a handle: clones share one connection, which
/// pipelines the requests of every thread within its pending window and runs them in the order they were sent, as
/// the server runs them. Dropping the last handle, and the last [`Rows`] or [`Subscription`] read from it, closes
/// it.
#[derive(Clone)]
pub struct Connection {
    pub(crate) handle: Arc<Handle>,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let inner = &self.handle.inner;
        f.debug_struct("Connection")
            .field("host", &inner.host)
            .field("port", &inner.port)
            .field("database", &inner.database)
            .finish_non_exhaustive()
    }
}

impl Connection {
    /// Opens a connection to the server a URL names (`tcp://` or `tcps://`, read by [`Config::parse`]).
    pub fn connect(url: &str) -> Result<Self> {
        Self::connect_with(&Config::parse(url)?)
    }

    /// Opens a connection as a configuration says: the TCP connection to each address the host resolves to until
    /// one accepts, TLS for `tcps://`, and the `Connect`, all within the connect timeout.
    ///
    /// With several addresses, or a server that tells of its server group, it chooses the server its
    /// [`Config::with_reads`] asks for, the one that takes writes by default, and stays on it
    /// (`server-groups.md#connect-to-several-servers`).
    pub fn connect_with(config: &Config) -> Result<Self> {
        config.check()?;
        if config.is_direct() {
            let reads = Opening { reads: config.reads(), staleness: config.staleness(), ..Opening::default() };
            return Self::open(&config.at(&config.addresses()[0], reads), None, &Stop::default(), None);
        }
        pool::connect_one(config)
    }

    /// Opens a connection to the one server of the configuration, which tells `witness` what it reads. It fails once `stop`
    /// is raised, and at `until`.
    pub(crate) fn open(
        config: &Config,
        witness: Option<Arc<dyn Witness>>,
        stop: &Stop,
        until: Option<Instant>,
    ) -> Result<Self> {
        let within = |bound: Duration| {
            let own = Instant::now() + bound;
            until.map_or(own, |until| own.min(until))
        };
        if config.tls {
            // Refuses a TLS setup it cannot make before any socket opens.
            tls::client_config(config)?;
            tls::server_name(&config.host)?;
        }
        let deadline = within(config.connect_timeout);
        let socket = dial(config, deadline, stop)?;
        if let Ok(socket) = socket.try_clone() {
            stop.on_raise(move || drop(socket.shutdown(Shutdown::Both)));
        }
        tune(&socket2::SockRef::from(&socket));
        let tls = if config.tls {
            let own = within(config.tls_handshake_timeout);
            Some(Mutex::new(handshake(config, &socket, if config.opening.together { deadline } else { own })?))
        } else {
            None
        };
        let reader = socket.try_clone().map_err(|e| {
            Error::Connection(
                ConnectionError::new("the socket could not be shared", RequestOutcome::NotSent).with_source(e),
            )
        })?;
        let inner = Arc::new(Inner {
            session: Mutex::new(Session::new(config, Instant::now())),
            changed: Condvar::new(),
            io: Io { socket, tls, write_lock: Mutex::new(()), bounded: AtomicBool::new(false) },
            host: config.host.clone(),
            port: config.port,
            // A blank database is none: the connection is a server-level one.
            database: if config.is_server_level() { String::new() } else { config.database.clone() },
            telemetry: config.telemetry.clone(),
            reads: (config.opening.reads, config.opening.staleness),
            witness,
        });
        let thread_inner = Arc::clone(&inner);
        std::thread::Builder::new()
            .name("mnemic-reader".into())
            .spawn(move || read_loop(&thread_inner, reader))
            .map_err(|e| {
                Error::Connection(
                    ConnectionError::new("the reader thread did not start", RequestOutcome::NotSent).with_source(e),
                )
            })?;
        let handle = Arc::new(Handle { inner });
        let id = handle.inner.with(|s, _| s.connect(&config.connect()))?;
        let deadline = within(config.connect_answer_timeout);
        match handle.inner.wait(Some(deadline), |s| s.poll_answer(id, None)) {
            Some(Ok(_)) => Ok(Self { handle }),
            Some(Err(e)) => Err(connect_failure(e)),
            None => Err(timed_out(config, "the Connect's answer", config.connect_answer_timeout)),
        }
    }

    #[cfg(all(test, feature = "tokio", feature = "blocking"))]
    pub(crate) fn has_little_unsent(&self) -> bool {
        self.inner().io.bounded.load(Ordering::Relaxed)
    }

    pub(crate) fn inner(&self) -> &Arc<Inner> {
        &self.handle.inner
    }

    /// Sends a statement and returns once its answer began: rows that stream as they arrive, or, for a statement
    /// answered without rows, rows with no schema whose [`Rows::outcome`] is its outcome.
    pub fn query(&self, statement: impl Into<Statement>) -> Result<Rows> {
        let statement = statement.into();
        let recording = self.inner().record(statement.text());
        self.query_recorded(&statement, recording, None)
    }

    /// Sends a statement and returns its whole answer, its rows read and kept.
    pub fn execute(&self, statement: impl Into<Statement>) -> Result<Outcome> {
        let statement = statement.into();
        let recording = self.inner().record(statement.text());
        self.execute_recorded(&statement, recording, &Sender::Application { collected: true })
    }

    /// Runs a statement whose operation is already being recorded, keeping `hold` alive until its answer ends.
    pub(crate) fn query_recorded(
        &self,
        statement: &Statement,
        mut recording: Recording,
        hold: Option<Hold>,
    ) -> Result<Rows> {
        let id = self.send_recorded(statement, &mut recording, &Sender::Application { collected: false })?;
        self.rows_of(id, recording, hold)
    }

    /// What a statement is sent as: one of a transaction as it is, and any other as the read it declares.
    fn request_of(&self, statement: &Statement, sender: &Sender) -> Result<ExecuteMql> {
        let Sender::Application { collected } = sender else {
            return statement.check_inside().and_then(|()| statement.request());
        };
        let shared = self.inner();
        let session = shared.lock();
        statement.on_session(!collected, shared.reads, session.core().server_report(), &shared.database)
    }

    /// What the server told last of its group.
    pub(crate) fn server_report(&self) -> Option<Arc<ServerReport>> {
        self.inner().lock().core().server_report().cloned().map(Arc::new)
    }

    /// Sends a statement whose operation is being recorded and returns its identifier, or the refusal of a statement
    /// the client never sends, for what it holds or because the connection takes no more requests, which ends the
    /// record. The statement of a transaction settles its failure into the transaction's record, `watch`.
    pub(crate) fn send_recorded(
        &self,
        statement: &Statement,
        recording: &mut Recording,
        sender: &Sender,
    ) -> Result<u32> {
        let sent = self
            .request_of(statement, sender)
            .and_then(|request| self.inner().with(|s, now| s.execute(&request, statement.timeout(), now, sender)));
        if let Err(e) = &sent {
            recording.end(Some(e));
        }
        sent
    }

    /// The rows of a request already sent, once its answer began.
    pub(crate) fn rows_of(&self, id: u32, mut recording: Recording, hold: Option<Hold>) -> Result<Rows> {
        let started = self
            .inner()
            .wait(None, |s| s.poll_answer(id, None))
            .unwrap_or_else(|| Err(Error::connection("the answer did not arrive", RequestOutcome::Unknown)));
        let rows = |schema, outcome: Option<Outcome>, recording, hold| Rows {
            handle: Arc::clone(&self.handle),
            id,
            done: outcome.is_some(),
            first: None,
            schema,
            outcome,
            count: 0,
            handed_out: false,
            recording,
            hold,
        };
        match started {
            Ok(Started::Rows(schema)) => Ok(rows(Some(schema), None, recording, hold)),
            Ok(Started::Done(Terminal::Ok(ok, position))) => {
                recording.end(None);
                Ok(rows(None, Some(Outcome::from_ok(ok, position)), Recording::none(), None))
            }
            Ok(Started::Done(_)) => {
                let e = Error::connection("the statement was answered as no statement is", RequestOutcome::Unknown);
                recording.end(Some(&e));
                Err(e)
            }
            Err(e) => {
                recording.end(Some(&e));
                Err(e)
            }
        }
    }

    /// Runs a statement whose operation is already being recorded, reading its whole answer.
    pub(crate) fn execute_recorded(
        &self,
        statement: &Statement,
        mut recording: Recording,
        sender: &Sender,
    ) -> Result<Outcome> {
        let id = self.send_recorded(statement, &mut recording, sender)?;
        self.rows_of(id, recording, None)?.into_outcome()
    }

    /// [`execute_recorded`](Self::execute_recorded), or `None` when the whole answer did not come by `until`.
    pub(crate) fn execute_until(
        &self,
        statement: &Statement,
        mut recording: Recording,
        sender: &Sender,
        until: Instant,
    ) -> Option<Result<Outcome>> {
        let id = match self.send_recorded(statement, &mut recording, sender) {
            Ok(id) => id,
            Err(refused) => return Some(Err(refused)),
        };
        if self
            .inner()
            .wait(Some(until), |s| if s.has_answered(id) { Poll::Ready(()) } else { Poll::Pending })
            .is_none()
        {
            self.inner().with(|s, now| s.abandon(id, now));
            return None;
        }
        Some(self.rows_of(id, recording, None).and_then(Rows::into_outcome))
    }

    /// Runs a statement of the client's own, such as `COMMIT` inside a batch, which no operation records.
    pub(crate) fn execute_unrecorded(&self, request: &ExecuteMql, sender: &Sender) -> Result<Outcome> {
        let id = self.inner().with(|s, now| s.execute(request, None, now, sender))?;
        self.rows_of(id, Recording::none(), None)?.into_outcome()
    }

    /// Runs one of the client's own transaction statements, recorded as an operation of its own.
    pub(crate) fn execute_plain(&self, mql: &str, sender: &Sender) -> Result<Outcome> {
        self.execute_recorded(&Statement::new(mql), self.inner().record(mql), sender)
    }

    /// Sends a statement nobody awaits, whose answer is read and dropped.
    pub(crate) fn execute_detached(&self, mql: &str) {
        let request = crate::transaction::plain(mql);
        let _ = self.inner().with(|s, now| s.execute_detached(&request, now));
    }

    /// Runs a `SUBSCRIBE` statement and returns its subscription, which delivers the notifications the server sends
    /// for it from its `MqlOk` on. Any other statement is refused before it is sent.
    pub fn subscribe(&self, statement: impl Into<Statement>) -> Result<Subscription> {
        let statement = statement.into();
        let recording = self.inner().record(statement.text());
        self.subscribe_recorded(&statement, recording, None)
    }

    pub(crate) fn subscribe_recorded(
        &self,
        statement: &Statement,
        mut recording: Recording,
        hold: Option<Hold>,
    ) -> Result<Subscription> {
        let made = self.make_subscription(statement);
        recording.end(made.as_ref().err());
        let (id, kind) = made?;
        Ok(Subscription { handle: Arc::clone(&self.handle), id, kind, done: false, hold })
    }

    fn make_subscription(&self, statement: &Statement) -> Result<(String, SubscriptionKind)> {
        statement.check_subscribe()?;
        let request = statement.request()?;
        let id = self.inner().with(|s, now| s.subscribe(&request, statement.timeout(), now))?;
        let answered = self
            .inner()
            .wait(None, |s| s.poll_answer(id, None))
            .unwrap_or_else(|| Err(Error::connection("the answer did not arrive", RequestOutcome::Unknown)))?;
        match answered {
            Started::Done(Terminal::Ok(ok, _)) => match ok.subscription {
                Some(made) => Ok((made.id, made.kind)),
                None => {
                    Err(Error::connection("the SUBSCRIBE was answered without a subscription", RequestOutcome::Unknown))
                }
            },
            _ => Err(Error::connection("the SUBSCRIBE was answered with rows", RequestOutcome::Unknown)),
        }
    }

    /// Closes the connection at once, failing what awaits its answer for `reason`.
    pub(crate) fn abort(&self, reason: &str) {
        self.inner().with(|s, now| s.close(Some(reason), now));
        self.inner().io.shutdown();
    }

    /// Whether the connection may go to another holder.
    pub(crate) fn is_reusable(&self) -> bool {
        self.inner().lock().is_reusable()
    }

    /// The requests awaiting their answers that a caller still reads.
    pub(crate) fn awaited_requests(&self) -> usize {
        self.inner().lock().awaited_requests()
    }

    /// Waits up to `bound` for every request given up on to end, reporting whether they did.
    pub(crate) fn settle(&self, bound: Duration) -> bool {
        self.inner().wait(Some(Instant::now() + bound), |s| s.poll_idle(None)).is_some()
    }

    /// Sends a Ping and returns the time its Pong took.
    pub fn ping(&self) -> Result<Duration> {
        let token = self.inner().with(super::session::Session::ping)?;
        self.inner()
            .wait(None, |s| s.poll_ping(token, None))
            .unwrap_or_else(|| Err(Error::connection("the Pong did not arrive", RequestOutcome::Unknown)))
    }

    /// Returns the session to the state a successful `Connect` leaves, without authenticating again
    /// (`connection.md#resetsession`): it rolls back a transaction or a migration, ends subscriptions and clears what
    /// `SET` changed, and returns the bound database's schema level. A reset the server refuses closes the
    /// connection.
    pub fn reset(&self) -> Result<i32> {
        self.reset_within(None)
    }

    /// A reset whose answer must arrive by `deadline`; one that does not closes the connection, since the session
    /// cannot be reused then.
    pub(crate) fn reset_within(&self, deadline: Option<Instant>) -> Result<i32> {
        let id = self.inner().with(|s, _| s.reset())?;
        match self.inner().wait(deadline, |s| s.poll_answer(id, None)) {
            Some(Ok(Started::Done(Terminal::Reset(ok)))) => Ok(ok.schema_level),
            Some(Err(e)) => Err(e),
            Some(Ok(_)) => Err(Error::connection("the reset was answered as no reset is", RequestOutcome::Unknown)),
            None => {
                self.abort("the session's reset did not answer in time");
                Err(Error::Connection(
                    ConnectionError::new("the session's reset did not answer in time", RequestOutcome::Unknown)
                        .timed_out(),
                ))
            }
        }
    }

    /// A Ping whose Pong must arrive by `deadline`.
    pub(crate) fn ping_within(&self, deadline: Instant) -> Result<Duration> {
        let token = self.inner().with(super::session::Session::ping)?;
        if let Some(result) = self.inner().wait(Some(deadline), |s| s.poll_ping(token, None)) {
            return result;
        }
        self.inner().with(|s, _| s.forget_ping(token));
        Err(Error::Connection(
            ConnectionError::new("the Pong did not arrive in time", RequestOutcome::Unknown).timed_out(),
        ))
    }

    /// Closes the connection for every handle: requests still awaiting their answers fail, subscriptions end, and it
    /// takes no more.
    pub fn close(&self) -> Result<()> {
        self.inner().with(|s, now| s.close(None, now));
        self.inner().io.shutdown();
        Ok(())
    }

    /// Whether the connection still serves requests.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.inner().lock().is_open()
    }

    /// The bound database's schema level, as the server last reported it.
    #[must_use]
    pub fn schema_level(&self) -> i32 {
        self.inner().lock().core().schema_level()
    }

    /// The server's release, for diagnostics only.
    #[must_use]
    pub fn server_version(&self) -> String {
        self.inner().lock().core().server_version().to_owned()
    }

    /// The session state the last terminal answer reported.
    #[must_use]
    pub fn session_state(&self) -> SessionState {
        self.inner().lock().session_state()
    }

    /// Whether any answer since the `Connect` reported session state.
    #[must_use]
    pub fn holds_session_state(&self) -> bool {
        self.inner().lock().core().holds_session_state()
    }

    /// When the server last sent a frame.
    #[must_use]
    pub fn last_received(&self) -> Instant {
        self.inner().lock().last_received()
    }

    /// The database the connection is bound to; empty for a server-level connection.
    #[must_use]
    pub fn database(&self) -> &str {
        &self.inner().database
    }
}

/// A statement's rows, read as they arrive. The connection holds at most its row buffer of rows unread, and stops
/// reading the socket while the buffer is full, so a slow reader makes the server wait. Dropping the rows before they
/// ran out cancels the rest of the answer and drops its rows as they arrive. An error that ends the answer is the
/// last item.
pub struct Rows {
    handle: Arc<Handle>,
    id: u32,
    schema: Option<Arc<ResultSchema>>,
    outcome: Option<Outcome>,
    count: u64,
    done: bool,
    /// Whether the pool's call that made them returned them.
    handed_out: bool,
    /// The first row, read before the rows were handed over.
    first: Option<Row>,
    recording: Recording,
    /// Dropped after the answer is abandoned, so a lease it holds is given back with nothing of it in flight.
    hold: Option<Hold>,
}

impl std::fmt::Debug for Rows {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rows").field("schema", &self.schema).field("count", &self.count).finish_non_exhaustive()
    }
}

impl Rows {
    /// The schema the rows are laid out by; `None` for a statement answered without rows.
    #[must_use]
    pub fn schema(&self) -> Option<&Arc<ResultSchema>> {
        self.schema.as_ref()
    }

    /// The answer's outcome, once the rows ran out.
    #[must_use]
    pub fn outcome(&self) -> Option<&Outcome> {
        self.outcome.as_ref()
    }

    /// Reads the first row, or the end of an answer without one, which a failure before may still replace.
    pub(crate) fn read_first(&mut self) -> Result<()> {
        self.first = self.next().transpose()?;
        Ok(())
    }

    /// These rows, which their pool's call returns.
    pub(crate) fn handed_out(mut self) -> Self {
        self.handed_out = true;
        self
    }

    /// Reads every row left into the outcome.
    pub(crate) fn into_outcome(mut self) -> Result<Outcome> {
        let read = self.by_ref().collect::<Result<Vec<_>>>()?;
        let mut outcome =
            self.outcome.take().ok_or_else(|| Error::connection("the answer has no end", RequestOutcome::Unknown))?;
        outcome.rows = read;
        Ok(outcome)
    }

    fn finish(&mut self, error: Option<&Error>) {
        self.done = true;
        self.recording.end(error);
        if let (true, Some(hold), Some(error)) = (self.handed_out, &self.hold, error) {
            hold.failed(error);
        }
        self.hold = None;
    }
}

impl Iterator for Rows {
    type Item = Result<Row>;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(first) = self.first.take() {
            return Some(Ok(first));
        }
        if self.done {
            return None;
        }
        let Some(schema) = self.schema.clone() else {
            self.finish(None);
            return None;
        };
        let id = self.id;
        let (polled, end) = self.handle.inner.wait(None, |s| match s.poll_row(id, None) {
            Poll::Ready(None) => Poll::Ready((None, s.take_end(id))),
            Poll::Ready(other) => Poll::Ready((other, None)),
            Poll::Pending => Poll::Pending,
        })?;
        match polled {
            Some(Ok(row)) => {
                self.count += 1;
                Some(Ok(Row::new(row, schema)))
            }
            Some(Err(e)) => {
                self.finish(Some(&e));
                Some(Err(e))
            }
            None => {
                if let Some(Terminal::End(end, position)) = end {
                    self.outcome = Some(Outcome::from_end(&end, schema, self.count, Vec::new(), position));
                }
                self.finish(None);
                None
            }
        }
    }
}

impl Drop for Rows {
    fn drop(&mut self) {
        if !self.done {
            let id = self.id;
            self.handle.inner.with(|s, now| s.abandon(id, now));
        }
    }
}

/// A subscription's notifications, delivered in the order they arrived (`conventions.md#subscriptions`), as an
/// [`Iterator`] that waits for the next one.
///
/// When the application ends it, by [`unsubscribe`](Self::unsubscribe), dropping it, a reset, closing the
/// connection or giving its lease back, it ends without an error and drops what was not read. When the server ends
/// it, or the connection fails, the notifications that arrived before are read and then the failure. The connection
/// holds at most its subscription buffer of notifications unread, 1,024 by default, and stops reading the socket,
/// its other answers with it, until the application reads. Nothing subscribes again on its own.
pub struct Subscription {
    handle: Arc<Handle>,
    id: String,
    kind: SubscriptionKind,
    done: bool,
    hold: Option<Hold>,
}

impl std::fmt::Debug for Subscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Subscription").field("id", &self.id).field("kind", &self.kind).finish_non_exhaustive()
    }
}

impl Subscription {
    /// The identifier the server named the subscription by.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The subscription's kind, which decides the notifications it receives.
    #[must_use]
    pub fn kind(&self) -> SubscriptionKind {
        self.kind
    }

    /// The next notification within `timeout`: `Ok(None)` when none arrived in time, which leaves the subscription
    /// open, and otherwise what [`Iterator::next`] returns.
    pub fn next_within(&mut self, timeout: Duration) -> Option<Result<Option<Notification>>> {
        if self.done {
            return None;
        }
        let deadline = Instant::now() + timeout;
        match self.handle.inner.wait(Some(deadline), |s| s.poll_notification(&self.id, None)) {
            None => Some(Ok(None)),
            Some(polled) => self.taken(polled).map(|item| item.map(Some)),
        }
    }

    fn taken(&mut self, polled: Option<Result<Notification>>) -> Option<Result<Notification>> {
        if matches!(polled, None | Some(Err(_))) {
            self.done = true;
            self.hold = None;
        }
        polled
    }

    /// Ends the subscription with `UNSUBSCRIBE`, returning once the server answered; its unread notifications are
    /// dropped. A subscription that already ended sends nothing, and one whose `UNSUBSCRIBE` failed stays open and
    /// may be ended again.
    pub fn unsubscribe(&mut self) -> Result<()> {
        if self.done || !self.handle.inner.lock().is_subscribed(&self.id) {
            self.end();
            return Ok(());
        }
        let id = self.handle.inner.with(|s, now| s.unsubscribe(&self.id, false, now))?;
        let answered = self
            .handle
            .inner
            .wait(None, |s| s.poll_answer(id, None))
            .unwrap_or_else(|| Err(Error::connection("the answer did not arrive", RequestOutcome::Unknown)));
        if answered.is_ok() || !self.handle.inner.lock().is_subscribed(&self.id) {
            self.end();
            return Ok(());
        }
        answered.map(|_| ())
    }

    fn end(&mut self) {
        self.done = true;
        self.handle.inner.with(|s, _| s.forget_subscription(&self.id));
        self.hold = None;
    }
}

impl Iterator for Subscription {
    type Item = Result<Notification>;

    /// The next notification, waiting until one arrives; `None` once the application ended the subscription, and
    /// its failure, last, once the server or the connection ended it.
    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        let polled = self.handle.inner.wait(None, |s| s.poll_notification(&self.id, None))?;
        self.taken(polled)
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        let detached = self.hold.is_none();
        self.handle.inner.with(|s, now| {
            let subscribed = s.is_subscribed(&self.id);
            s.forget_subscription(&self.id);
            // A pooled subscription's lease is reset as it goes back, which ends the subscription with the session's
            // other state; one on a connection the application keeps is ended on its own.
            if subscribed && detached {
                let _ = s.unsubscribe(&self.id, true, now);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use crate::groups::hub::Stop;
    use std::io;
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::time::{Duration, Instant};

    use super::{Attempt, Lookup, dial_with};
    use crate::config::Config;
    use crate::error::Error;
    use crate::telemetry::error_type;

    /// The connect timeout the dials below are given.
    const BOUND: Duration = Duration::from_millis(200);

    fn config(host: &str, port: u16) -> Config {
        Config::parse(&format!("tcp://app:secret@{host}:{port}/shop")).unwrap().with_connect_timeout(BOUND)
    }

    /// The connect timeout bounds resolving the host as well as opening the TCP connection (`connecting.md`): a name
    /// lookup held past it, which the standard library's resolver cannot bound, and an address that takes its whole
    /// share without answering each fail as that timeout, `Timeout`, once it passes.
    #[test]
    fn the_connect_timeout_bounds_the_lookup_and_the_attempts() {
        let hung: Lookup = |_, _| {
            std::thread::sleep(Duration::from_secs(3));
            Ok(Vec::new())
        };
        let one: Lookup = |_, port| Ok(vec![SocketAddr::from(([192, 0, 2, 1], port))]);
        let silent: Attempt = |_, share| {
            std::thread::sleep(share);
            Err(io::Error::from(io::ErrorKind::TimedOut))
        };
        let real: Attempt = TcpStream::connect_timeout;
        for (what, lookup, attempt) in
            [("a lookup that hangs", hung, real), ("an address that never answers", one, silent)]
        {
            let started = Instant::now();
            let failure =
                dial_with(&config("db.invalid", 5150), started + BOUND, lookup, attempt, &Stop::default()).unwrap_err();
            assert!(started.elapsed() < BOUND + Duration::from_secs(1), "{what} waited {:?}", started.elapsed());
            assert!(matches!(&failure, Error::Connection(c) if c.is_timeout()), "{what}: {failure:?}");
            assert_eq!(error_type(&failure).0, "Timeout", "{what}");
        }
    }

    /// A name's addresses race, as RFC 8305 has it: an address that never answers holds the next one back for a moment
    /// only, never for its share of the connect timeout, and the answering address's connection is the one kept.
    #[test]
    fn an_address_that_never_answers_holds_the_next_one_back_for_a_moment_only() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let two: Lookup =
            |_, port| Ok(vec![SocketAddr::from(([192, 0, 2, 1], port)), SocketAddr::from(([127, 0, 0, 1], port))]);
        let silent_first: Attempt = |address, share| {
            if address.ip() == std::net::IpAddr::from([192, 0, 2, 1]) {
                std::thread::sleep(share);
                return Err(io::Error::from(io::ErrorKind::TimedOut));
            }
            TcpStream::connect_timeout(address, share)
        };
        let started = Instant::now();
        let stream = dial_with(
            &config("db.invalid", port),
            started + Duration::from_secs(5),
            two,
            silent_first,
            &Stop::default(),
        )
        .unwrap();
        assert!(started.elapsed() < Duration::from_secs(2), "the answering address waited {:?}", started.elapsed());
        assert_eq!(stream.peer_addr().unwrap().port(), port);
    }

    #[test]
    fn an_address_literal_is_never_looked_up() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let never: Lookup = |host, _| panic!("{host} is an address, which needs no lookup");
        // The connection is waited for, however busy the machine is.
        let deadline = Instant::now() + Duration::from_secs(30);
        assert!(
            dial_with(&config("127.0.0.1", port), deadline, never, TcpStream::connect_timeout, &Stop::default())
                .is_ok()
        );
    }
}
