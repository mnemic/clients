// SPDX-License-Identifier: Apache-2.0

//! The async transport on tokio: one task reads the socket and feeds the core, one writes what the core produced in
//! the order it produced it and runs the timers, so the reader never waits for a write. Nothing in it blocks a
//! thread.

use std::borrow::Cow;
use std::future::{Future, poll_fn};
use std::net::SocketAddr;
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use futures_core::Stream;
use mnemic_protocol::{ExecuteMql, ResultSchema, ServerReport, SessionState, SubscriptionKind};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Notify;

use crate::address::Reads;
use crate::config::{Config, Opening, hold_little_unsent, tune};
use crate::decode::Row;
use crate::error::{ConnectionError, Error, RequestOutcome, Result};
use crate::notification::Notification;
use crate::outcome::Outcome;
use crate::pool_state::Hold;
use crate::session::{CarryOut, Session, Started, Terminal, Witness};
use crate::statement::Statement;
use crate::telemetry::{Operation, Recording, Telemetry, leading_keyword};
use crate::tls;
use crate::transaction::Sender;

/// The socket under a connection. The system holds little of what was written and has not left from the first write on after
/// `counts` was set: the connection counts its server's silence by then.
struct Socket {
    tcp: TcpStream,
    counts: Arc<AtomicBool>,
    bounded: bool,
}

impl Socket {
    fn new(tcp: TcpStream, counts: Arc<AtomicBool>) -> Self {
        Self { tcp, counts, bounded: false }
    }

    fn writing(&mut self) -> Pin<&mut TcpStream> {
        if !self.bounded && self.counts.load(Ordering::Relaxed) {
            self.bounded = true;
            hold_little_unsent(&socket2::SockRef::from(&self.tcp));
        }
        Pin::new(&mut self.tcp)
    }
}

impl AsyncRead for Socket {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.tcp).poll_read(cx, buf)
    }
}

impl AsyncWrite for Socket {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        self.writing().poll_write(cx, buf)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[std::io::IoSlice<'_>],
    ) -> Poll<std::io::Result<usize>> {
        self.writing().poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.tcp.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.tcp).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.tcp).poll_shutdown(cx)
    }
}

/// What both tasks and every caller share.
pub(crate) struct Shared {
    session: Mutex<Session>,
    /// Wakes the writer: bytes to write, a deadline moved, or the connection stopped.
    write: Notify,
    /// Wakes the reader: a buffer that held reading back has room again.
    read: Notify,
    /// Set and broadcast once the writer ended the client's side.
    closed: AtomicBool,
    closed_notify: Notify,
    host: String,
    port: u16,
    /// The bound database, empty for a server-level connection.
    database: String,
    telemetry: Option<Arc<dyn Telemetry>>,
    /// Where a query of its own goes, and how old its data may be.
    reads: (Reads, Option<Duration>),
    /// Who is told what the connection reads.
    witness: Option<Arc<dyn Witness>>,
    /// Whether the server's silence is counted, which its socket is told by.
    counts: Arc<AtomicBool>,
}

impl Shared {
    pub(crate) fn lock(&self) -> MutexGuard<'_, Session> {
        self.session.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `f` on the session and then, without the lock, wakes the callers it settled, the writer when there is
    /// something to write or the connection stopped, and the reader when a full buffer has room again.
    pub(crate) fn with<R>(&self, f: impl FnOnce(&mut Session, Instant) -> R) -> R {
        self.with_writer(f, true)
    }

    /// [`with`](Self::with) for the writer while it writes: it looks for more to write once it is done, and would wake
    /// itself for ever if it were told of what waits meanwhile.
    fn while_writing<R>(&self, f: impl FnOnce(&mut Session, Instant) -> R) -> R {
        self.with_writer(f, false)
    }

    fn with_writer<R>(&self, f: impl FnOnce(&mut Session, Instant) -> R, wakes_it: bool) -> R {
        let (result, wakers, write, resume, after) = {
            let mut session = self.lock();
            let result = f(&mut session, Instant::now());
            while let Some((token, handler, answer)) = session.take_telling() {
                // The callers settled so far go on, and the handler runs without the lock.
                let wakers = session.take_wakers();
                let after = self.tell(&mut session);
                drop(session);
                after.into_iter().for_each(CarryOut::carry_out);
                wakers.into_iter().for_each(std::task::Waker::wake);
                handler.call(&answer);
                session = self.lock();
                session.told(token, Instant::now());
            }
            let write = session.core().has_outgoing() || session.is_stopped() || session.take_timers_changed();
            let after = self.tell(&mut session);
            (result, session.take_wakers(), write, session.take_resume(), after)
        };
        for waker in wakers {
            waker.wake();
        }
        if write && wakes_it {
            self.write.notify_one();
        }
        if resume {
            self.read.notify_one();
        }
        if let Some(after) = after {
            after.carry_out();
        }
        result
    }

    /// Tells the witness what the session read, before anyone else sees it.
    fn tell(&self, session: &mut Session) -> Option<Arc<dyn CarryOut>> {
        let notices = session.take_notices();
        if notices.is_empty() { None } else { self.witness.as_ref()?.told(notices) }
    }

    fn mark_closed(&self) {
        self.closed.store(true, Ordering::Release);
        self.closed_notify.notify_waiters();
        self.read.notify_one();
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Waits until the writer ended the client's side.
    async fn wait_closed(&self) {
        loop {
            let notified = self.closed_notify.notified();
            let mut notified = pin!(notified);
            notified.as_mut().enable();
            if self.is_closed() {
                return;
            }
            notified.await;
        }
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

    pub(crate) fn telemetry(&self) -> Option<&Arc<dyn Telemetry>> {
        self.telemetry.as_ref()
    }
}

/// Closes the connection when the last handle to it, a [`Connection`], its [`Rows`] or a [`Subscription`], is
/// dropped.
pub(crate) struct Handle {
    pub(crate) shared: Arc<Shared>,
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.shared.with(|s, now| s.close(None, now));
    }
}

/// Polls two futures and finishes when either does.
async fn either(a: impl Future<Output = ()>, b: impl Future<Output = ()>) {
    let (mut a, mut b) = (pin!(a), pin!(b));
    poll_fn(|cx| {
        if a.as_mut().poll(cx).is_ready() || b.as_mut().poll(cx).is_ready() { Poll::Ready(()) } else { Poll::Pending }
    })
    .await;
}

/// Says that the connection is lost when a task that carries it ends before the connection does: its runtime was shut down,
/// or it panicked. Whoever waits for an answer would wait for ever otherwise.
struct Carrying(Arc<Shared>);

impl Drop for Carrying {
    fn drop(&mut self) {
        self.0.with(|s, now| {
            if !s.is_stopped() {
                s.lost(std::io::Error::other("the task that carries the connection ended"), now);
            }
        });
    }
}

async fn read_loop<R: AsyncRead + Unpin>(mut reader: R, shared: Arc<Shared>) {
    let _carrying = Carrying(Arc::clone(&shared));
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        // Reading stops while a result's unread rows fill its buffer, or a subscription's notifications reach their
        // bound, so the server waits for a slow reader.
        loop {
            let resumed = shared.read.notified();
            let (stopped, held) = shared.with(|s, now| {
                s.process(now);
                (s.is_stopped(), s.is_paused() || s.saw_end())
            });
            if stopped || shared.is_closed() {
                return;
            }
            if !held {
                break;
            }
            resumed.await;
        }
        let closed = shared.closed_notify.notified();
        let mut closed = pin!(closed);
        closed.as_mut().enable();
        if shared.is_closed() {
            return;
        }
        let mut read = pin!(reader.read(&mut buf));
        let result = poll_fn(|cx| {
            if closed.as_mut().poll(cx).is_ready() {
                return Poll::Ready(None);
            }
            read.as_mut().poll(cx).map(Some)
        })
        .await;
        match result {
            None => return,
            Some(Ok(0)) => shared.with(super::session::Session::end_of_stream),
            Some(Ok(n)) => shared.with(|s, now| s.receive(&buf[..n], now)),
            Some(Err(e)) => shared.with(|s, now| s.lost(e, now)),
        }
    }
}

/// Writes `out` in pieces and keeps the timers while it does, so that a server that takes no more bytes is noticed. Once the
/// connection stopped, what is left has two more seconds.
async fn write_out<W: AsyncWrite + Unpin>(writer: &mut W, out: &[u8], shared: &Shared) -> std::io::Result<()> {
    let mut gives_up = None;
    let mut writing = pin!(async {
        for (i, piece) in out.chunks(64 * 1024).enumerate() {
            if i > 0 {
                shared.while_writing(Session::leaving);
            }
            writer.write_all(piece).await?;
        }
        writer.flush().await
    });
    loop {
        let woken = shared.write.notified();
        let (deadline, stopped) = shared.while_writing(|s, now| {
            s.on_timer(now);
            (s.next_deadline(), s.is_stopped())
        });
        if stopped {
            gives_up.get_or_insert_with(|| Instant::now() + Duration::from_secs(2));
        }
        let mut written = None;
        let done = async { written = Some(writing.as_mut().await) };
        let due = async {
            match gives_up.or(deadline) {
                Some(at) => tokio::time::sleep_until(at.into()).await,
                None => std::future::pending().await,
            }
        };
        either(done, either(woken, due)).await;
        if let Some(written) = written {
            return written;
        }
        if gives_up.is_some_and(|at| at <= Instant::now()) {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
    }
}

async fn write_loop<W: AsyncWrite + Unpin>(mut writer: W, shared: Arc<Shared>) {
    let _carrying = Carrying(Arc::clone(&shared));
    loop {
        let woken = shared.write.notified();
        let (out, deadline, stopped) = shared.with(|s, now| {
            s.on_timer(now);
            shared.counts.store(s.counts_silence(), Ordering::Relaxed);
            (s.take_outgoing(), s.next_deadline(), s.is_stopped())
        });
        if !out.is_empty() {
            match write_out(&mut writer, &out, &shared).await {
                Ok(()) => shared.with(super::session::Session::sent),
                Err(e) => {
                    shared.with(|s, now| s.lost(e, now));
                    break;
                }
            }
            continue;
        }
        if stopped {
            break;
        }
        match deadline {
            Some(at) => either(woken, tokio::time::sleep_until(at.into())).await,
            None => woken.await,
        }
    }
    // The client's side ends with a TLS close_notify, when TLS runs, and the end of its TCP stream.
    let _ = tokio::time::timeout(Duration::from_secs(2), writer.shutdown()).await;
    shared.mark_closed();
}

fn spawn<S: AsyncRead + AsyncWrite + Send + 'static>(stream: S, shared: &Arc<Shared>) {
    let (reader, writer) = tokio::io::split(stream);
    tokio::spawn(read_loop(reader, Arc::clone(shared)));
    tokio::spawn(write_loop(writer, Arc::clone(shared)));
}

/// Connects to an address the host resolves to, racing them (`race`) in the order RFC 8305 gives (`interleave`).
async fn dial(host: &str, port: u16, deadline: Instant) -> Result<TcpStream> {
    let addresses: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| {
            Error::Connection(
                ConnectionError::new(format!("the host {host} does not resolve"), RequestOutcome::NotSent)
                    .with_source(e),
            )
        })?
        .collect();
    let addresses = crate::race::interleave(addresses);
    race(addresses, deadline, |address| async move { TcpStream::connect(address).await }).await.map_err(|last| {
        let error = ConnectionError::new(
            format!("no address of {host}:{port} accepted the connection"),
            RequestOutcome::NotSent,
        );
        Error::Connection(match last {
            Some(e) => error.with_source(e),
            None => error,
        })
    })
}

/// What woke a race: an attempt that ended, or the time to start the next one.
enum Woke<T> {
    Ended(Option<std::result::Result<T, tokio::task::JoinError>>),
    Time,
}

/// Races `addresses` as RFC 8305 (Happy Eyeballs v2) has it: each attempt runs as a task of its own, the next starts
/// when the last fails or `ATTEMPT_DELAY` after it started, the first to connect is kept and every other attempt is
/// aborted, its connection closed, when the race ends, all before `deadline`; the last failure when none connects.
async fn race<S, F, Fut>(
    addresses: Vec<SocketAddr>,
    deadline: Instant,
    connect: F,
) -> std::result::Result<S, Option<std::io::Error>>
where
    S: Send + 'static,
    F: Fn(SocketAddr) -> Fut,
    Fut: Future<Output = std::io::Result<S>> + Send + 'static,
{
    let deadline = tokio::time::Instant::from_std(deadline);
    let mut attempts = tokio::task::JoinSet::new();
    let mut started = 0;
    let mut last = None;
    let mut next_start = tokio::time::Instant::now();
    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Err(last);
        }
        if started < addresses.len() && (attempts.is_empty() || now >= next_start) {
            attempts.spawn(connect(addresses[started]));
            started += 1;
            next_start = now + crate::race::ATTEMPT_DELAY;
            continue;
        }
        if attempts.is_empty() {
            return Err(last);
        }
        let wake = if started < addresses.len() { next_start.min(deadline) } else { deadline };
        let mut timer = pin!(tokio::time::sleep_until(wake));
        let event = poll_fn(|cx| {
            if let Poll::Ready(ended) = attempts.poll_join_next(cx) {
                return Poll::Ready(Woke::Ended(ended));
            }
            if timer.as_mut().poll(cx).is_ready() {
                return Poll::Ready(Woke::Time);
            }
            Poll::Pending
        })
        .await;
        match event {
            Woke::Ended(Some(Ok(Ok(stream)))) => return Ok(stream),
            Woke::Ended(Some(Ok(Err(e)))) => {
                last = Some(e);
                // A failed attempt starts the next at once.
                next_start = tokio::time::Instant::now();
            }
            Woke::Ended(Some(Err(e))) => {
                last = Some(std::io::Error::other(e));
                next_start = tokio::time::Instant::now();
            }
            Woke::Ended(None) | Woke::Time => {}
        }
    }
}

#[cfg(test)]
mod race_tests {
    use super::*;

    /// A name's addresses race, as RFC 8305 has it: an address that never answers holds the next one back for a moment
    /// only, never for its share of the connect timeout.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_address_that_never_answers_holds_the_next_one_back_for_a_moment_only() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let silent = SocketAddr::from(([192, 0, 2, 1], port));
        let answering = SocketAddr::from(([127, 0, 0, 1], port));
        let started = Instant::now();
        let stream = race(vec![silent, answering], started + Duration::from_secs(60), move |address| async move {
            if address == silent {
                tokio::time::sleep(Duration::from_secs(60)).await;
                return Err(std::io::Error::from(std::io::ErrorKind::TimedOut));
            }
            TcpStream::connect(address).await
        })
        .await
        .unwrap();
        assert!(started.elapsed() < Duration::from_secs(10), "the answering address waited {:?}", started.elapsed());
        assert_eq!(stream.peer_addr().unwrap(), answering);
    }
}

/// The failure of a connection that did not open within one of its bounds.
pub(crate) fn timed_out(config: &Config, what: &str, bound: Duration) -> Error {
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
pub(crate) fn connect_failure(error: Error) -> Error {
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

/// Awaits how a request's answer began, abandoning the request when the future is dropped first.
pub(crate) struct Answer {
    shared: Arc<Shared>,
    id: u32,
    armed: bool,
}

impl Answer {
    pub(crate) fn new(shared: &Arc<Shared>, id: u32) -> Self {
        Self { shared: Arc::clone(shared), id, armed: true }
    }
}

impl Future for Answer {
    type Output = Result<Started>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let id = self.id;
        let polled = self.shared.with(|s, _| s.poll_answer(id, Some(cx.waker())));
        if polled.is_ready() {
            self.armed = false;
        }
        polled
    }
}

impl Drop for Answer {
    fn drop(&mut self) {
        if self.armed {
            let id = self.id;
            self.shared.with(|s, now| s.abandon(id, now));
        }
    }
}

/// A connection to a Mnemic server, for tokio. A `Connection` is a handle: clones share one connection, which
/// pipelines the requests of every clone within its pending window and runs them in the order they were sent, as the
/// server runs them. Dropping the last handle, and the last [`Rows`] or [`Subscription`] read from it, closes it.
#[derive(Clone)]
pub struct Connection {
    pub(crate) handle: Arc<Handle>,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let shared = &self.handle.shared;
        f.debug_struct("Connection")
            .field("host", &shared.host)
            .field("port", &shared.port)
            .field("database", &shared.database)
            .finish_non_exhaustive()
    }
}

impl Connection {
    /// Opens a connection to the server a URL names (`tcp://` or `tcps://`, read by [`Config::parse`]).
    pub async fn connect(url: &str) -> Result<Self> {
        Self::connect_with(&Config::parse(url)?).await
    }

    /// Opens a connection as a configuration says: the TCP connection to each address the host resolves to until
    /// one accepts, TLS for `tcps://`, and the `Connect`, all within the connect timeout.
    ///
    /// With several addresses, or a server that tells of its server group, it chooses the server its
    /// [`Config::with_reads`] asks for, the one that takes writes by default, and stays on it
    /// (`server-groups.md#connect-to-several-servers`).
    pub async fn connect_with(config: &Config) -> Result<Self> {
        config.check()?;
        if config.is_direct() {
            let reads = Opening { reads: config.reads(), staleness: config.staleness(), ..Opening::default() };
            return Self::open(&config.at(&config.addresses()[0], reads), None).await;
        }
        crate::async_pool::connect_one(config).await
    }

    /// Opens a connection to the one server of the configuration, which tells `witness` what it reads.
    pub(crate) async fn open(config: &Config, witness: Option<Arc<dyn Witness>>) -> Result<Self> {
        let tls = if config.tls { Some((tls::client_config(config)?, tls::server_name(&config.host)?)) } else { None };
        let deadline = Instant::now() + config.connect_timeout;
        let tcp = tokio::time::timeout_at(deadline.into(), dial(&config.host, config.port, deadline))
            .await
            .unwrap_or_else(|_| Err(timed_out(config, "the TCP connection", config.connect_timeout)))?;
        tune(&socket2::SockRef::from(&tcp));
        let counts = Arc::new(AtomicBool::new(false));
        let tcp = Socket::new(tcp, Arc::clone(&counts));
        let shared = Arc::new(Shared {
            session: Mutex::new(Session::new(config, Instant::now())),
            write: Notify::new(),
            read: Notify::new(),
            closed: AtomicBool::new(false),
            closed_notify: Notify::new(),
            host: config.host.clone(),
            port: config.port,
            // A blank database is none: the connection is a server-level one.
            database: if config.is_server_level() { String::new() } else { config.database.clone() },
            telemetry: config.telemetry.clone(),
            reads: (config.opening.reads, config.opening.staleness),
            witness,
            counts,
        });
        match tls {
            Some((tls, name)) => {
                let handshake = tokio_rustls::TlsConnector::from(tls).connect(name, tcp);
                let own = Instant::now() + config.tls_handshake_timeout;
                let until = if config.opening.together { deadline } else { own };
                let stream = tokio::time::timeout_at(until.into(), handshake)
                    .await
                    .map_err(|_| timed_out(config, "the TLS handshake", config.tls_handshake_timeout))?
                    .map_err(|e| tls::handshake_error(&config.host, config.port, e))?;
                spawn(stream, &shared);
            }
            None => spawn(tcp, &shared),
        }
        let handle = Arc::new(Handle { shared });
        let id = handle.shared.with(|s, _| s.connect(&config.connect()))?;
        tokio::time::timeout(config.connect_answer_timeout, Answer::new(&handle.shared, id))
            .await
            .map_err(|_| timed_out(config, "the Connect's answer", config.connect_answer_timeout))?
            .map_err(connect_failure)?;
        Ok(Self { handle })
    }

    #[cfg(all(test, feature = "tokio", feature = "blocking"))]
    pub(crate) fn has_little_unsent(&self) -> bool {
        self.shared().counts.load(Ordering::Relaxed)
    }

    pub(crate) fn shared(&self) -> &Arc<Shared> {
        &self.handle.shared
    }

    /// Sends a statement and returns once its answer began: rows that stream as they arrive, or, for a statement
    /// answered without rows, rows with no schema whose [`Rows::outcome`] is its outcome. Dropping the future before
    /// it returns cancels the statement.
    pub async fn query(&self, statement: impl Into<Statement>) -> Result<Rows> {
        let statement = statement.into();
        let recording = self.shared().record(statement.text());
        self.query_recorded(&statement, recording, None).await
    }

    /// Sends a statement and returns its whole answer, its rows read and kept.
    pub async fn execute(&self, statement: impl Into<Statement>) -> Result<Outcome> {
        let statement = statement.into();
        let recording = self.shared().record(statement.text());
        self.execute_recorded(&statement, recording, &Sender::Application { collected: true }).await
    }

    /// Runs a statement whose operation is already being recorded, keeping `hold` alive until its answer ends.
    pub(crate) async fn query_recorded(
        &self,
        statement: &Statement,
        mut recording: Recording,
        hold: Option<Hold>,
    ) -> Result<Rows> {
        let id = self.send_recorded(statement, &mut recording, &Sender::Application { collected: false })?;
        self.rows_of(id, recording, hold).await
    }

    /// What a statement is sent as: one of a transaction as it is, and any other as the read it declares.
    fn request_of(&self, statement: &Statement, sender: &Sender) -> Result<ExecuteMql> {
        let Sender::Application { collected } = sender else {
            return statement.check_inside().and_then(|()| statement.request());
        };
        let shared = self.shared();
        let session = shared.lock();
        statement.on_session(!collected, shared.reads, session.core().server_report(), &shared.database)
    }

    /// What the server told last of its group.
    pub(crate) fn server_report(&self) -> Option<Arc<ServerReport>> {
        self.shared().lock().core().server_report().cloned().map(Arc::new)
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
            .and_then(|request| self.shared().with(|s, now| s.execute(&request, statement.timeout(), now, sender)));
        if let Err(e) = &sent {
            recording.end(Some(e));
        }
        sent
    }

    /// The rows of a request already sent, once its answer began.
    pub(crate) async fn rows_of(&self, id: u32, mut recording: Recording, hold: Option<Hold>) -> Result<Rows> {
        let started = match Answer::new(self.shared(), id).await {
            Ok(started) => started,
            Err(e) => {
                recording.end(Some(&e));
                return Err(e);
            }
        };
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
            Started::Rows(schema) => Ok(rows(Some(schema), None, recording, hold)),
            Started::Done(Terminal::Ok(ok, position)) => {
                recording.end(None);
                Ok(rows(None, Some(Outcome::from_ok(ok, position)), Recording::none(), None))
            }
            Started::Done(_) => {
                let e = Error::connection("the statement was answered as no statement is", RequestOutcome::Unknown);
                recording.end(Some(&e));
                Err(e)
            }
        }
    }

    /// Runs a statement whose operation is already being recorded, reading its whole answer.
    pub(crate) async fn execute_recorded(
        &self,
        statement: &Statement,
        mut recording: Recording,
        sender: &Sender,
    ) -> Result<Outcome> {
        let id = self.send_recorded(statement, &mut recording, sender)?;
        self.rows_of(id, recording, None).await?.into_outcome().await
    }

    /// Runs a statement of the client's own, such as `COMMIT` inside a batch, which no operation records.
    pub(crate) async fn execute_unrecorded(&self, request: &ExecuteMql, sender: &Sender) -> Result<Outcome> {
        let id = self.shared().with(|s, now| s.execute(request, None, now, sender))?;
        self.rows_of(id, Recording::none(), None).await?.into_outcome().await
    }

    /// Runs one of the client's own transaction statements, `BEGIN TRANSACTION`, `COMMIT` or `ROLLBACK`, recorded
    /// as an operation of its own.
    pub(crate) async fn execute_plain(&self, mql: &str, sender: &Sender) -> Result<Outcome> {
        self.execute_recorded(&Statement::new(mql), self.shared().record(mql), sender).await
    }

    /// Sends a statement nobody awaits, whose answer is read and dropped.
    pub(crate) fn execute_detached(&self, mql: &str) {
        let request = crate::transaction::plain(mql);
        let _ = self.shared().with(|s, now| s.execute_detached(&request, now));
    }

    /// Sends a Ping and returns the time its Pong took.
    pub async fn ping(&self) -> Result<Duration> {
        struct Ping {
            shared: Arc<Shared>,
            token: u64,
            armed: bool,
        }
        impl Future for Ping {
            type Output = Result<Duration>;
            fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
                let token = self.token;
                let polled = self.shared.with(|s, _| s.poll_ping(token, Some(cx.waker())));
                if polled.is_ready() {
                    self.armed = false;
                }
                polled
            }
        }
        impl Drop for Ping {
            fn drop(&mut self) {
                if self.armed {
                    let token = self.token;
                    self.shared.with(|s, _| s.forget_ping(token));
                }
            }
        }
        let token = self.shared().with(super::session::Session::ping)?;
        Ping { shared: Arc::clone(self.shared()), token, armed: true }.await
    }

    /// Returns the session to the state a successful `Connect` leaves, without authenticating again
    /// (`connection.md#resetsession`): it rolls back a transaction or a migration, ends subscriptions and clears what
    /// `SET` changed, and returns the bound database's schema level. A reset cannot be cancelled: dropping the
    /// future before it returns, or a reset the server refuses, closes the connection.
    pub async fn reset(&self) -> Result<i32> {
        let id = self.shared().with(|s, _| s.reset())?;
        match Answer::new(self.shared(), id).await? {
            Started::Done(Terminal::Reset(ok)) => Ok(ok.schema_level),
            _ => Err(Error::connection("the reset was answered as no reset is", RequestOutcome::Unknown)),
        }
    }

    /// Runs a `SUBSCRIBE` statement and returns its subscription, which delivers the notifications the server sends
    /// for it from its `MqlOk` on. Any other statement is refused before it is sent.
    pub async fn subscribe(&self, statement: impl Into<Statement>) -> Result<Subscription> {
        let statement = statement.into();
        let recording = self.shared().record(statement.text());
        self.subscribe_recorded(&statement, recording, None).await
    }

    pub(crate) async fn subscribe_recorded(
        &self,
        statement: &Statement,
        mut recording: Recording,
        hold: Option<Hold>,
    ) -> Result<Subscription> {
        let made = self.make_subscription(statement).await;
        recording.end(made.as_ref().err());
        let (id, kind) = made?;
        Ok(Subscription { handle: Arc::clone(&self.handle), id, kind, done: false, hold })
    }

    async fn make_subscription(&self, statement: &Statement) -> Result<(String, SubscriptionKind)> {
        statement.check_subscribe()?;
        let request = statement.request()?;
        let id = self.shared().with(|s, now| s.subscribe(&request, statement.timeout(), now))?;
        match Answer::new(self.shared(), id).await? {
            Started::Done(Terminal::Ok(ok, _)) => match ok.subscription {
                Some(made) => Ok((made.id, made.kind)),
                None => {
                    Err(Error::connection("the SUBSCRIBE was answered without a subscription", RequestOutcome::Unknown))
                }
            },
            _ => Err(Error::connection("the SUBSCRIBE was answered with rows", RequestOutcome::Unknown)),
        }
    }

    /// Closes the connection for every handle: requests still awaiting their answers fail, subscriptions end, and it
    /// takes no more. It returns once the client's side ended, after a TLS `close_notify` when TLS runs.
    pub async fn close(&self) -> Result<()> {
        self.shared().with(|s, now| s.close(None, now));
        let _ = tokio::time::timeout(Duration::from_secs(5), self.shared().wait_closed()).await;
        Ok(())
    }

    /// Closes the connection at once, failing what awaits its answer for `reason`.
    pub(crate) fn abort(&self, reason: &str) {
        self.shared().with(|s, now| s.close(Some(reason), now));
    }

    /// Whether the connection still serves requests.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.shared().lock().is_open()
    }

    /// Whether the connection may go to another holder: not once it stopped serving, a reset failed or its request
    /// identifiers ran out.
    pub(crate) fn is_reusable(&self) -> bool {
        self.shared().lock().is_reusable()
    }

    /// The requests awaiting their answers that a caller still reads.
    pub(crate) fn awaited_requests(&self) -> usize {
        self.shared().lock().awaited_requests()
    }

    /// The bound database's schema level, as the server last reported it.
    #[must_use]
    pub fn schema_level(&self) -> i32 {
        self.shared().lock().core().schema_level()
    }

    /// The server's release, for diagnostics only.
    #[must_use]
    pub fn server_version(&self) -> String {
        self.shared().lock().core().server_version().to_owned()
    }

    /// The session state the last terminal answer reported.
    #[must_use]
    pub fn session_state(&self) -> SessionState {
        self.shared().lock().session_state()
    }

    /// Whether any answer since the `Connect` or the last reset reported session state: the session holds a
    /// transaction, a migration, settings or subscriptions.
    #[must_use]
    pub fn holds_session_state(&self) -> bool {
        self.shared().lock().core().holds_session_state()
    }

    /// When the server last sent a frame.
    #[must_use]
    pub fn last_received(&self) -> Instant {
        self.shared().lock().last_received()
    }

    /// The database the connection is bound to; empty for a server-level connection.
    #[must_use]
    pub fn database(&self) -> &str {
        &self.shared().database
    }
}

/// A statement's rows, streaming as they arrive. The connection holds at most its row buffer of rows unread, and
/// stops reading the socket while the buffer is full, so a slow reader makes the server wait. Dropping the rows
/// before they ran out cancels the rest of the answer and drops its rows as they arrive. An error that ends the
/// answer is the last item.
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

    /// The next row, `None` once the answer ended.
    pub async fn next(&mut self) -> Option<Result<Row>> {
        poll_fn(|cx| Pin::new(&mut *self).poll_next(cx)).await
    }

    /// Every row left, read until the answer ends.
    pub async fn collect(mut self) -> Result<Vec<Row>> {
        let mut rows = Vec::new();
        while let Some(row) = self.next().await {
            rows.push(row?);
        }
        Ok(rows)
    }

    /// The answer's outcome, once the rows ran out: the session state, the total count when it was asked for, and
    /// whether the rows are a completed statement's.
    #[must_use]
    pub fn outcome(&self) -> Option<&Outcome> {
        self.outcome.as_ref()
    }

    /// Reads the first row, or the end of an answer without one, which a failure before may still replace.
    pub(crate) async fn read_first(&mut self) -> Result<()> {
        self.first = self.next().await.transpose()?;
        Ok(())
    }

    /// These rows, which their pool's call returns.
    pub(crate) fn handed_out(mut self) -> Self {
        self.handed_out = true;
        self
    }

    /// Reads every row left into the outcome.
    pub(crate) async fn into_outcome(mut self) -> Result<Outcome> {
        let mut read = Vec::new();
        while let Some(row) = self.next().await {
            read.push(row?);
        }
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

impl Stream for Rows {
    type Item = Result<Row>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if let Some(first) = this.first.take() {
            return Poll::Ready(Some(Ok(first)));
        }
        if this.done {
            return Poll::Ready(None);
        }
        let Some(schema) = this.schema.clone() else {
            this.finish(None);
            return Poll::Ready(None);
        };
        let id = this.id;
        let (polled, end) = this.handle.shared.with(|s, _| match s.poll_row(id, Some(cx.waker())) {
            Poll::Ready(None) => (Poll::Ready(None), s.take_end(id)),
            other => (other, None),
        });
        match polled {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Some(Ok(row))) => {
                this.count += 1;
                Poll::Ready(Some(Ok(Row::new(row, schema))))
            }
            Poll::Ready(Some(Err(e))) => {
                this.finish(Some(&e));
                Poll::Ready(Some(Err(e)))
            }
            Poll::Ready(None) => {
                if let Some(Terminal::End(end, position)) = end {
                    this.outcome = Some(Outcome::from_end(&end, schema, this.count, Vec::new(), position));
                }
                this.finish(None);
                Poll::Ready(None)
            }
        }
    }
}

impl Drop for Rows {
    fn drop(&mut self) {
        if !self.done {
            let id = self.id;
            self.handle.shared.with(|s, now| s.abandon(id, now));
        }
    }
}

/// A subscription's notifications, delivered in the order they arrived (`conventions.md#subscriptions`).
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

    /// The next notification; `None` once the application ended the subscription, and its failure, last, once the
    /// server or the connection ended it.
    pub async fn next(&mut self) -> Option<Result<Notification>> {
        poll_fn(|cx| Pin::new(&mut *self).poll_next(cx)).await
    }

    /// Ends the subscription with `UNSUBSCRIBE`, returning once the server answered; its unread notifications are
    /// dropped. A subscription that already ended sends nothing, and one whose `UNSUBSCRIBE` failed stays open and
    /// may be ended again.
    pub async fn unsubscribe(&mut self) -> Result<()> {
        if self.done || !self.handle.shared.lock().is_subscribed(&self.id) {
            self.end();
            return Ok(());
        }
        let id = self.handle.shared.with(|s, now| s.unsubscribe(&self.id, false, now))?;
        let answered = Answer::new(&self.handle.shared, id).await;
        if answered.is_ok() || !self.handle.shared.lock().is_subscribed(&self.id) {
            self.end();
            return Ok(());
        }
        answered.map(|_| ())
    }

    fn end(&mut self) {
        self.done = true;
        self.handle.shared.with(|s, _| s.forget_subscription(&self.id));
        self.hold = None;
    }
}

impl Stream for Subscription {
    type Item = Result<Notification>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.done {
            return Poll::Ready(None);
        }
        let polled = this.handle.shared.with(|s, _| s.poll_notification(&this.id, Some(cx.waker())));
        if matches!(polled, Poll::Ready(None | Some(Err(_)))) {
            this.done = true;
            this.hold = None;
        }
        polled
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        let detached = self.hold.is_none();
        self.handle.shared.with(|s, now| {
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
