// SPDX-License-Identifier: Apache-2.0

//! The request bookkeeping both transports share, above the protocol core and still without I/O: each request's
//! answer as it arrives, its row buffer and the backpressure it puts on reading, cancellation by timeout or by an
//! abandoned call with its grace, Pings and their Pongs, the heartbeat, each subscription's unread notifications and
//! how it ends, and how the core's failures become errors. A transport reads and writes the bytes, keeps the clock
//! and wakes the callers this reports.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::task::{Poll, Waker};
use std::time::{Duration, Instant};

use mnemic_protocol::{
    AnnotationValue, COMMIT_OUTCOME_UNKNOWN, Cancel, CommandError, CommitOutcome, Connect, Connection as Core, Event,
    ExecuteMql, Failure, MqlOk, Param, Parameter, Phase, Position, RequestOptions, ResetOk, ResultEnd, ResultSchema,
    Row as CoreRow, ServerError, ServerReport, SessionState, Uuid, Value, leading_word,
};

use crate::config::Config;
use crate::error::{CancelReason, Cancelled, ConnectionError, Error, ProtocolFault, RequestOutcome, Result};
use crate::notification::Notification;
use crate::outcome::{AnswerHandler, StatementAnswer};
use crate::transaction::{
    ROLLBACK, Sender, Shared as Watch, fresh_transaction, holds_transaction, may_commit_beside_its_transaction, plain,
};

/// The terminal answer of a request, with the position its server told.
#[derive(Clone, Debug)]
pub(crate) enum Terminal {
    Connected,
    Reset(ResetOk),
    Ok(MqlOk, Option<Position>),
    End(ResultEnd, Option<Position>),
}

/// What a connection tells the pool that opened it, as it reads it (`server-groups.md#events`).
#[derive(Clone, Debug)]
pub(crate) enum Notice {
    /// Its server told of its group anew.
    Report(Arc<ServerReport>),
    /// An answer to a statement sent at `sent_at` told a position.
    Position { value: i64, current: bool, sent_at: Instant },
    /// Nobody knows the position of a write.
    WriteLost,
    /// The Pong of a [`Session::probe`] came after this time.
    Ponged(Duration),
    /// The connection ended.
    Ended(Ending),
}

/// How a connection ended, which the client did not close.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ending {
    /// The server said so.
    Noticed,
    /// While a request awaited its answer.
    InUse,
    /// While nothing did.
    Idle,
    /// The client closed it, since nothing arrived after a Ping.
    Silent,
}

/// Who is told what a connection reads.
pub(crate) trait Witness: Send + Sync {
    /// Takes what was read, under the session's lock, so that no caller sees an answer before; it uses and drops no
    /// connection. What it returns is carried out, and dropped, once the lock is gone.
    fn told(&self, notices: Vec<Notice>) -> Option<Arc<dyn CarryOut>>;
}

/// What follows from a notice.
pub(crate) trait CarryOut: Send + Sync {
    fn carry_out(self: Arc<Self>);
}

/// How an answer began: with rows, or with its terminal frame.
#[derive(Clone, Debug)]
pub(crate) enum Started {
    Rows(Arc<ResultSchema>),
    Done(Terminal),
}

#[derive(Debug, Default)]
#[allow(clippy::struct_excessive_bools)]
struct Slot {
    schema: Option<Arc<ResultSchema>>,
    /// Each row with its memory and the body of the frame it arrived in.
    rows: VecDeque<(CoreRow, usize, usize)>,
    bytes: usize,
    held: Vec<(CoreRow, usize, usize)>,
    /// The bodies of the row frames received and not yet delivered, buffered or held, which a cancelled request's
    /// bound counts.
    undelivered: usize,
    terminal: Option<Result<Terminal>>,
    waker: Option<Waker>,
    abandoned: bool,
    /// The deadline of a request timeout, and the timeout.
    timeout: Option<(Instant, Duration)>,
    /// Why the client cancelled the request.
    reason: Option<CancelReason>,
    /// When a cancelled request's answer is late, once a `CancelRequest` was written.
    grace: Option<Instant>,
    /// Set for a `SUBSCRIBE` the application awaits the subscription of.
    subscribe: bool,
    /// The subscription an `UNSUBSCRIBE` ends, released once it is answered.
    releases: Option<String>,
    /// The record of the transaction the request is a statement of, which learns how the statement failed as its
    /// answer is read, whether or not anyone reads the answer (`conventions.md#retrying-transactions`).
    watch: Option<Watch>,
    /// The statement's text, until its answer is reported; none for a `Connect` or a `ResetSession`, and without a
    /// handler to report to.
    mql: Option<String>,
    /// The values the server's plugins set on the answer, which its terminal frame follows.
    annotations: BTreeMap<String, AnnotationValue>,
    /// The transaction whose commit is of unknown outcome when the request is written and never answered, on a connection
    /// that reports it: the one the statement named, or a `COMMIT`'s; none for any other request.
    commits: Option<Uuid>,
    /// When it was sent.
    sent_at: Option<Instant>,
    /// Whether it may have written to the database on its own, so that the position of what it wrote counts. A statement
    /// behind a `BEGIN` not answered yet may have.
    writes: bool,
    /// Whether it may have done so beside the transaction it ran in.
    beside: bool,
    /// Whether the client asks what became of it where its answer is lost.
    settles: bool,
    /// Whether a transaction is open behind it, for a statement that begins or ends one.
    leaves_open: Option<bool>,
    /// Whether it is a `ROLLBACK`.
    rolls_back: bool,
    /// What is known of the session as it runs, for a `BEGIN`.
    #[cfg_attr(not(feature = "tokio"), allow(dead_code))]
    meets: Meets,
}

/// What a `BEGIN` meets in its session, as far as the client can know when it sends it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Meets {
    /// A transaction, a joined one or a migration that nothing sent before it can end, so the server refuses it.
    Something,
    /// Nothing: no other call awaited an answer, and what calls given up on had open was taken back.
    Nothing,
    /// What the requests before it leave there, whose answers were awaited.
    #[default]
    Unknown,
}

/// Why a connection is closed whose session may hold the transaction of another call.
const SHARED: &str =
    "a call was given up while others used its connection, and a ROLLBACK could have ended a transaction of theirs";

/// How a subscription ended: by the application, quietly, or by the server or the connection, with an error read
/// after the notifications before it.
#[derive(Debug)]
enum End {
    Quiet,
    Failed(Error),
}

/// A subscription's notifications that the application has not read, and how it ended.
#[derive(Debug)]
struct SubscriptionQueue {
    /// Whether a handle reads it; the notifications of one nobody reads are dropped as they arrive.
    owned: bool,
    items: VecDeque<Notification>,
    /// How it ended, once it did.
    end: Option<End>,
    waker: Option<Waker>,
}

#[derive(Debug)]
struct PingWait {
    sent: Instant,
    result: Option<Result<Duration>>,
    waker: Option<Waker>,
}

/// One connection's requests and their answers.
#[derive(Debug)]
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct Session {
    core: Core,
    slots: HashMap<u32, Slot>,
    pings: VecDeque<Option<u64>>,
    ping_waits: HashMap<u64, PingWait>,
    next_token: u64,
    heartbeat: Option<Duration>,
    cancel_grace: Duration,
    row_buffer_bytes: usize,
    cancelled_rows_bytes: usize,
    last_sent: Instant,
    last_received: Instant,
    eof: bool,
    resume: bool,
    timers_changed: bool,
    lost: Option<Arc<std::io::Error>>,
    wakers: Vec<Waker>,
    subscriptions: HashMap<String, SubscriptionQueue>,
    subscription_buffer: usize,
    /// Set when a cancelled request's grace ran out, which closed the connection.
    grace_lapsed: bool,
    /// Woken once no request is left awaiting its answer.
    idle_waker: Option<Waker>,
    /// The requests the connection's end failed before they were written, which never reached the server: a
    /// transaction tells by it a statement the session never received from one it did, a `SessionTerminated` failing
    /// either (`conventions.md#retrying-transactions`). It holds no more than the requests queued when the connection
    /// ended, once.
    unwritten: HashSet<u32>,
    /// The last statement sent that may have begun a transaction, or may have ended one so that the next `BEGIN` can. The
    /// client's own `COMMIT` is none, since the `BEGIN` before it is.
    boundary: Option<u32>,
    /// The `Connect` the core sent again without what its server does not know, and the one its caller awaits.
    repeated: Option<(u32, u32)>,
    /// What receives each statement's answer.
    handler: Option<AnswerHandler>,
    /// The event the handler is being told of, which waits for it, as every event behind it does.
    told_of: Option<Event>,
    /// The answer the handler is still to be told of, by whoever lets the session's lock go next.
    telling: Option<StatementAnswer>,
    /// How many answers there were to tell: the token of the last.
    tellings: u64,
    /// The thread that runs the handler.
    teller: Option<std::thread::ThreadId>,
    /// Whether a commit that was written and never answered is reported as one of unknown outcome.
    unknown_commit_outcomes: bool,
    /// Whether every request asks so once the server told of its group.
    asks_outcomes: bool,
    database: String,
    /// What the witness is still to be told, `None` without one.
    notices: Option<Vec<Notice>>,
    end_told: bool,
    /// Whether the connection's end failed a request that awaited its answer.
    failed_in_use: bool,
    liveness: Option<(Duration, Duration)>,
    /// When a connection that awaits an answer asks whether its server is there.
    probe_due: Option<Instant>,
    /// The Ping that asks it.
    probing: Option<Probe>,
    /// Whether reading was held back when the frames read so far were handled.
    held_back: bool,
    /// Whether the connection was closed since nothing came after such a Ping.
    silent: bool,
}

#[derive(Clone, Copy, Debug)]
struct Probe {
    token: u64,
    sent: Instant,
    /// How long nothing may arrive before the server is taken for gone, `None` on a connection that does not count it.
    within: Option<Duration>,
    /// How long nothing arrived up to `last`, counted in steps.
    silent: Duration,
    last: Instant,
    way: PingWay,
}

/// How far a Ping has come: behind other bytes to write, with those being written, or on its way to the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PingWay {
    Waiting,
    Leaving,
    Left,
}

/// In how many steps the silence of a server is counted.
const SILENCE_STEPS: u32 = 10;

/// Which part of a step the last look is, with which the last of them ends.
const LAST_LOOK: u32 = 5;

impl Probe {
    fn heard(&mut self, now: Instant) {
        (self.silent, self.last) = (Duration::ZERO, now);
    }

    /// How long the next step is, of a silence that may last this long.
    fn step(&self, within: Duration) -> Duration {
        let (step, left) = (within / SILENCE_STEPS, within.saturating_sub(self.silent));
        let look = step / LAST_LOOK;
        left.checked_sub(look).filter(|before| !before.is_zero()).map_or(look, |before| step.min(before))
    }

    /// Counts the step that is due at `now` and returns whether the silence has lasted too long. No step counts for more than
    /// its length. When the process or its machine stood still, what waits in the socket has not been read yet and is no
    /// silence of the server's, and whoever runs the timers may come before whoever reads. So the last step is a short
    /// look, which gives the reader a turn after the step before, and a late look comes again.
    fn is_silent(&mut self, now: Instant) -> bool {
        let Some(within) = self.within else {
            return false;
        };
        let (step, passed) = (self.step(within), now.saturating_duration_since(self.last));
        let is_last = self.silent + step >= within;
        self.last = now;
        if is_last && passed > step * 2 {
            return false;
        }
        self.silent += step;
        is_last
    }
}

/// Whether an answer ended since its connection did.
fn is_cut(error: &Error) -> bool {
    match error {
        Error::Connection(_) | Error::Protocol(_) => true,
        Error::TransactionOutcomeUnknown(unknown) => unknown.cause().is_some(),
        _ => false,
    }
}

fn outcome(written: bool) -> RequestOutcome {
    if written { RequestOutcome::Unknown } else { RequestOutcome::NotSent }
}

/// The memory a buffered row takes, about: its document's bytes and its decoded values.
fn cost(row: &CoreRow, size: usize) -> usize {
    size + row.len() * std::mem::size_of::<Value>() + std::mem::size_of::<CoreRow>()
}

impl Session {
    pub(crate) fn new(config: &Config, now: Instant) -> Self {
        Self {
            core: Core::default(),
            slots: HashMap::new(),
            pings: VecDeque::new(),
            ping_waits: HashMap::new(),
            next_token: 1,
            heartbeat: config.heartbeat_interval,
            cancel_grace: config.cancel_grace,
            row_buffer_bytes: config.row_buffer_bytes.max(1),
            cancelled_rows_bytes: config.cancelled_rows_bytes,
            last_sent: now,
            last_received: now,
            eof: false,
            resume: false,
            timers_changed: false,
            lost: None,
            wakers: Vec::new(),
            subscriptions: HashMap::new(),
            subscription_buffer: config.subscription_buffer.max(1),
            grace_lapsed: false,
            idle_waker: None,
            unwritten: HashSet::new(),
            boundary: None,
            repeated: None,
            handler: config.statement_answered.clone(),
            told_of: None,
            telling: None,
            tellings: 0,
            teller: None,
            unknown_commit_outcomes: config.unknown_commit_outcomes,
            asks_outcomes: config.opening.asks_outcomes,
            database: config.database.clone(),
            notices: config.opening.witnessed.then(Vec::new),
            end_told: false,
            failed_in_use: false,
            liveness: config.opening.liveness,
            probe_due: None,
            probing: None,
            held_back: false,
            silent: false,
        }
    }

    /// The protocol core, for what it reports about the connection.
    pub(crate) fn core(&self) -> &Core {
        &self.core
    }

    /// Whether the connection stopped reading: it faulted, its stream ended, or it was closed.
    pub(crate) fn is_stopped(&self) -> bool {
        self.core.is_stopped()
    }

    /// When the server last sent a frame.
    pub(crate) fn last_received(&self) -> Instant {
        self.last_received
    }

    /// The callers to wake, since the last call.
    #[cfg_attr(not(feature = "tokio"), allow(dead_code))]
    pub(crate) fn take_wakers(&mut self) -> Vec<Waker> {
        std::mem::take(&mut self.wakers)
    }

    /// What the witness is to be told, since the last call.
    pub(crate) fn take_notices(&mut self) -> Vec<Notice> {
        self.notices.as_mut().map(std::mem::take).unwrap_or_default()
    }

    fn notice(&mut self, notice: Notice) {
        if let Some(notices) = &mut self.notices {
            notices.push(notice);
        }
    }

    /// Tells once how the connection ended, unless the client closed it.
    fn tell_end(&mut self) {
        if std::mem::replace(&mut self.end_told, true) {
            return;
        }
        let ending = match self.core.failure() {
            Some(Failure::Terminated(_) | Failure::Ended(_)) => Ending::Noticed,
            Some(Failure::Closed(_)) if self.silent => Ending::Silent,
            Some(Failure::Closed(_)) if !self.grace_lapsed => return,
            _ if self.failed_in_use => Ending::InUse,
            _ => Ending::Idle,
        };
        self.notice(Notice::Ended(ending));
    }

    /// Whether the silence of the server is counted while it owes an answer.
    pub(crate) fn counts_silence(&self) -> bool {
        self.liveness.is_some() && self.is_of_a_group()
    }

    /// Whether the server told of its group.
    fn is_of_a_group(&self) -> bool {
        self.core.server_report().is_some()
    }

    /// Whether the whole answer of this request came, or waits for its caller to make room for it.
    #[cfg(feature = "blocking")]
    pub(crate) fn has_answered(&self, id: u32) -> bool {
        self.is_paused() || self.slots.get(&id).is_none_or(|slot| slot.terminal.is_some())
    }

    fn awaits_an_answer(&self) -> bool {
        self.slots.values().any(|s| s.terminal.is_none())
    }

    /// Asks with a Ping whether the server is there, `awaiting` only while a request awaits its answer: when nothing
    /// arrives in time, the connection is closed (`server-groups.md#timers`). `within` is that time in place of the
    /// connection's own. No second Ping follows one under way, which has `within` from now on.
    pub(crate) fn probe(&mut self, awaiting: bool, within: Option<Duration>, now: Instant) {
        if self.core.phase() != Phase::Ready || (awaiting && !self.awaits_an_answer()) {
            return;
        }
        if let Some(probing) = &mut self.probing {
            if within.is_some() {
                probing.within = within;
                probing.heard(now);
                self.timers_changed = true;
            }
            return;
        }
        let token = self.next_token;
        if self.core.ping(&token.to_le_bytes()).is_ok() {
            self.next_token += 1;
            self.pings.push_back(Some(token));
            let within = within.or(self.liveness.map(|(_, within)| within));
            let (silent, way) = (Duration::ZERO, PingWay::Waiting);
            self.probing = Some(Probe { token, sent: now, within, silent, last: now, way });
            (self.probe_due, self.timers_changed) = (None, true);
        }
    }

    /// Has the next such Ping sent once a request awaited its answer long enough.
    fn await_a_probe(&mut self, now: Instant) {
        if let Some((every, _)) = self.liveness
            && self.probing.is_none()
            && self.probe_due.is_none()
            && self.is_of_a_group()
            && self.awaits_an_answer()
        {
            (self.probe_due, self.timers_changed) = (Some(now + every), true);
        }
    }

    /// When the next step of the silence after a Ping is counted; time in which the client reads nothing does not count.
    fn silence_counted(&self) -> Option<Instant> {
        let probing = self.probing?;
        let within = probing.within?;
        (!self.held_back && self.told_of.is_none() && !self.is_paused()).then(|| probing.last + probing.step(within))
    }

    /// Whether a caller took rows from a buffer that held reading back, since the last call.
    pub(crate) fn take_resume(&mut self) -> bool {
        std::mem::take(&mut self.resume)
    }

    /// Whether a timer was added or brought forward since the last call, so a transport that sleeps until the next
    /// deadline wakes to take the new one.
    #[cfg_attr(not(feature = "tokio"), allow(dead_code))]
    pub(crate) fn take_timers_changed(&mut self) -> bool {
        std::mem::take(&mut self.timers_changed)
    }

    /// The bytes to write.
    pub(crate) fn take_outgoing(&mut self) -> Vec<u8> {
        if let Some(probing) = self.probing.as_mut().filter(|probing| probing.way == PingWay::Waiting) {
            probing.way = PingWay::Leaving;
        }
        self.core.take_outgoing()
    }

    /// Records that a part of the bytes to write has left at `now`. Up to the Ping, which waits behind them, that is a sign
    /// of life: no Pong can come yet.
    pub(crate) fn leaving(&mut self, now: Instant) {
        self.last_sent = now;
        if let Some(probing) = self.probing.as_mut().filter(|probing| probing.way != PingWay::Left) {
            probing.heard(now);
        }
    }

    /// Records that the bytes taken last were written at `now`.
    pub(crate) fn sent(&mut self, now: Instant) {
        self.leaving(now);
        if let Some(probing) = self.probing.as_mut().filter(|probing| probing.way == PingWay::Leaving) {
            probing.way = PingWay::Left;
        }
    }

    /// Whether a result's unread rows fill its buffer, or a subscription's unread notifications reach their bound,
    /// so the connection stops reading the socket.
    pub(crate) fn is_paused(&self) -> bool {
        self.slots.values().any(|s| !s.abandoned && !s.rows.is_empty() && s.bytes >= self.row_buffer_bytes)
            || (self.awaits_nothing()
                && self.subscriptions.values().any(|s| s.owned && s.items.len() >= self.subscription_buffer))
    }

    /// Whether no request awaits its answer and no caller its Pong: a full subscription stops reading only then, as
    /// stopping would otherwise hold an answer behind notifications nobody read, and the server's own bound on unread
    /// pushes protects the connection meanwhile (`conventions.md#subscriptions`).
    fn awaits_nothing(&self) -> bool {
        self.slots.values().all(|s| s.terminal.is_some()) && self.ping_waits.values().all(|w| w.result.is_some())
    }

    /// The requests awaiting their answers that a caller still reads, as against ones given up on.
    pub(crate) fn awaited_requests(&self) -> usize {
        self.slots.values().filter(|s| !s.abandoned).count()
    }

    /// Whether no request awaits its answer; `waker` is woken once none does.
    pub(crate) fn poll_idle(&mut self, waker: Option<&Waker>) -> Poll<()> {
        if self.slots.is_empty() || self.core.is_stopped() {
            return Poll::Ready(());
        }
        if let Some(waker) = waker {
            self.idle_waker = Some(waker.clone());
        }
        Poll::Pending
    }

    /// Whether the connection may be handed to another caller.
    pub(crate) fn is_reusable(&self) -> bool {
        self.core.is_reusable()
    }

    /// The error of a command the core refused before writing it: the connection's end when it had ended, and
    /// otherwise a refusal for what the command holds or for a limit, a connection that used every request identifier
    /// among them, which has not ended but takes no further request (`conventions.md#telemetry`).
    fn refusal(&self, error: CommandError) -> Error {
        match error {
            CommandError::Stopped(failure) => self.failure_error(&failure, false, None),
            other => Error::refused(other.to_string()),
        }
    }

    /// The error a core failure becomes for a request, written or not.
    fn failure_error(&self, failure: &Failure, written: bool, reason: Option<CancelReason>) -> Error {
        let outcome = outcome(written);
        match failure {
            Failure::Withdrawn => Error::Cancelled(Cancelled {
                reason: reason.unwrap_or(CancelReason::Abandoned),
                sent: false,
                server: None,
                session_state: None,
            }),
            Failure::Fault(fault) => Error::Protocol(ProtocolFault { fault: fault.clone(), outcome: Some(outcome) }),
            Failure::Terminated(error) => Error::Server(error.clone()),
            Failure::Ended(ended) => Error::SessionEnded(ended.clone()),
            Failure::StreamEnded => {
                Error::connection("the server closed the connection before the answer arrived", outcome)
            }
            Failure::Lost(message) => {
                let mut error = ConnectionError::new(format!("the connection failed: {message}"), outcome);
                if let Some(io) = &self.lost {
                    error.source = Some(io.clone());
                }
                Error::Connection(error)
            }
            Failure::Closed(None) => Error::connection("the connection was closed", outcome),
            Failure::Closed(Some(reason)) => {
                let error = ConnectionError::new(format!("the connection was closed: {reason}"), outcome);
                Error::Connection(if self.grace_lapsed { error.timed_out() } else { error })
            }
            Failure::ResetFailed(error) => Error::Connection(
                ConnectionError::new("a session reset failed, so the connection is closed", outcome)
                    .with_source(error.clone()),
            ),
        }
    }

    /// The error of the connection itself, for a call made after it stopped.
    pub(crate) fn stopped_error(&self) -> Error {
        match self.core.failure() {
            Some(failure) => self.failure_error(failure, false, None),
            None => Error::connection("the connection was closed", RequestOutcome::NotSent),
        }
    }

    /// Sends a `Connect` and returns its identifier.
    pub(crate) fn connect(&mut self, connect: &Connect) -> Result<u32> {
        let id = self.core.connect(connect).map_err(|e| self.refusal(e))?;
        self.slots.insert(id, Slot::default());
        self.dispatch(Instant::now());
        Ok(id)
    }

    /// Sends a `ResetSession` and returns its identifier.
    pub(crate) fn reset(&mut self) -> Result<u32> {
        self.refuse_teller()?;
        let id = self.core.reset().map_err(|e| self.refusal(e))?;
        self.slots.insert(id, Slot::default());
        Ok(id)
    }

    /// Sends a statement, written once the pending window has room for it, and returns its identifier. The failure of a
    /// transaction's is settled into the transaction's record as the session reads it, before any caller reads the answer
    /// and also when none does.
    pub(crate) fn execute(
        &mut self,
        request: &ExecuteMql,
        timeout: Option<Duration>,
        now: Instant,
        sender: &Sender,
    ) -> Result<u32> {
        let watch = match sender {
            Sender::Transaction(watch) => watch.clone(),
            Sender::Batch(record) => Some(record.clone()),
            _ => None,
        };
        self.send(request, timeout, now, sender, Slot { watch, ..Slot::default() })
    }

    /// Sends a `SUBSCRIBE`, whose subscription a handle reads from the moment its `MqlOk` is read.
    pub(crate) fn subscribe(&mut self, request: &ExecuteMql, timeout: Option<Duration>, now: Instant) -> Result<u32> {
        let sender = Sender::Application { collected: true };
        self.send(request, timeout, now, &sender, Slot { subscribe: true, ..Slot::default() })
    }

    /// Takes back what a call given up on may have left open, with a `ROLLBACK` nobody awaits, whose answer is read and
    /// dropped. Where that could end the transaction of another call on the connection, whose statements would then commit one by
    /// one, it closes the connection instead, which tells every call so.
    pub(crate) fn take_back(&mut self, record: &Watch, now: Instant) {
        self.roll_back_or_close(!self.is_shared(record), now);
    }

    /// Whether the session may hold the transaction of another call than the one of `record`, whose `ROLLBACK` would end it.
    pub(crate) fn is_shared(&self, record: &Watch) -> bool {
        self.boundary.is_some_and(|id| !record.is_bounded_by(id))
    }

    fn roll_back_or_close(&mut self, is_its_own: bool, now: Instant) {
        if is_its_own {
            let slot = Slot { abandoned: true, ..Slot::default() };
            let _ = self.send(&plain(ROLLBACK), None, now, &Sender::Transaction(None), slot);
        } else {
            self.close(Some(SHARED), now);
        }
    }

    /// Sends `UNSUBSCRIBE` for a subscription, which stops being routed once it is answered; a detached one is not
    /// awaited.
    pub(crate) fn unsubscribe(&mut self, subscription: &str, detached: bool, now: Instant) -> Result<u32> {
        let request = ExecuteMql {
            mql: "UNSUBSCRIBE @subscription".to_owned(),
            parameters: vec![Parameter::new("subscription", Param::String(subscription.to_owned()))],
            options: RequestOptions::default(),
        };
        let slot = Slot { abandoned: detached, releases: Some(subscription.to_owned()), ..Slot::default() };
        self.send(&request, None, now, &Sender::Application { collected: true }, slot)
    }

    /// Whether a statement sent now commits in a transaction of its own: the session holds no transaction, joined
    /// transaction or migration, as the answer read last reports it, and no request awaits its answer, which could change
    /// what the session holds before the statement runs. A named statement the session runs inside a transaction is
    /// refused and ends it, and a statement's text never decides.
    fn commits_alone(&self) -> bool {
        let held = [SessionState::TRANSACTION, SessionState::JOINED_TRANSACTION, SessionState::MIGRATION];
        let state = self.core.session_state();
        self.slots.values().all(|s| s.terminal.is_some()) && !held.into_iter().any(|bit| state.contains(bit))
    }

    fn send(
        &mut self,
        request: &ExecuteMql,
        timeout: Option<Duration>,
        now: Instant,
        sender: &Sender,
        slot: Slot,
    ) -> Result<u32> {
        self.refuse_teller()?;
        let mut commits = None;
        let held = [SessionState::TRANSACTION, SessionState::JOINED_TRANSACTION, SessionState::MIGRATION];
        // Of the statements sent before it and not answered yet, the last that begins or ends a transaction decides.
        let last = self.slots.iter().filter(|(_, s)| s.terminal.is_none() && s.leaves_open.is_some());
        let last = last.max_by_key(|(id, _)| **id).map(|(_, s)| s);
        let taken_back = last.map(|s| s.rolls_back);
        let last = last.and_then(|s| s.leaves_open);
        let inside = last.unwrap_or_else(|| held.into_iter().any(|bit| self.core.session_state().contains(bit)));
        // The server may still refuse a BEGIN it has not answered, and what stands behind it then commits by itself.
        let surely_inside = inside && last.is_none();
        let first = |word: &str| leading_word(&request.mql).is_some_and(|w| w.eq_ignore_ascii_case(word));
        // What commits beside the transaction is saved whatever becomes of that, whoever sent it.
        let may_stay = inside && may_commit_beside_its_transaction(&request.mql);
        let beside = may_stay && matches!(sender, Sender::Batch(_));
        let writes = match sender {
            Sender::Application { .. } | Sender::Begin(_) | Sender::Transaction(_) | Sender::Batch(_) => {
                request.options.read.is_none()
                    && if surely_inside { may_stay || first("COMMIT") } else { !first("ROLLBACK") && !first("BEGIN") }
            }
            Sender::Question => false,
            Sender::Commit { .. } => true,
        };
        let leaves_open = match sender {
            Sender::Commit { .. } => Some(false),
            Sender::Question => None,
            _ if first("BEGIN") => Some(true),
            _ if first("COMMIT") || first("ROLLBACK") => Some(false),
            _ => None,
        };
        let settles = matches!(sender, Sender::Commit { settles: true, .. });
        let alone = self.slots.values().all(|s| s.terminal.is_some());
        // Only a COMMIT or a ROLLBACK ends a transaction, but any failed statement a migration.
        let stays = alone || !self.core.session_state().contains(SessionState::MIGRATION);
        // Behind the answers of calls given up on, which nobody awaits, nothing is open once a ROLLBACK stands last among them.
        let awaited = self.slots.values().any(|s| s.terminal.is_none() && !s.abandoned);
        let meets = match (surely_inside && stays, alone || !awaited && taken_back.unwrap_or(!inside)) {
            (true, _) => Meets::Something,
            (false, true) => Meets::Nothing,
            (false, false) => Meets::Unknown,
        };
        let is_boundary = match sender {
            Sender::Commit { .. } => false,
            _ => first("COMMIT") || (first("BEGIN") || first("JOIN")) && meets != Meets::Something,
        };
        let sent = if self.unknown_commit_outcomes || (self.asks_outcomes && self.is_of_a_group()) {
            let mut asking = request.clone();
            asking.options.report_commit_outcome = true;
            if matches!(sender, Sender::Application { .. })
                && asking.options.transaction_id.is_none()
                && asking.options.read.is_none()
                && self.commits_alone()
            {
                asking.options.transaction_id = Some(fresh_transaction());
            }
            commits = if let Sender::Commit { begun, .. } = sender { *begun } else { asking.options.transaction_id };
            self.core.execute(&asking)
        } else {
            self.core.execute(request)
        };
        let id = sent.map_err(|e| self.refusal(e))?;
        if is_boundary {
            self.boundary = Some(id);
            if let Sender::Begin(record) | Sender::Transaction(Some(record)) | Sender::Batch(record) = sender {
                record.bounded(id);
            }
        }
        let timeout = timeout.map(|t| (now.checked_add(t).unwrap_or(now + Duration::from_secs(86_400 * 365)), t));
        self.timers_changed |= timeout.is_some();
        let paused = self.is_paused();
        let mql = self.handler.is_some().then(|| request.mql.clone());
        self.slots.insert(
            id,
            Slot {
                timeout,
                mql,
                commits,
                sent_at: Some(now),
                writes,
                beside,
                settles,
                leaves_open,
                rolls_back: first(ROLLBACK),
                meets,
                ..slot
            },
        );
        self.await_a_probe(now);
        // A request awaiting its answer makes the connection read past a full subscription.
        if paused && !self.is_paused() {
            self.resume = true;
        }
        Ok(id)
    }

    /// The next notification of a subscription, in the order they arrived; `None` once it ended without an error,
    /// and its error, last, once the server or the connection ended it.
    pub(crate) fn poll_notification(
        &mut self,
        subscription: &str,
        waker: Option<&Waker>,
    ) -> Poll<Option<Result<Notification>>> {
        let paused = self.is_paused();
        let Some(queue) = self.subscriptions.get_mut(subscription) else {
            return Poll::Ready(None);
        };
        if let Some(item) = queue.items.pop_front() {
            if paused && !self.is_paused() {
                self.resume = true;
            }
            return Poll::Ready(Some(Ok(item)));
        }
        if let Some(end) = queue.end.take() {
            self.subscriptions.remove(subscription);
            return Poll::Ready(match end {
                End::Quiet => None,
                End::Failed(error) => Some(Err(error)),
            });
        }
        if let Some(waker) = waker {
            queue.waker = Some(waker.clone());
        }
        Poll::Pending
    }

    /// Stops reading a subscription: its unread notifications, and those that arrive later, are dropped.
    pub(crate) fn forget_subscription(&mut self, subscription: &str) {
        let paused = self.is_paused();
        if let Some(queue) = self.subscriptions.get_mut(subscription) {
            if queue.end.is_some() {
                self.subscriptions.remove(subscription);
            } else {
                queue.owned = false;
                queue.items.clear();
                queue.waker = None;
            }
        }
        if paused && !self.is_paused() {
            self.resume = true;
        }
    }

    /// Whether a subscription still delivers: neither it nor its connection has ended.
    pub(crate) fn is_subscribed(&self, subscription: &str) -> bool {
        self.subscriptions.get(subscription).is_some_and(|q| q.end.is_none())
    }

    /// Ends a subscription's queue: quietly, dropping what was not read, or with an error after what was.
    fn end_subscription(&mut self, subscription: &str, end: End) {
        let paused = self.is_paused();
        let Some(queue) = self.subscriptions.get_mut(subscription) else {
            return;
        };
        if !queue.owned {
            self.subscriptions.remove(subscription);
            return;
        }
        if matches!(end, End::Quiet) {
            queue.items.clear();
        }
        queue.end = Some(end);
        if let Some(waker) = queue.waker.take() {
            self.wakers.push(waker);
        }
        if paused && !self.is_paused() {
            self.resume = true;
        }
    }

    fn notify(&mut self, subscription: &str, notification: Notification) {
        if let Some(queue) = self.subscriptions.get_mut(subscription)
            && queue.owned
            && queue.end.is_none()
        {
            queue.items.push_back(notification);
            if let Some(waker) = queue.waker.take() {
                self.wakers.push(waker);
            }
        }
    }

    /// Sends a Ping whose Pong a caller awaits, returning the token its round trip is reported under.
    pub(crate) fn ping(&mut self, now: Instant) -> Result<u64> {
        self.refuse_teller()?;
        let token = self.next_token;
        self.core.ping(&token.to_le_bytes()).map_err(|e| self.refusal(e))?;
        self.next_token += 1;
        self.pings.push_back(Some(token));
        let paused = self.is_paused();
        self.ping_waits.insert(token, PingWait { sent: now, result: None, waker: None });
        if paused && !self.is_paused() {
            self.resume = true;
        }
        Ok(token)
    }

    /// The round trip of a caller's Ping, once its Pong arrived or the connection failed.
    pub(crate) fn poll_ping(&mut self, token: u64, waker: Option<&Waker>) -> Poll<Result<Duration>> {
        let Some(wait) = self.ping_waits.get_mut(&token) else {
            return Poll::Ready(Err(Error::connection("the Ping is unknown", RequestOutcome::Unknown)));
        };
        if let Some(result) = wait.result.take() {
            self.ping_waits.remove(&token);
            return Poll::Ready(result);
        }
        if let Some(waker) = waker {
            wait.waker = Some(waker.clone());
        }
        Poll::Pending
    }

    /// Forgets a caller's Ping that nobody awaits any more; its Pong is still matched when it arrives.
    #[cfg_attr(not(feature = "tokio"), allow(dead_code))]
    pub(crate) fn forget_ping(&mut self, token: u64) {
        self.ping_waits.remove(&token);
        for entry in &mut self.pings {
            if *entry == Some(token) {
                *entry = None;
            }
        }
    }

    /// How the answer of request `id` began, once it did.
    pub(crate) fn poll_answer(&mut self, id: u32, waker: Option<&Waker>) -> Poll<Result<Started>> {
        let Some(slot) = self.slots.get_mut(&id) else {
            return Poll::Ready(Err(Error::connection("the request is unknown", RequestOutcome::Unknown)));
        };
        // Rows that arrived before the connection ended are read before its failure.
        let failed = matches!(&slot.terminal, Some(Err(error)) if slot.rows.is_empty() || !is_cut(error));
        if let Some(schema) = &slot.schema
            && !failed
        {
            return Poll::Ready(Ok(Started::Rows(Arc::clone(schema))));
        }
        if slot.terminal.is_some() {
            let slot = self.slots.remove(&id).unwrap_or_default();
            return Poll::Ready(slot.terminal.unwrap_or_else(|| Err(self.stopped_error())).map(Started::Done));
        }
        if let Some(waker) = waker {
            slot.waker = Some(waker.clone());
        }
        Poll::Pending
    }

    /// The next row of request `id`'s answer, `None` once it ended; [`Session::take_end`] then tells how.
    pub(crate) fn poll_row(&mut self, id: u32, waker: Option<&Waker>) -> Poll<Option<Result<CoreRow>>> {
        let paused = self.is_paused();
        let Some(slot) = self.slots.get_mut(&id) else {
            return Poll::Ready(Some(Err(Error::connection("the request is unknown", RequestOutcome::Unknown))));
        };
        if let Some((row, cost, body)) = slot.rows.pop_front() {
            slot.bytes -= cost;
            slot.undelivered = slot.undelivered.saturating_sub(body);
            if paused && !self.is_paused() {
                self.resume = true;
            }
            return Poll::Ready(Some(Ok(row)));
        }
        match &slot.terminal {
            Some(Ok(_)) => Poll::Ready(None),
            Some(Err(_)) => match self.slots.remove(&id).and_then(|slot| slot.terminal) {
                Some(Err(error)) => Poll::Ready(Some(Err(error))),
                _ => Poll::Ready(None),
            },
            None => {
                if let Some(waker) = waker {
                    slot.waker = Some(waker.clone());
                }
                Poll::Pending
            }
        }
    }

    /// The terminal answer of a request whose rows ran out, removing the request.
    pub(crate) fn take_end(&mut self, id: u32) -> Option<Terminal> {
        self.slots.remove(&id).and_then(|slot| slot.terminal).and_then(Result::ok)
    }

    /// Gives up on a request nobody will read: one not written is withdrawn, one written gets a `CancelRequest`,
    /// and its rows are dropped as they arrive.
    pub(crate) fn abandon(&mut self, id: u32, now: Instant) {
        let Some(slot) = self.slots.get_mut(&id) else {
            return;
        };
        slot.abandoned = true;
        slot.rows.clear();
        slot.held.clear();
        slot.bytes = 0;
        slot.undelivered = 0;
        slot.waker = None;
        if let Some(terminal) = &slot.terminal {
            // Nobody asks any more what became of the transaction whose `COMMIT` this was.
            let doubtful = |error: &Error| is_cut(error) || matches!(error, Error::TransactionOutcomeUnknown(_));
            let lost = slot.settles && terminal.as_ref().is_err_and(doubtful);
            self.slots.remove(&id);
            if lost {
                self.write_lost();
            }
            return;
        }
        self.cancel(id, CancelReason::Abandoned, now);
    }

    /// Gives up on a `BEGIN TRANSACTION` of the client's own. Nobody learns whether it began, so behind one written goes a
    /// `ROLLBACK` nobody awaits, before the connection's next statement, which the server refuses when nothing had begun. Not
    /// where the session held something already: the server refuses the `BEGIN` there, and the `ROLLBACK` would end that. Where
    /// another answer was awaited as it was sent, or another call's `BEGIN` stands behind it, nobody knows whose transaction the
    /// `ROLLBACK` would end, so the connection closes.
    #[cfg_attr(not(feature = "tokio"), allow(dead_code))]
    pub(crate) fn abandon_begin(&mut self, id: u32, now: Instant) {
        let slot = self.slots.get(&id);
        let refused = slot.is_none_or(|slot| slot.meets == Meets::Something || matches!(slot.terminal, Some(Err(_))));
        let began = slot.is_some_and(|slot| slot.meets == Meets::Nothing || slot.terminal.is_some());
        let may_have_begun = !refused && !self.is_queued(id);
        self.abandon(id, now);
        if may_have_begun {
            self.roll_back_or_close(began && self.boundary == Some(id), now);
        }
    }

    /// Cancels a statement: one not written is withdrawn, one written gets one `CancelRequest`, and its own answer
    /// settles it unless the grace runs out first.
    pub(crate) fn cancel(&mut self, id: u32, reason: CancelReason, now: Instant) {
        self.release(now);
        if self.slots.get(&id).is_none_or(|slot| slot.terminal.is_some()) {
            // Its answer waited for the handler of statement answers alone.
            self.dispatch(now);
            return;
        }
        if let Some(slot) = self.slots.get_mut(&id) {
            slot.reason.get_or_insert(reason);
            slot.timeout = None;
        }
        match self.core.cancel(id) {
            Ok(Cancel::Sent) => {
                let grace = now + self.cancel_grace;
                if let Some(slot) = self.slots.get_mut(&id) {
                    slot.grace = Some(grace);
                    // The caller waits no more for the position of what it wrote.
                    if slot.writes {
                        self.write_lost();
                    }
                }
                self.timers_changed = true;
            }
            // A Connect or a ResetSession cannot be cancelled, so one given up on closes the connection.
            Err(CommandError::NotCancellable(_)) => {
                self.core.close(Some("the application stopped waiting for a request that cannot be cancelled"));
            }
            Ok(Cancel::Withdrawn | Cancel::Nothing) | Err(_) => {}
        }
        self.dispatch(now);
    }

    /// Tells that nobody knows the position of a write, to a server that has positions.
    fn write_lost(&mut self) {
        if self.is_of_a_group() {
            self.notice(Notice::WriteLost);
        }
    }

    /// Tells what the answer to a statement says of positions, and returns the one it told.
    fn note_answer(&mut self, id: u32, succeeded: bool) -> Option<Position> {
        let group = self.core.server_report()?.group;
        let holds = holds_transaction(self.core.session_state());
        let slot = self.slots.get(&id)?;
        let sent_at = slot.sent_at?;
        if let Some(AnnotationValue::Int(value)) = slot.annotations.get("mnemic.position") {
            let value = *value;
            let current = slot.annotations.get("mnemic.current") == Some(&AnnotationValue::Bool(true));
            self.notice(Notice::Position { value, current, sent_at });
            return Some(Position { group, value, database: self.database.clone() });
        }
        if succeeded && slot.writes && (!holds || slot.beside) {
            self.write_lost();
        }
        None
    }

    /// Runs what is due at `now`: request timeouts, lapsed cancellation graces, which close the connection, and the
    /// heartbeat's Ping after an interval without sending anything.
    pub(crate) fn on_timer(&mut self, now: Instant) {
        let due: Vec<(u32, Duration)> = self
            .slots
            .iter()
            .filter_map(|(id, s)| s.timeout.filter(|(at, _)| *at <= now).map(|(_, t)| (*id, t)))
            .collect();
        for (id, timeout) in due {
            self.cancel(id, CancelReason::Timeout(timeout), now);
        }
        if self.slots.values().any(|s| s.grace.is_some_and(|at| at <= now) && s.terminal.is_none()) {
            self.release(now);
            self.grace_lapsed = true;
            self.core.close(Some("a cancelled request's answer did not arrive within the cancellation grace"));
            self.dispatch(now);
        }
        if self.probe_due.is_some_and(|at| at <= now) {
            self.probe_due = None;
            self.probe(true, None, now);
        }
        if self.silence_counted().is_some_and(|at| at <= now)
            && self.probing.as_mut().is_some_and(|probing| probing.is_silent(now))
        {
            self.release(now);
            self.silent = true;
            self.core.close(Some("nothing arrived after a Ping, so the server is taken for gone"));
            self.dispatch(now);
        }
        if let Some(interval) = self.heartbeat
            && self.core.phase() == Phase::Ready
            && now.saturating_duration_since(self.last_sent) >= interval
            && !self.core.has_outgoing()
        {
            let token = self.next_token;
            if self.core.ping(&token.to_le_bytes()).is_ok() {
                self.next_token += 1;
                self.pings.push_back(None);
                self.last_sent = now;
            }
        }
    }

    /// When [`Session::on_timer`] next has something to do.
    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        let mut next = None::<Instant>;
        let mut consider = |at: Instant| next = Some(next.map_or(at, |n| n.min(at)));
        for slot in self.slots.values() {
            if let Some((at, _)) = slot.timeout {
                consider(at);
            }
            if let Some(at) = slot.grace.filter(|_| slot.terminal.is_none()) {
                consider(at);
            }
        }
        if let Some(interval) = self.heartbeat
            && self.core.phase() == Phase::Ready
        {
            consider(self.last_sent + interval);
        }
        if self.core.phase() == Phase::Ready {
            [self.probe_due, self.silence_counted()].into_iter().flatten().for_each(consider);
        }
        next
    }

    /// Takes bytes read from the stream and handles the frames they complete, stopping while a buffer is full.
    pub(crate) fn receive(&mut self, data: &[u8], now: Instant) {
        self.last_received = now;
        if let Some(probing) = &mut self.probing {
            probing.heard(now);
        }
        self.core.feed(data);
        self.process(now);
    }

    /// Takes the end of the server's stream, which the core reads once the frames before it are handled.
    pub(crate) fn end_of_stream(&mut self, now: Instant) {
        self.eof = true;
        self.process(now);
    }

    /// Whether the end of the stream was read.
    pub(crate) fn saw_end(&self) -> bool {
        self.eof
    }

    /// Handles the frames already read, one at a time, while no buffer is full.
    pub(crate) fn process(&mut self, now: Instant) {
        if self.held_back
            && let Some(probing) = &mut self.probing
        {
            probing.heard(now);
        }
        while self.told_of.is_none() && !self.is_paused() && self.core.process_frame() {
            self.dispatch(now);
        }
        if self.eof && self.told_of.is_none() && !self.is_paused() && !self.core.is_stopped() {
            self.core.receive_end();
        }
        self.dispatch(now);
        let held_back = self.is_paused() || self.told_of.is_some();
        self.timers_changed |= self.held_back && !held_back && self.probing.is_some();
        self.held_back = held_back;
    }

    /// Takes a failure of the transport.
    pub(crate) fn lost(&mut self, error: std::io::Error, now: Instant) {
        let message = error.to_string();
        self.release(now);
        self.lost = Some(Arc::new(error));
        self.core.connection_lost(&message);
        self.dispatch(now);
    }

    /// Closes the connection here: every request still awaiting its answer fails, and it takes no more.
    pub(crate) fn close(&mut self, reason: Option<&str>, now: Instant) {
        self.release(now);
        self.core.close(reason);
        self.dispatch(now);
    }

    fn wake(&mut self, id: u32) {
        if let Some(waker) = self.slots.get_mut(&id).and_then(|s| s.waker.take()) {
            self.wakers.push(waker);
        }
    }

    /// The identifier a request's caller awaits it under: a `Connect` sent again answers the one it was sent for.
    fn asked_as(&self, id: u32) -> u32 {
        self.repeated.filter(|(repeated_as, _)| *repeated_as == id).map_or(id, |(_, asked_as)| asked_as)
    }

    fn settle(&mut self, id: u32, terminal: Result<Terminal>) {
        let id = self.asked_as(id);
        let Some(slot) = self.slots.get_mut(&id) else {
            return;
        };
        if let (Some(watch), Err(error)) = (&slot.watch, &terminal) {
            watch.settled(id, error, self.unwritten.contains(&id), slot.reason.is_some());
        }
        let answered = match &terminal {
            Ok(Terminal::Ok(ok, _)) => Some((ok.session_state, ok.transaction_id)),
            Ok(Terminal::End(end, _)) => Some((end.session_state, None)),
            _ => None,
        };
        if let (Some(watch), Some((state, transaction))) = (&slot.watch, answered) {
            watch.answered(id, holds_transaction(state), transaction);
        }
        if slot.abandoned {
            self.slots.remove(&id);
            return;
        }
        // The rows of an answer the server ends in an error are no result. Those of a connection that ended are read before
        // its failure.
        if terminal.as_ref().is_err_and(|error| !is_cut(error)) {
            slot.rows.clear();
            slot.held.clear();
            slot.bytes = 0;
            slot.undelivered = 0;
        }
        slot.terminal = Some(terminal);
        self.wake(id);
    }

    /// The failure of a request that got no answer or not all of it, of unknown outcome when it was written and carries a
    /// commit the connection reports on, cancelled or not, and whether or not rows of it are with the caller already. The
    /// notice that ends a session fails only requests that never ran.
    fn in_doubt(&self, id: u32, error: Error) -> Error {
        let unanswered = matches!(error, Error::Connection(_) | Error::Protocol(_))
            && error.outcome() == Some(RequestOutcome::Unknown);
        match self.slots.get(&id) {
            Some(Slot { commits: Some(transaction), .. }) if unanswered => Error::unanswered(*transaction, error),
            _ => error,
        }
    }

    /// The answer to tell the application of before `event`, the terminal frame of a statement, reaches its caller.
    fn answer_of(&mut self, event: &Event) -> Option<StatementAnswer> {
        let (id, succeeded) = match event {
            Event::ResultEnd { end, .. } => (end.request_id, true),
            Event::MqlOk(ok) => (ok.request_id, true),
            Event::Error { frame, .. } => (frame.request_id, false),
            _ => return None,
        };
        self.handler.as_ref()?;
        let slot = self.slots.get_mut(&id)?;
        let mql = slot.mql.take()?;
        Some(StatementAnswer { mql, succeeded, annotations: slot.annotations.clone() })
    }

    /// The handler with the answer to tell it of, once, by whoever holds the session's lock and lets it go to call it:
    /// the handler never runs under the lock. [`Session::told`] follows, with the token.
    pub(crate) fn take_telling(&mut self) -> Option<(u64, AnswerHandler, StatementAnswer)> {
        let answer = self.telling.take()?;
        self.teller = Some(std::thread::current().id());
        Some((self.tellings, self.handler.clone()?, answer))
    }

    /// The handler returned: the event it was told of, unless somebody could not wait for it, and those behind it go on
    /// to their callers.
    pub(crate) fn told(&mut self, token: u64, now: Instant) {
        self.teller = None;
        if token == self.tellings {
            self.release(now);
            self.process(now);
        }
    }

    /// Lets the event the handler is being told of go on to its caller without waiting for the handler: that caller
    /// stops waiting, or the connection ends.
    fn release(&mut self, now: Instant) {
        if let Some(event) = self.told_of.take() {
            self.handle(event, now);
        }
    }

    /// Refuses a request the handler of statement answers makes on the connection that calls it, whose frames nobody
    /// reads until it returns.
    fn refuse_teller(&self) -> Result<()> {
        if self.teller == Some(std::thread::current().id()) {
            return Err(Error::refused(
                "the handler of statement answers cannot use the connection that calls it: note what the answer says, \
                 return, and use the connection afterwards",
            ));
        }
        Ok(())
    }

    fn dispatch(&mut self, now: Instant) {
        // An event the handler is being told of goes to its caller before any behind it.
        while self.told_of.is_none()
            && let Some(event) = self.core.poll_event()
        {
            if let Some(answer) = self.answer_of(&event) {
                self.tellings += 1;
                self.telling = Some(answer);
                self.told_of = Some(event);
            } else {
                self.handle(event, now);
            }
        }
        if self.told_of.is_some() {
            return;
        }
        if !matches!(self.core.phase(), Phase::Ready | Phase::Unauthenticated) {
            self.fail_pings();
            self.tell_end();
        }
        if (self.slots.is_empty() || self.core.is_stopped())
            && let Some(waker) = self.idle_waker.take()
        {
            self.wakers.push(waker);
        }
    }

    /// Handles one event: settles the request it answers, or hands a push to its subscription.
    #[allow(clippy::too_many_lines)]
    fn handle(&mut self, event: Event, now: Instant) {
        match event {
            Event::ConnectOk(ok) => {
                // The heartbeat starts once a Connect succeeded.
                self.timers_changed = true;
                self.settle(ok.request_id, Ok(Terminal::Connected));
            }
            Event::ConnectRepeated { request_id, repeated_as } => {
                self.repeated = Some((repeated_as, self.asked_as(request_id)));
            }
            Event::ResetOk(ok) => self.settle(ok.request_id, Ok(Terminal::Reset(ok))),
            Event::Schema { request_id, schema } => {
                if let Some(slot) = self.slots.get_mut(&request_id)
                    && !slot.abandoned
                {
                    slot.schema = Some(schema);
                    self.wake(request_id);
                }
            }
            Event::Row { request_id, row, size } => {
                if let Some(slot) = self.slots.get_mut(&request_id)
                    && !slot.abandoned
                {
                    let cost = cost(&row, size);
                    // A row frame's body is the request identifier and the row's document.
                    let body = size + 4;
                    slot.undelivered += body;
                    if slot.grace.is_some() {
                        // Rows that arrive after a cancel wait until the answer says whether they are its outcome,
                        // up to a bound: past it the connection closes, and the request's outcome is unknown.
                        slot.held.push((row, cost, body));
                        if slot.undelivered > self.cancelled_rows_bytes {
                            self.core.close(Some(
                                "a cancelled request's rows passed the bound held until its answer says what they are",
                            ));
                        }
                    } else {
                        slot.rows.push_back((row, cost, body));
                        slot.bytes += cost;
                        self.wake(request_id);
                    }
                }
            }
            Event::Annotations(annotated) => {
                if let Some(slot) = self.slots.get_mut(&annotated.request_id) {
                    slot.annotations = annotated.annotations.into_iter().collect();
                }
            }
            Event::ResultEnd { end, cancelled } => {
                let id = end.request_id;
                if let Some(slot) = self.slots.get_mut(&id) {
                    if cancelled {
                        let error = Error::Cancelled(Cancelled {
                            reason: slot.reason.unwrap_or(CancelReason::Abandoned),
                            sent: true,
                            server: None,
                            session_state: Some(end.session_state),
                        });
                        self.settle(id, Err(error));
                    } else {
                        let position = self.note_answer(id, true);
                        let Some(slot) = self.slots.get_mut(&id) else {
                            return;
                        };
                        let held = std::mem::take(&mut slot.held);
                        for (row, cost, body) in held {
                            slot.bytes += cost;
                            slot.rows.push_back((row, cost, body));
                        }
                        self.settle(id, Ok(Terminal::End(end, position)));
                    }
                }
            }
            Event::MqlOk(ok) => {
                self.answered(&ok, now);
                let position = self.note_answer(ok.request_id, true);
                self.settle(ok.request_id, Ok(Terminal::Ok(ok, position)));
            }
            Event::Error { frame, cancelled } => {
                let id = frame.request_id;
                self.note_answer(id, false);
                let in_doubt = match frame.commit {
                    Some(CommitOutcome::InDoubt(_)) => true,
                    Some(_) => false,
                    None => frame.code == COMMIT_OUTCOME_UNKNOWN,
                };
                if in_doubt && self.slots.get(&id).is_some_and(|s| s.writes && !s.settles) {
                    self.write_lost();
                }
                let error = if cancelled {
                    let reason = self.slots.get(&id).and_then(|s| s.reason).unwrap_or(CancelReason::Abandoned);
                    Error::Cancelled(Cancelled {
                        reason,
                        sent: true,
                        server: Some(frame.to_error()),
                        session_state: Some(frame.session_state),
                    })
                } else {
                    Error::answered(frame.to_error())
                };
                self.settle(id, Err(error));
            }
            Event::RequestFailed { request_id, failure, written } => {
                if !written && !matches!(failure, Failure::Withdrawn) {
                    self.unwritten.insert(request_id);
                }
                self.failed_in_use |= !matches!(failure, Failure::Withdrawn);
                let reason = self.slots.get(&request_id).and_then(|s| s.reason);
                let never_ran = matches!(failure, Failure::Withdrawn | Failure::Terminated(_) | Failure::Ended(_));
                if written && !never_ran && self.slots.get(&request_id).is_some_and(|s| s.writes && !s.settles) {
                    self.write_lost();
                }
                let error = self.failure_error(&failure, written, reason);
                // The notice that ends a session fails a cancelled request as its cancellation: the session never
                // ran it to an outcome, whether a caller still awaits it or dropped it, which is how it cancelled.
                let ended = matches!(failure, Failure::Terminated(_) | Failure::Ended(_));
                let error = match reason {
                    Some(reason) if ended => Error::Cancelled(Cancelled {
                        reason,
                        sent: written,
                        server: error.server_error().cloned(),
                        session_state: None,
                    }),
                    _ => error,
                };
                self.settle(request_id, Err(self.in_doubt(request_id, error)));
            }
            Event::Pong(_) => {
                let token = self.pings.pop_front().flatten();
                if let Some(probe) = self.probing.filter(|probe| Some(probe.token) == token) {
                    self.probing = None;
                    self.notice(Notice::Ponged(now.saturating_duration_since(probe.sent)));
                    self.await_a_probe(now);
                }
                if let Some(token) = token
                    && let Some(wait) = self.ping_waits.get_mut(&token)
                {
                    wait.result = Some(Ok(now.saturating_duration_since(wait.sent)));
                    if let Some(waker) = wait.waker.take() {
                        self.wakers.push(waker);
                    }
                }
            }
            Event::Change(change) => {
                let id = change.subscription_id.clone();
                self.notify(&id, change.into());
            }
            Event::Plugin(event) => {
                let id = event.subscription_id.clone();
                self.notify(&id, event.into());
            }
            Event::SubscriptionEnded(ended) => {
                self.end_subscription(&ended.subscription_id, End::Failed(Error::Server(ended.error)));
            }
            Event::RouteDropped { subscription_id, failure, .. } => {
                let end = failure.map_or(End::Quiet, |f| End::Failed(self.failure_error(&f, false, None)));
                self.end_subscription(&subscription_id, end);
            }
            // The connection's end fails its requests through RequestFailed and its subscriptions through
            // RouteDropped; the schema level is the core's.
            Event::SessionTerminated(_)
            | Event::SessionEnded(_)
            | Event::Faulted(_)
            | Event::Closed(_)
            | Event::StreamEnded
            | Event::SchemaChanged(_) => {}
            Event::ServerGroup(report) => self.notice(Notice::Report(Arc::new(report))),
        }
    }

    /// What an `MqlOk` starts or ends before its request settles: the subscription a `SUBSCRIBE` made, which is
    /// routed from this frame on, and the one an `UNSUBSCRIBE` ended, which stops being routed.
    fn answered(&mut self, ok: &MqlOk, now: Instant) {
        let (subscribe, abandoned, releases) = match self.slots.get(&ok.request_id) {
            Some(slot) => (slot.subscribe, slot.abandoned, slot.releases.clone()),
            None => (false, true, None),
        };
        if let Some(released) = releases {
            self.core.release_subscription(&released);
            self.end_subscription(&released, End::Quiet);
        }
        let Some(made) = &ok.subscription else {
            return;
        };
        let owned = subscribe && !abandoned;
        self.subscriptions
            .insert(made.id.clone(), SubscriptionQueue { owned, items: VecDeque::new(), end: None, waker: None });
        if subscribe && abandoned {
            // The application stopped waiting for a SUBSCRIBE the server made all the same, so it is ended again.
            let _ = self.unsubscribe(&made.id, true, now);
        }
    }

    /// Fails every caller's Ping once the connection takes no more: no Pong will come.
    fn fail_pings(&mut self) {
        if self.ping_waits.values().all(|w| w.result.is_some()) {
            return;
        }
        let error = self.stopped_error();
        self.pings.clear();
        for wait in self.ping_waits.values_mut() {
            if wait.result.is_none() {
                wait.result = Some(Err(error.clone()));
                if let Some(waker) = wait.waker.take() {
                    self.wakers.push(waker);
                }
            }
        }
    }

    /// The session state the last terminal answer reported.
    pub(crate) fn session_state(&self) -> SessionState {
        self.core.session_state()
    }

    /// Whether the connection still serves requests.
    pub(crate) fn is_open(&self) -> bool {
        matches!(self.core.phase(), Phase::Ready | Phase::Unauthenticated)
    }

    /// Whether request `id` still waits for room in the pending window, not yet written.
    #[cfg_attr(not(feature = "tokio"), allow(dead_code))]
    pub(crate) fn is_queued(&self, id: u32) -> bool {
        self.core.is_queued(id)
    }

    /// Whether the connection's end failed request `id` before it was written, so the server never received it.
    pub(crate) fn failed_unwritten(&self, id: u32) -> bool {
        self.unwritten.contains(&id)
    }

    /// The server error that terminated the session, if one did.
    #[allow(dead_code)]
    pub(crate) fn terminated(&self) -> Option<&ServerError> {
        match self.core.failure() {
            Some(Failure::Terminated(error)) => Some(error),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use mnemic_protocol::{Connect, Connection as Core, Options};

    use super::Session;
    use crate::config::Config;
    use crate::telemetry::error_type;
    use crate::transaction::{Sender, plain};

    /// A connection that used every request identifier has not ended but takes no further request, so a statement on
    /// it is refused for that limit, as `Refused`, and is no end of the connection a transaction runs again after
    /// (`conventions.md#telemetry`, `conventions.md#retrying-transactions`).
    #[test]
    fn a_connection_that_used_every_request_identifier_refuses_a_statement() {
        let now = Instant::now();
        let mut session = Session::new(&Config::parse("tcp://app:secret@127.0.0.1:5150/shop").unwrap(), now);
        session.core = Core::new(Options { first_request_id: u32::MAX, ..Options::default() });
        let id = session.connect(&Connect::new("shop", "app", "secret")).unwrap();
        let mut ok = vec![0x80];
        ok.extend_from_slice(&id.to_le_bytes());
        ok.extend_from_slice(&1i32.to_le_bytes());
        ok.extend_from_slice(&1u16.to_le_bytes());
        ok.extend_from_slice(&4u16.to_le_bytes());
        ok.extend_from_slice(b"test");
        let mut frame = u32::try_from(ok.len()).unwrap().to_le_bytes().to_vec();
        frame.extend_from_slice(&ok);
        session.receive(&frame, now);
        assert!(session.is_open(), "the Connect succeeded");
        let refused =
            session.execute(&plain("FROM [A].[B]"), None, now, &Sender::Application { collected: true }).unwrap_err();
        assert_eq!(error_type(&refused), ("Refused".into(), None), "{refused:?}");
        assert!(!refused.ended_connection(), "{refused:?}");
        assert!(session.is_open() && !session.is_reusable(), "the connection has not ended, and is never reused");
    }

    const WITHIN: Duration = Duration::from_secs(5);
    /// A little less.
    const NEARLY: Duration = Duration::from_millis(4700);

    fn frame(opcode: u8, body: &[u8]) -> Vec<u8> {
        let mut frame = u32::try_from(body.len() + 1).unwrap().to_le_bytes().to_vec();
        frame.push(opcode);
        frame.extend_from_slice(body);
        frame
    }

    /// A signed-in connection that sent a Ping at the time given, and the Pong that answers it.
    fn probing(now: Instant) -> (Session, Vec<u8>) {
        let mut config = Config::parse("tcp://app:secret@127.0.0.1:5150/shop").unwrap();
        config.opening.liveness = Some((Duration::from_secs(2), WITHIN));
        config.heartbeat_interval = None;
        let mut session = Session::new(&config, now);
        let id = session.connect(&Connect::new("shop", "app", "secret")).unwrap();
        let mut ok = id.to_le_bytes().to_vec();
        ok.extend_from_slice(&[1, 0, 0, 0, 1, 0, 4, 0]);
        ok.extend_from_slice(b"test");
        session.receive(&frame(0x80, &ok), now);
        let token = session.next_token;
        session.probe(false, None, now);
        assert!(session.is_open() && session.probing.is_some());
        (session, frame(0x71, &token.to_le_bytes()))
    }

    /// Runs the timers when they are due, up to the time given.
    fn run_until(session: &mut Session, until: Instant) {
        while let Some(at) = session.next_deadline().filter(|at| *at <= until && session.is_open()) {
            session.on_timer(at);
        }
    }

    #[test]
    fn a_server_that_sends_nothing_after_a_ping_is_taken_for_gone() {
        let start = Instant::now();
        let (mut session, _) = probing(start);
        run_until(&mut session, start + NEARLY);
        assert!(session.is_open(), "it closed too early");
        run_until(&mut session, start + WITHIN);
        assert!(!session.is_open(), "it waits for longer than it may");
    }

    #[test]
    fn what_arrives_starts_the_silence_anew() {
        let start = Instant::now();
        let (mut session, _) = probing(start);
        let heard = start + Duration::from_secs(4);
        run_until(&mut session, heard);
        session.receive(&[], heard);
        run_until(&mut session, heard + NEARLY);
        assert!(session.is_open(), "it closed too early");
        run_until(&mut session, heard + WITHIN);
        assert!(!session.is_open(), "it waits for longer than it may");
    }

    /// Another server took over the writes: the one before has a short time for a sign of life, also when a Ping was under
    /// way already, which is not sent twice. The Ping after that has the usual time.
    #[test]
    fn a_server_another_took_over_from_has_a_short_time() {
        const SHORT: Duration = Duration::from_secs(2);
        let start = Instant::now();
        let (mut session, pong) = probing(start);
        let sent = session.take_outgoing().len();
        session.sent(start);
        let known = start + Duration::from_secs(4);
        run_until(&mut session, known);
        session.probe(false, Some(SHORT), known);
        assert!(sent > 0 && session.take_outgoing().is_empty(), "a second Ping was sent");
        run_until(&mut session, known + Duration::from_millis(1700));
        assert!(session.is_open(), "its time is the short one from then on");
        session.receive(&pong, known + Duration::from_millis(1700));
        assert!(session.probing.is_none());
        let (again, usual) = (known + SHORT, known + SHORT * 2);
        session.probe(false, Some(SHORT), again);
        run_until(&mut session, again + SHORT);
        assert!(!session.is_open(), "it waits for longer than the short time");

        let (mut session, _) = probing(usual);
        run_until(&mut session, usual + NEARLY);
        assert!(session.is_open(), "a Ping of its own has the usual time");
    }

    /// A process that stood still, as in a debugger or on a laptop that slept, finds its timers due before it has read
    /// what waits in the socket. That is no silence of the server's, however long it already had been silent.
    #[test]
    fn a_pause_of_the_process_is_no_silence() {
        for silent in [0, 100, 2000, 4400, 4700, 4900] {
            let start = Instant::now();
            let (mut session, pong) = probing(start);
            let stopped = start + Duration::from_millis(silent);
            run_until(&mut session, stopped);
            assert!(session.is_open(), "{silent}: it closed too early");
            let woke = stopped + Duration::from_secs(3600);
            session.on_timer(woke);
            assert!(session.is_open(), "{silent}: the pause was taken for silence");
            session.receive(&pong, woke);
            assert!(session.is_open() && session.probing.is_none(), "{silent}: the Pong was not read");
        }
    }

    /// The same when it stood still for less than a step of the silence: whoever runs the timers may come before whoever reads.
    #[test]
    fn a_short_pause_of_the_process_is_no_silence_either() {
        for silent in (0..4900).step_by(50) {
            for pause in (100..1500).step_by(50) {
                let start = Instant::now();
                let (mut session, pong) = probing(start);
                let stopped = start + Duration::from_millis(silent);
                run_until(&mut session, stopped);
                assert!(session.is_open(), "{silent}: it closed too early");
                let woke = stopped + Duration::from_millis(pause);
                session.on_timer(woke);
                // Two threads may wait for the timers.
                session.on_timer(woke);
                assert!(session.is_open(), "{silent}: a pause of {pause} ms was taken for silence");
                session.receive(&pong, woke + Duration::from_millis(1));
                assert!(session.is_open() && session.probing.is_none(), "{silent}: the Pong was not read");
            }
        }
    }

    /// A Ping waits behind the bytes of a long statement, so no Pong can come while they are being sent: what leaves says
    /// that the server is there, and the time for the Pong starts once the Ping has left.
    #[test]
    fn a_statement_that_takes_long_to_send_is_not_cut_off() {
        let start = Instant::now();
        let (mut session, pong) = probing(start);
        session.take_outgoing();
        let mut now = start;
        for _ in 0..30 {
            now += Duration::from_secs(1);
            run_until(&mut session, now);
            assert!(session.is_open(), "{:?}: the time for the Pong ran while bytes left", now - start);
            session.leaving(now);
        }
        session.sent(now);
        run_until(&mut session, now + NEARLY);
        assert!(session.is_open(), "the time for the Pong starts when the Ping has left");
        session.receive(&pong, now + WITHIN);
        assert!(session.is_open() && session.probing.is_none());
    }

    #[test]
    fn a_server_that_takes_no_more_bytes_is_taken_for_gone() {
        let start = Instant::now();
        let (mut session, _) = probing(start);
        session.take_outgoing();
        session.leaving(start + Duration::from_secs(1));
        run_until(&mut session, start + Duration::from_secs(1) + WITHIN);
        assert!(!session.is_open(), "nothing left and nothing came for {WITHIN:?}");
    }

    /// Later requests of others say nothing of the server: only what leaves up to the Ping counts.
    #[test]
    fn what_leaves_after_the_ping_is_no_sign_of_life() {
        let start = Instant::now();
        let (mut session, _) = probing(start);
        session.take_outgoing();
        session.sent(start);
        for second in 1..5 {
            let now = start + Duration::from_secs(second);
            run_until(&mut session, now);
            session.leaving(now);
            session.sent(now);
        }
        run_until(&mut session, start + WITHIN);
        assert!(!session.is_open(), "the server was silent for {WITHIN:?}");
    }
}
