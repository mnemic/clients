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
    AnnotationValue, Cancel, CommandError, Connect, Connection as Core, Event, ExecuteMql, Failure, MqlOk, Param,
    Parameter, Phase, RequestOptions, ResetOk, ResultEnd, ResultSchema, Row as CoreRow, ServerError, SessionState,
    Uuid, Value,
};

use crate::config::Config;
use crate::error::{CancelReason, Cancelled, ConnectionError, Error, ProtocolFault, RequestOutcome, Result};
use crate::notification::Notification;
use crate::outcome::{AnswerHandler, StatementAnswer};
use crate::transaction::{Sender, Shared as Watch, fresh_transaction, holds_transaction};

/// The terminal answer of a request.
#[derive(Clone, Debug)]
pub(crate) enum Terminal {
    Connected,
    Reset(ResetOk),
    Ok(MqlOk),
    End(ResultEnd),
}

/// How an answer began: with rows, or with its terminal frame.
#[derive(Clone, Debug)]
pub(crate) enum Started {
    Rows(Arc<ResultSchema>),
    Done(Terminal),
}

#[derive(Debug, Default)]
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
    /// Whether the client reads the whole answer before its caller sees any of it.
    collected: bool,
}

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
            repeated: None,
            handler: config.statement_answered.clone(),
            told_of: None,
            telling: None,
            tellings: 0,
            teller: None,
            unknown_commit_outcomes: config.unknown_commit_outcomes,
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
        self.core.take_outgoing()
    }

    /// Records that bytes were written at `now`.
    pub(crate) fn sent(&mut self, now: Instant) {
        self.last_sent = now;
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
        let watch = if let Sender::Transaction(watch) = sender { watch.clone() } else { None };
        self.send(request, timeout, now, sender, Slot { watch, ..Slot::default() })
    }

    /// Sends a `SUBSCRIBE`, whose subscription a handle reads from the moment its `MqlOk` is read.
    pub(crate) fn subscribe(&mut self, request: &ExecuteMql, timeout: Option<Duration>, now: Instant) -> Result<u32> {
        let sender = Sender::Application { collected: true };
        self.send(request, timeout, now, &sender, Slot { subscribe: true, ..Slot::default() })
    }

    /// Sends a statement nobody awaits, such as the `ROLLBACK` of a transaction dropped while open: its answer is
    /// read and dropped.
    pub(crate) fn execute_detached(&mut self, request: &ExecuteMql, now: Instant) -> Result<u32> {
        self.send(request, None, now, &Sender::Transaction(None), Slot { abandoned: true, ..Slot::default() })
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
        let sent = if self.unknown_commit_outcomes {
            let mut asking = request.clone();
            asking.options.report_commit_outcome = true;
            if matches!(sender, Sender::Application { .. })
                && asking.options.transaction_id.is_none()
                && self.commits_alone()
            {
                asking.options.transaction_id = Some(fresh_transaction());
            }
            commits = if let Sender::Commit(begun) = sender { *begun } else { asking.options.transaction_id };
            self.core.execute(&asking)
        } else {
            self.core.execute(request)
        };
        let id = sent.map_err(|e| self.refusal(e))?;
        let collected = !matches!(sender, Sender::Application { collected: false });
        let timeout = timeout.map(|t| (now.checked_add(t).unwrap_or(now + Duration::from_secs(86_400 * 365)), t));
        self.timers_changed |= timeout.is_some();
        let paused = self.is_paused();
        let mql = self.handler.is_some().then(|| request.mql.clone());
        self.slots.insert(id, Slot { timeout, mql, commits, collected, ..slot });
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
        if let Some(schema) = &slot.schema
            && !matches!(slot.terminal, Some(Err(_)))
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
        if slot.terminal.is_some() {
            self.slots.remove(&id);
            return;
        }
        self.cancel(id, CancelReason::Abandoned, now);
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
        next
    }

    /// Takes bytes read from the stream and handles the frames they complete, stopping while a buffer is full.
    pub(crate) fn receive(&mut self, data: &[u8], now: Instant) {
        self.last_received = now;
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
        while self.told_of.is_none() && !self.is_paused() && self.core.process_frame() {
            self.dispatch(now);
        }
        if self.eof && self.told_of.is_none() && !self.is_paused() && !self.core.is_stopped() {
            self.core.receive_end();
        }
        self.dispatch(now);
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
        if let (
            Some(watch),
            Ok(Terminal::Ok(MqlOk { session_state, .. }) | Terminal::End(ResultEnd { session_state, .. })),
        ) = (&slot.watch, &terminal)
            && !holds_transaction(*session_state)
        {
            watch.left_no_transaction(id);
        }
        if slot.abandoned {
            self.slots.remove(&id);
            return;
        }
        if terminal.is_err() {
            // The rows of an answer that ends in an error are no result.
            slot.rows.clear();
            slot.held.clear();
            slot.bytes = 0;
            slot.undelivered = 0;
        }
        slot.terminal = Some(terminal);
        self.wake(id);
    }

    /// The failure of a request that got no answer, of unknown outcome when it was written and carries a commit the
    /// connection reports on, cancelled or not. The notice that ends a session fails only requests that never ran, and rows
    /// already on their way to the caller end in the connection's failure itself.
    fn in_doubt(&self, id: u32, error: Error) -> Error {
        let unanswered = matches!(error, Error::Connection(_) | Error::Protocol(_))
            && error.outcome() == Some(RequestOutcome::Unknown);
        match self.slots.get(&id) {
            Some(Slot { commits: Some(transaction), schema, collected, .. })
                if unanswered && (*collected || schema.is_none()) =>
            {
                Error::unanswered(*transaction, error)
            }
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
        Some(StatementAnswer { mql, succeeded, annotations: std::mem::take(&mut slot.annotations) })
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
                        let held = std::mem::take(&mut slot.held);
                        for (row, cost, body) in held {
                            slot.bytes += cost;
                            slot.rows.push_back((row, cost, body));
                        }
                        self.settle(id, Ok(Terminal::End(end)));
                    }
                }
            }
            Event::MqlOk(ok) => {
                self.answered(&ok, now);
                self.settle(ok.request_id, Ok(Terminal::Ok(ok)));
            }
            Event::Error { frame, cancelled } => {
                let id = frame.request_id;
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
                let reason = self.slots.get(&request_id).and_then(|s| s.reason);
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
                if let Some(Some(token)) = self.pings.pop_front()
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
            | Event::SchemaChanged(_)
            | Event::ServerGroup(_) => {}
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
    use std::time::Instant;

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
}
