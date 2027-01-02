// SPDX-License-Identifier: Apache-2.0

//! The protocol state of one client connection, without I/O.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::Arc;

use crate::connect::{Connect, Features};
use crate::error::{ErrorClass, FaultCategory, ProtocolError, ServerError, SessionState, ValueError};
use crate::frames::{
    ChangeNotification, ConnectOk, ErrorFrame, ExecuteMql, MAX_PING_ECHO, MqlOk, PluginNotification, Pong,
    RequestOptions, ResetOk, ResultEnd, SchemaChanged, SessionEnded, SessionTerminated, StatementAnnotations,
    SubscriptionEnded, SubscriptionKind, connect_body, encode_cancel, encode_connect, encode_execute, encode_ping,
    encode_reset, execute_body,
};
use crate::framing::{FrameReader, MAX_FRAME_LENGTH, MAX_FRAME_LENGTH_BEFORE_CONNECT, Opcode};
use crate::group::{ServerReport, unasked};
use crate::rows::{Row, RowDecoder};
use crate::schema::{ResultSchema, decode_result_schema};
use crate::text::is_blank;

/// The most requests a client keeps awaiting their terminal answers (`requests.md#pending-request-budget`).
pub const MAX_PENDING_REQUESTS: usize = 64;
/// The most body bytes of the requests a client keeps awaiting their terminal answers.
pub const MAX_PENDING_BYTES: usize = 16_777_216;

/// Where a connection is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Phase {
    /// No `Connect` has succeeded yet.
    Unauthenticated,
    /// The connection serves statements.
    Ready,
    /// The server ended the session with `SessionTerminated` or `SessionEnded`.
    Terminated,
    /// The server broke the protocol.
    Faulted,
    /// The stream ended or failed.
    Ended,
    /// The client closed the connection.
    Closed,
}

impl Phase {
    /// The phase's name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unauthenticated => "unauthenticated",
            Self::Ready => "ready",
            Self::Terminated => "terminated",
            Self::Faulted => "faulted",
            Self::Ended => "ended",
            Self::Closed => "closed",
        }
    }
}

/// One of the three requests, which share one identifier space and each have their own answer grammar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RequestKind {
    /// `Connect`.
    Connect,
    /// `ResetSession`.
    Reset,
    /// `ExecuteMql`.
    Execute,
}

impl RequestKind {
    /// The request's name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Connect => "Connect",
            Self::Reset => "ResetSession",
            Self::Execute => "ExecuteMql",
        }
    }
}

/// Why a request will get no answer, or why a connection stopped serving.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The client withdrew the statement before writing it, so it never reached the server.
    Withdrawn,
    /// The server broke the protocol and the connection faulted.
    Fault(ProtocolError),
    /// The server ended the session with `SessionTerminated`.
    Terminated(ServerError),
    /// A server plugin ended the session with `SessionEnded`, for a reason of its own, once it ran no request: none of
    /// the requests it fails ran.
    Ended(SessionEnded),
    /// The server's stream ended.
    StreamEnded,
    /// The transport failed, for the reason given.
    Lost(Arc<str>),
    /// The client closed the connection, for the reason given when it closed it for one.
    Closed(Option<Arc<str>>),
    /// A `ResetSession` was refused, so the connection is closed.
    ResetFailed(ServerError),
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Withdrawn => f.write_str("the statement was withdrawn before it was written"),
            Self::Fault(fault) => write!(f, "the connection faulted: {fault}"),
            Self::Terminated(error) => write!(f, "the server ended the session: {error}"),
            Self::Ended(ended) => write!(f, "the server ended the session: {} ({})", ended.error, ended.reason),
            Self::StreamEnded => f.write_str("the server closed the connection"),
            Self::Lost(reason) => write!(f, "the connection failed: {reason}"),
            Self::Closed(None) => f.write_str("the connection was closed"),
            Self::Closed(Some(reason)) => write!(f, "the connection was closed: {reason}"),
            Self::ResetFailed(error) => write!(f, "the session reset failed, so the connection is closed: {error}"),
        }
    }
}

/// A command the connection refused before writing anything.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandError {
    /// The connection takes no further request, for this reason.
    Stopped(Failure),
    /// No `Connect` has succeeded on the connection, so it runs no statement.
    NotConnected,
    /// The connection used every request identifier; open a new one.
    IdentifiersExhausted,
    /// The frame would be longer than the frame size limit in force.
    TooLong {
        /// The frame's length, its opcode and body.
        length: usize,
        /// The limit in force.
        limit: usize,
    },
    /// A value the protocol cannot carry.
    Invalid(ValueError),
    /// A `Connect` or a `ResetSession` cannot be cancelled.
    NotCancellable(RequestKind),
}

impl fmt::Display for CommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stopped(failure) => write!(f, "the connection takes no further request: {failure}"),
            Self::NotConnected => f.write_str("no Connect has succeeded on the connection, so it runs no statement"),
            Self::IdentifiersExhausted => f.write_str("the connection used every request identifier; open a new one"),
            Self::TooLong { length, limit } => {
                write!(f, "the frame would be {length} bytes long, more than the {limit} the limit in force allows")
            }
            Self::Invalid(error) => error.fmt(f),
            Self::NotCancellable(kind) => write!(f, "a {} cannot be cancelled", kind.as_str()),
        }
    }
}

impl std::error::Error for CommandError {}

/// What [`Connection::cancel`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cancel {
    /// The statement was not written yet and never will be; it failed with [`Failure::Withdrawn`].
    Withdrawn,
    /// A `CancelRequest` was written; the statement's own answer settles it.
    Sent,
    /// Nothing: the request is settled, unknown, already cancelled, or the connection stopped serving.
    Nothing,
}

/// What a connection reports, in the order it read the frames.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The answer to a `Connect`: the connection is authenticated and bound.
    ConnectOk(ConnectOk),
    /// The server refused the `Connect` `request_id` for something it does not know, so the connection sent it again
    /// without that, as the request `repeated_as`, whose answer is the `Connect`'s.
    ConnectRepeated {
        /// The refused `Connect`.
        request_id: u32,
        /// The `Connect` in its place.
        repeated_as: u32,
    },
    /// The answer to a `ResetSession`.
    ResetOk(ResetOk),
    /// The `ResultSchema` that opens an answer with rows.
    Schema {
        /// The request answered.
        request_id: u32,
        /// The schema its rows are laid out by.
        schema: Arc<ResultSchema>,
    },
    /// One row of an answer, decoded by its schema.
    Row {
        /// The request answered.
        request_id: u32,
        /// The row.
        row: Row,
        /// The row document's length in bytes.
        size: usize,
    },
    /// The `ResultEnd` that settles an answer with rows.
    ResultEnd {
        /// The frame.
        end: ResultEnd,
        /// Set when the request was cancelled and the rows are no statement's outcome, which the cancellation table
        /// reports as cancellation.
        cancelled: bool,
    },
    /// The `MqlOk` that settles an answer without rows; a write that completed, cancelled or not.
    MqlOk(MqlOk),
    /// The values server plugins set on a statement's answer, right before the event that settles it.
    Annotations(StatementAnnotations),
    /// The `Error` that settles a request.
    Error {
        /// The frame.
        frame: ErrorFrame,
        /// Set when the request was cancelled and the error answers that cancellation
        /// ([`ServerError::answers_cancellation`]).
        cancelled: bool,
    },
    /// A request that will get no answer.
    RequestFailed {
        /// The request.
        request_id: u32,
        /// Why.
        failure: Failure,
        /// Whether the request reached the stream, in which case what it did is unknown.
        written: bool,
    },
    /// A `Pong` echoing the oldest Ping that awaited one.
    Pong(Pong),
    /// A change notification to a routed subscription of a kind that receives it.
    Change(ChangeNotification),
    /// A plugin notification to a routed plugin subscription.
    Plugin(PluginNotification),
    /// The server ended a routed subscription; it is no longer routed.
    SubscriptionEnded(SubscriptionEnded),
    /// The bound database's schema level rose.
    SchemaChanged(SchemaChanged),
    /// The server's report of its server group changed; one that is not newer than the last is passed over.
    ServerGroup(ServerReport),
    /// The server ended the session; every request awaiting its answer failed with it.
    SessionTerminated(SessionTerminated),
    /// A server plugin ended the session; every request awaiting its answer failed with it.
    SessionEnded(SessionEnded),
    /// The server broke the protocol; every request awaiting its answer failed with it.
    Faulted(ProtocolError),
    /// The connection closed itself, sending nothing more, as it does after a refused `ResetSession`: every request
    /// awaiting its answer failed with it, and the transport ends its side of the stream.
    Closed(Failure),
    /// The server's stream ended at a frame boundary, other than after the notice that ended the session.
    StreamEnded,
    /// A subscription the connection stopped routing without a `SubscriptionEnded`: `failure` is `None` when the
    /// application ended it, by a reset, a rebinding `Connect` or closing the connection, and otherwise the failure
    /// that ended the connection.
    RouteDropped {
        /// The subscription.
        subscription_id: String,
        /// Its kind.
        kind: SubscriptionKind,
        /// The failure that ended it, if one did.
        failure: Option<Failure>,
    },
}

/// Limits of a connection that a test may narrow.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// The pending window's request count.
    pub max_pending_requests: usize,
    /// The pending window's body bytes.
    pub max_pending_bytes: usize,
    /// The first request identifier; identifiers count up from it.
    pub first_request_id: u32,
}

impl Default for Options {
    fn default() -> Self {
        Self { max_pending_requests: MAX_PENDING_REQUESTS, max_pending_bytes: MAX_PENDING_BYTES, first_request_id: 1 }
    }
}

#[derive(Debug)]
#[allow(clippy::struct_excessive_bools)]
struct Request {
    id: u32,
    kind: RequestKind,
    frame: Vec<u8>,
    size: usize,
    /// What a `Connect` carries, kept until its answer, since it may go again without something its server does not
    /// know.
    connect: Option<Connect>,
    total_count: bool,
    /// Whether the request asked for its commit's outcome, which decides the layout of an `Error` answering it.
    commit_outcome: bool,
    /// Whether the answer's `StatementAnnotations` was read, behind which only its terminal frame comes.
    annotated: bool,
    cancel_sent: bool,
    decoder: Option<RowDecoder>,
}

/// The protocol state of one client connection, without I/O. It owns no socket, timer or thread: a transport calls
/// [`connect`](Self::connect), [`reset`](Self::reset), [`execute`](Self::execute), [`cancel`](Self::cancel) and
/// [`ping`](Self::ping), writes what [`take_outgoing`](Self::take_outgoing) hands out, feeds what it reads to
/// [`receive`](Self::receive) and the end of the stream to [`receive_end`](Self::receive_end), and acts on what
/// [`poll_event`](Self::poll_event) reports.
///
/// It keeps every rule of the protocol pages: request identifiers that are nonzero and never reused, the
/// pending-request window (one request until a `Connect` succeeds), each request's answer grammar and the order
/// answers arrive in, the session state, the heartbeat's echoes, push routing by subscription identifier and kind,
/// the schema level, session termination, and the faults that end a connection.
#[derive(Debug)]
pub struct Connection {
    framer: FrameReader,
    state: Machine,
}

/// Everything but the frame reader, so a frame's body can be borrowed from the reader while the rest changes.
#[derive(Debug)]
#[allow(clippy::struct_excessive_bools)]
struct Machine {
    max_requests: usize,
    max_bytes: usize,
    next_id: u64,
    phase: Phase,
    authenticated: bool,
    bound: bool,
    /// The database the last successful `Connect` bound, byte for byte, whose levels only rise.
    database: String,
    schema_level: i32,
    server_version: String,
    features: Features,
    /// The newest report of the server that serves the session.
    report: Option<ServerReport>,
    session_state: SessionState,
    holds_state: bool,
    reusable: bool,
    window_bytes: usize,
    in_flight: VecDeque<u32>,
    requests: HashMap<u32, Request>,
    queue: VecDeque<Request>,
    pings: VecDeque<Vec<u8>>,
    routes: HashMap<String, SubscriptionKind>,
    out: Vec<u8>,
    events: VecDeque<Event>,
    failure: Option<Failure>,
}

impl Default for Connection {
    fn default() -> Self {
        Self::new(Options::default())
    }
}

fn written_frame_too_long(length: usize, limit: usize) -> CommandError {
    CommandError::TooLong { length, limit }
}

impl Connection {
    /// A connection on which nothing was sent yet.
    #[must_use]
    pub fn new(options: Options) -> Self {
        Self {
            framer: FrameReader::new(),
            state: Machine {
                max_requests: options.max_pending_requests.max(1),
                max_bytes: options.max_pending_bytes,
                next_id: u64::from(options.first_request_id.max(1)),
                phase: Phase::Unauthenticated,
                authenticated: false,
                bound: false,
                database: String::new(),
                schema_level: 0,
                server_version: String::new(),
                features: Features::NONE,
                report: None,
                session_state: SessionState::NONE,
                holds_state: false,
                reusable: true,
                window_bytes: 0,
                in_flight: VecDeque::new(),
                requests: HashMap::new(),
                queue: VecDeque::new(),
                pings: VecDeque::new(),
                routes: HashMap::new(),
                out: Vec::new(),
                events: VecDeque::new(),
                failure: None,
            },
        }
    }

    /// Where the connection is.
    #[must_use]
    pub fn phase(&self) -> Phase {
        self.state.phase
    }

    /// Whether a `Connect` succeeded, which raises the frame size limit.
    #[must_use]
    pub fn is_authenticated(&self) -> bool {
        self.state.authenticated
    }

    /// Whether the last successful `Connect` bound a database rather than opening a server-level connection.
    #[must_use]
    pub fn is_bound(&self) -> bool {
        self.state.bound
    }

    /// The bound database's schema level: the highest a Connect-Ok, a Reset-Ok or a `SchemaChanged` reported since
    /// the `Connect` that bound it; a `Connect` that binds anything else starts the levels anew.
    #[must_use]
    pub fn schema_level(&self) -> i32 {
        self.state.schema_level
    }

    /// The server's release from the last Connect-Ok, for diagnostics only.
    #[must_use]
    pub fn server_version(&self) -> &str {
        &self.state.server_version
    }

    /// The features the last successful `Connect` asked for: none once a server refused them and it went without them.
    #[must_use]
    pub fn features(&self) -> Features {
        self.state.features
    }

    /// What the server that serves the session told of its server group last, `None` while it told of none.
    #[must_use]
    pub fn server_report(&self) -> Option<&ServerReport> {
        self.state.report.as_ref()
    }

    /// The session-state byte of the last terminal answer, none after a successful `Connect` or `ResetSession`.
    #[must_use]
    pub fn session_state(&self) -> SessionState {
        self.state.session_state
    }

    /// Whether any answer since the last successful `Connect` or `ResetSession` reported a nonzero session state; a
    /// pool resets such a session before another caller uses it.
    #[must_use]
    pub fn holds_session_state(&self) -> bool {
        self.state.holds_state
    }

    /// Whether the connection may be handed to another caller: not once a reset failed, its request identifiers ran
    /// out, or it stopped serving.
    #[must_use]
    pub fn is_reusable(&self) -> bool {
        self.state.reusable
            && u32::try_from(self.state.next_id).is_ok()
            && matches!(self.state.phase, Phase::Ready | Phase::Unauthenticated)
    }

    /// The requests written and awaiting their terminal answers.
    #[must_use]
    pub fn in_flight(&self) -> usize {
        self.state.in_flight.len()
    }

    /// The requests waiting for room in the pending window, not yet written.
    #[must_use]
    pub fn queued(&self) -> usize {
        self.state.queue.len()
    }

    /// Whether request `id` waits for room in the pending window, not yet written: cancelled now, it is withdrawn and
    /// never reaches the server.
    #[must_use]
    pub fn is_queued(&self, id: u32) -> bool {
        self.state.queue.iter().any(|r| r.id == id)
    }

    /// The body bytes of the requests in flight.
    #[must_use]
    pub fn window_bytes(&self) -> usize {
        self.state.window_bytes
    }

    /// The Pings written whose Pong has not arrived.
    #[must_use]
    pub fn pings_outstanding(&self) -> usize {
        self.state.pings.len()
    }

    /// The routed subscriptions, with the kind each one's `MqlOk` named.
    #[must_use]
    pub fn subscriptions(&self) -> &HashMap<String, SubscriptionKind> {
        &self.state.routes
    }

    /// Why the connection stopped serving, once it has: after `SessionTerminated` or `SessionEnded` the notice, whatever ends the
    /// connection after it, so every later request fails with the notice's error (`connection.md#session-termination`).
    #[must_use]
    pub fn failure(&self) -> Option<&Failure> {
        self.state.failure.as_ref()
    }

    /// Whether the connection stopped reading: it faulted, its stream ended, or the client closed it.
    #[must_use]
    pub fn is_stopped(&self) -> bool {
        self.state.stopped()
    }

    /// The bytes to write, in order, since the last call.
    pub fn take_outgoing(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.state.out)
    }

    /// Whether bytes wait to be written.
    #[must_use]
    pub fn has_outgoing(&self) -> bool {
        !self.state.out.is_empty()
    }

    /// The next event, in the order they happened.
    pub fn poll_event(&mut self) -> Option<Event> {
        self.state.events.pop_front()
    }

    /// Every event since the last call, in order.
    pub fn take_events(&mut self) -> Vec<Event> {
        self.state.events.drain(..).collect()
    }

    /// Refuses a `Connect` as [`connect`](Self::connect) refuses it on a new connection, so a client refuses it before
    /// it opens a socket.
    pub fn check(connect: &Connect) -> Result<(), CommandError> {
        let length = connect_body(1, connect).map_err(CommandError::Invalid)?.len() + 1;
        if length > MAX_FRAME_LENGTH_BEFORE_CONNECT {
            return Err(written_frame_too_long(length, MAX_FRAME_LENGTH_BEFORE_CONNECT));
        }
        Ok(())
    }

    /// Sends a `Connect`, the first request of a connection or a rebinding one later, and returns its identifier. An
    /// empty or white-space database opens a server-level connection. One that asks for or gives something its server
    /// does not know goes again without it, as [`Event::ConnectRepeated`] says.
    pub fn connect(&mut self, connect: &Connect) -> Result<u32, CommandError> {
        self.state.submit(
            RequestKind::Connect,
            |out, id| encode_connect(out, id, connect),
            Asked { connect: Some(connect.clone()), ..Asked::default() },
        )
    }

    /// Sends a `ResetSession` and returns its identifier.
    pub fn reset(&mut self) -> Result<u32, CommandError> {
        self.state.submit(
            RequestKind::Reset,
            |out, id| {
                encode_reset(out, id);
                Ok(())
            },
            Asked::default(),
        )
    }

    /// Sends an `ExecuteMql` once the pending window has room for it, and returns its identifier. Only a connection
    /// whose `Connect` succeeded runs statements.
    pub fn execute(&mut self, request: &ExecuteMql) -> Result<u32, CommandError> {
        if self.state.phase == Phase::Unauthenticated {
            return Err(CommandError::NotConnected);
        }
        self.state.submit(
            RequestKind::Execute,
            |out, id| encode_execute(out, id, request),
            Asked {
                connect: None,
                total_count: request.options.include_total_count,
                commit_outcome: request.options.report_commit_outcome,
            },
        )
    }

    /// Refuses a statement [`execute`](Self::execute) would refuse for what it holds, and sends nothing: a value no request
    /// carries, or a frame longer than the server reads.
    pub fn check_execute(request: &ExecuteMql) -> Result<(), CommandError> {
        // Most statements hold a text alone, which nothing refuses but its length: they cost no copy.
        let text_alone = request.parameters.is_empty() && request.options == RequestOptions::default();
        if text_alone && request.mql.len() < MAX_FRAME_LENGTH / 2 {
            return Ok(());
        }
        let length = 1 + execute_body(0, request).map_err(CommandError::Invalid)?.len();
        if length > MAX_FRAME_LENGTH { Err(written_frame_too_long(length, MAX_FRAME_LENGTH)) } else { Ok(()) }
    }

    /// Cancels a statement. One not written yet is withdrawn and never sent, failing with [`Failure::Withdrawn`]; one
    /// written gets one `CancelRequest`, and its own terminal answer settles it. A `Connect` or a `ResetSession`
    /// cannot be cancelled.
    pub fn cancel(&mut self, id: u32) -> Result<Cancel, CommandError> {
        let state = &mut self.state;
        if let Some(at) = state.queue.iter().position(|r| r.id == id) {
            if state.queue[at].kind != RequestKind::Execute {
                return Err(CommandError::NotCancellable(state.queue[at].kind));
            }
            state.queue.remove(at);
            state.events.push_back(Event::RequestFailed {
                request_id: id,
                failure: Failure::Withdrawn,
                written: false,
            });
            state.admit();
            return Ok(Cancel::Withdrawn);
        }
        let ready = state.phase == Phase::Ready;
        let Some(request) = state.requests.get_mut(&id) else {
            return Ok(Cancel::Nothing);
        };
        if request.kind != RequestKind::Execute {
            return Err(CommandError::NotCancellable(request.kind));
        }
        if request.cancel_sent || !ready {
            return Ok(Cancel::Nothing);
        }
        request.cancel_sent = true;
        encode_cancel(&mut state.out, id);
        Ok(Cancel::Sent)
    }

    /// Sends a `Ping`; its `Pong` echoes the payload's first 64 bytes, and Pongs arrive in the order of the Pings.
    pub fn ping(&mut self, payload: &[u8]) -> Result<(), CommandError> {
        let state = &mut self.state;
        state.check_open()?;
        if payload.len() + 1 > state.frame_limit() {
            return Err(written_frame_too_long(payload.len() + 1, state.frame_limit()));
        }
        state.pings.push_back(payload[..payload.len().min(MAX_PING_ECHO)].to_vec());
        encode_ping(&mut state.out, payload);
        Ok(())
    }

    /// Stops routing a subscription, as once its `UNSUBSCRIBE` was answered; later pushes for it are ignored. It
    /// reports whether the subscription was routed.
    pub fn release_subscription(&mut self, id: &str) -> bool {
        self.state.routes.remove(id).is_some()
    }

    /// Takes bytes read from the server's stream and handles every frame they complete.
    pub fn receive(&mut self, data: &[u8]) {
        self.feed(data);
        while self.process_frame() {}
    }

    /// Takes bytes read from the server's stream without handling them; [`process_frame`](Self::process_frame)
    /// handles them one frame at a time, so a transport can stop between frames while a reader catches up.
    pub fn feed(&mut self, data: &[u8]) {
        if !self.state.stopped() {
            self.framer.feed(data);
        }
    }

    /// Handles the next complete frame fed, reporting whether there was one.
    pub fn process_frame(&mut self) -> bool {
        if self.state.stopped() {
            return false;
        }
        match self.framer.next_frame() {
            Err(fault) => {
                self.state.fault(fault);
                false
            }
            Ok(None) => false,
            Ok(Some(span)) => {
                let body = &self.framer.buffer()[span.body];
                if let Err(fault) = self.state.handle(span.opcode, body) {
                    self.state.fault(fault);
                }
                true
            }
        }
    }

    /// Whether bytes were fed that do not yet make a whole frame, or make frames not yet handled.
    #[must_use]
    pub fn buffered(&self) -> usize {
        self.framer.buffered()
    }

    /// Takes the end of the server's stream: a framing fault inside a frame; after the notice that ended the session the
    /// expected end; otherwise every request awaiting its answer fails, its outcome unknown when it was written.
    pub fn receive_end(&mut self) {
        let state = &mut self.state;
        if state.stopped() {
            return;
        }
        if let Err(fault) = self.framer.end() {
            state.fault(fault);
            return;
        }
        let terminated = state.phase == Phase::Terminated;
        state.stop(Phase::Ended);
        if terminated {
            return;
        }
        state.failure = Some(Failure::StreamEnded);
        state.fail_all(&Failure::StreamEnded);
        state.drop_routes(Some(&Failure::StreamEnded));
        state.events.push_back(Event::StreamEnded);
    }

    /// Takes a failure of the transport: the stream can no longer be read or written. After the notice that ended the
    /// session, which failed everything awaiting its answer, the notice stays what every later request fails with.
    pub fn connection_lost(&mut self, reason: &str) {
        let state = &mut self.state;
        if state.stopped() {
            return;
        }
        let terminated = state.phase == Phase::Terminated;
        state.stop(Phase::Ended);
        if terminated {
            return;
        }
        let failure = Failure::Lost(reason.into());
        state.failure = Some(failure.clone());
        state.fail_all(&failure);
        state.drop_routes(Some(&failure));
    }

    /// Abandons the connection here: every request still awaiting its answer fails, and it takes no more. The
    /// client's own close ends its subscriptions quietly; a close for a reason, such as a lapsed cancellation grace,
    /// fails them. After the notice that ended the session, which failed everything awaiting its answer, the notice stays what every
    /// later request fails with.
    pub fn close(&mut self, reason: Option<&str>) {
        let state = &mut self.state;
        if state.stopped() {
            return;
        }
        let terminated = state.phase == Phase::Terminated;
        state.stop(Phase::Closed);
        if terminated {
            return;
        }
        let failure = Failure::Closed(reason.map(Into::into));
        state.failure = Some(failure.clone());
        state.fail_all(&failure);
        state.drop_routes(reason.is_some().then_some(&failure));
    }
}

/// What a request asked for that its answer depends on.
#[derive(Default)]
struct Asked {
    connect: Option<Connect>,
    total_count: bool,
    commit_outcome: bool,
}

impl Machine {
    fn stopped(&self) -> bool {
        matches!(self.phase, Phase::Faulted | Phase::Ended | Phase::Closed)
    }

    fn stop(&mut self, phase: Phase) {
        self.phase = phase;
        self.reusable = false;
        self.out.clear();
    }

    fn check_open(&self) -> Result<(), CommandError> {
        match self.phase {
            Phase::Unauthenticated | Phase::Ready => Ok(()),
            _ => Err(CommandError::Stopped(self.failure.clone().unwrap_or(Failure::Closed(None)))),
        }
    }

    fn frame_limit(&self) -> usize {
        if self.authenticated { MAX_FRAME_LENGTH } else { MAX_FRAME_LENGTH_BEFORE_CONNECT }
    }

    fn submit(
        &mut self,
        kind: RequestKind,
        build: impl FnOnce(&mut Vec<u8>, u32) -> Result<(), ValueError>,
        asked: Asked,
    ) -> Result<u32, CommandError> {
        self.check_open()?;
        let request = self.request(kind, build, asked)?;
        let id = request.id;
        self.queue.push_back(request);
        self.admit();
        Ok(id)
    }

    /// Builds a request under the next identifier, which is spent once its frame is built.
    fn request(
        &mut self,
        kind: RequestKind,
        build: impl FnOnce(&mut Vec<u8>, u32) -> Result<(), ValueError>,
        asked: Asked,
    ) -> Result<Request, CommandError> {
        let Ok(id) = u32::try_from(self.next_id) else {
            self.reusable = false;
            return Err(CommandError::IdentifiersExhausted);
        };
        let mut frame = Vec::new();
        build(&mut frame, id).map_err(CommandError::Invalid)?;
        let length = frame.len() - 4;
        if length > self.frame_limit() {
            return Err(written_frame_too_long(length, self.frame_limit()));
        }
        self.next_id += 1;
        Ok(Request {
            id,
            kind,
            size: frame.len() - 5,
            frame,
            connect: asked.connect,
            total_count: asked.total_count,
            commit_outcome: asked.commit_outcome,
            annotated: false,
            cancel_sent: false,
            decoder: None,
        })
    }

    /// Queues, ahead of every waiting request, the `Connect` that goes in place of one the server refused, and returns
    /// its identifier when one does.
    fn repeat_connect(&mut self, refused: u32, refusal: &ErrorFrame) -> Option<u32> {
        let connect = self.requests.get(&refused)?.connect.as_ref()?;
        let without = connect.without_refused(refusal.class, &refusal.code)?;
        let asked = Asked { connect: Some(without.clone()), ..Asked::default() };
        let request = self.request(RequestKind::Connect, |out, id| encode_connect(out, id, &without), asked).ok()?;
        let id = request.id;
        self.queue.push_front(request);
        Some(id)
    }

    /// Refuses a frame a server sends only to a session whose `Connect`, the last that succeeded, asked for it.
    fn require_asked(&self, feature: Features, op: Opcode) -> Result<(), ProtocolError> {
        if self.features.contains(feature) {
            return Ok(());
        }
        Err(unasked(&format!("a {op}")))
    }

    /// The notice that ends the session: every request awaiting its answer fails with it, and no frame follows it.
    fn end_session(&mut self, failure: Failure) {
        self.phase = Phase::Terminated;
        self.reusable = false;
        self.out.clear();
        self.fail_all(&failure);
        self.drop_routes(Some(&failure));
        self.failure = Some(failure);
    }

    /// Writes the queued requests the window has room for, in order. Until a `Connect` succeeds the server handles
    /// one request at a time and reads nothing while it does, so the window holds one request until then.
    fn admit(&mut self) {
        while matches!(self.phase, Phase::Ready | Phase::Unauthenticated) {
            let Some(next) = self.queue.front() else {
                return;
            };
            let limit = if self.authenticated { self.max_requests } else { 1 };
            if !self.in_flight.is_empty()
                && (self.in_flight.len() >= limit || self.window_bytes + next.size > self.max_bytes)
            {
                return;
            }
            let Some(mut next) = self.queue.pop_front() else {
                return;
            };
            self.out.append(&mut next.frame);
            self.window_bytes += next.size;
            self.in_flight.push_back(next.id);
            self.requests.insert(next.id, next);
        }
    }

    fn settle(&mut self, id: u32, state: SessionState) -> Option<Request> {
        let request = self.requests.remove(&id)?;
        if let Some(at) = self.in_flight.iter().position(|i| *i == id) {
            self.in_flight.remove(at);
        }
        self.window_bytes -= request.size;
        self.session_state = state;
        if !state.is_empty() {
            self.holds_state = true;
        }
        self.admit();
        Some(request)
    }

    fn fail_all(&mut self, failure: &Failure) {
        let written: Vec<u32> = self.in_flight.drain(..).collect();
        let unsent: Vec<Request> = self.queue.drain(..).collect();
        self.requests.clear();
        self.window_bytes = 0;
        self.pings.clear();
        for id in written {
            self.events.push_back(Event::RequestFailed { request_id: id, failure: failure.clone(), written: true });
        }
        for request in unsent {
            self.events.push_back(Event::RequestFailed {
                request_id: request.id,
                failure: failure.clone(),
                written: false,
            });
        }
    }

    /// Stops routing every subscription: `failure` is `None` when the session was replaced or closed by the client.
    fn drop_routes(&mut self, failure: Option<&Failure>) {
        let mut routes: Vec<(String, SubscriptionKind)> = self.routes.drain().collect();
        routes.sort_by(|a, b| a.0.cmp(&b.0));
        for (subscription_id, kind) in routes {
            self.events.push_back(Event::RouteDropped { subscription_id, kind, failure: failure.cloned() });
        }
    }

    /// Faults the connection. A fault after the notice that ended the session, which failed everything awaiting its answer, still
    /// faults it, and the notice stays what every later request fails with.
    fn fault(&mut self, fault: ProtocolError) {
        let terminated = self.phase == Phase::Terminated;
        self.stop(Phase::Faulted);
        if !terminated {
            let failure = Failure::Fault(fault.clone());
            self.failure = Some(failure.clone());
            self.fail_all(&failure);
            self.drop_routes(Some(&failure));
        }
        self.events.push_back(Event::Faulted(fault));
    }

    fn handle(&mut self, opcode: u8, body: &[u8]) -> Result<(), ProtocolError> {
        let Some(op) = Opcode::from_byte(opcode).filter(|op| op.is_server_to_client()) else {
            return Err(ProtocolError::new(
                FaultCategory::Opcode,
                format!("the opcode 0x{opcode:02x} is no frame a server sends"),
            ));
        };
        if self.phase == Phase::Terminated {
            return Err(ProtocolError::new(
                FaultCategory::Grammar,
                format!("a {op} followed the notice that ended the session"),
            ));
        }
        match op {
            Opcode::Ok | Opcode::Error | Opcode::ResultSchema | Opcode::Row | Opcode::ResultEnd | Opcode::MqlOk => {
                self.handle_answer(op, body)
            }
            Opcode::StatementAnnotations => {
                self.require_asked(Features::STATEMENT_ANNOTATIONS, op)?;
                self.handle_answer(op, body)
            }
            Opcode::Pong => {
                let pong = Pong::parse(body)?;
                let Some(oldest) = self.pings.front() else {
                    return Err(ProtocolError::new(FaultCategory::Correlation, "a Pong arrived for no Ping"));
                };
                if *oldest != pong.echo {
                    return Err(ProtocolError::new(
                        FaultCategory::Correlation,
                        "a Pong echoes bytes other than the oldest Ping awaiting one carried",
                    ));
                }
                self.pings.pop_front();
                self.events.push_back(Event::Pong(pong));
                Ok(())
            }
            Opcode::ChangeNotification => {
                let notification = ChangeNotification::parse(body)?;
                let kind =
                    if notification.source.is_some() { SubscriptionKind::Dependency } else { SubscriptionKind::Change };
                if self.route(&notification.subscription_id, kind)? {
                    self.events.push_back(Event::Change(notification));
                }
                Ok(())
            }
            Opcode::PluginNotification => {
                let notification = PluginNotification::parse(body)?;
                if self.route(&notification.subscription_id, SubscriptionKind::Plugin)? {
                    self.events.push_back(Event::Plugin(notification));
                }
                Ok(())
            }
            Opcode::SubscriptionEnded => {
                let ended = SubscriptionEnded::parse(body)?;
                match self.routes.get(&ended.subscription_id) {
                    None => Ok(()),
                    Some(SubscriptionKind::Plugin) => Err(ProtocolError::body(format!(
                        "a SubscriptionEnded ended the plugin subscription {:?}, which never gets one",
                        ended.subscription_id
                    ))),
                    Some(_) => {
                        self.routes.remove(&ended.subscription_id);
                        self.events.push_back(Event::SubscriptionEnded(ended));
                        Ok(())
                    }
                }
            }
            Opcode::SchemaChanged => self.take_schema_level(SchemaChanged::parse(body)?),
            Opcode::ServerGroup => {
                self.require_asked(Features::SERVER_GROUP, op)?;
                self.take_report(ServerReport::parse(body)?);
                Ok(())
            }
            Opcode::SessionTerminated => {
                let terminated = SessionTerminated::parse(body)?;
                self.end_session(Failure::Terminated(terminated.error.clone()));
                self.events.push_back(Event::SessionTerminated(terminated));
                Ok(())
            }
            Opcode::SessionEnded => {
                self.require_asked(Features::SESSION_ENDED, op)?;
                let ended = SessionEnded::parse(body)?;
                self.end_session(Failure::Ended(ended.clone()));
                self.events.push_back(Event::SessionEnded(ended));
                Ok(())
            }
            _ => Err(ProtocolError::new(FaultCategory::Opcode, format!("the opcode {op} is no frame a server sends"))),
        }
    }

    fn take_schema_level(&mut self, changed: SchemaChanged) -> Result<(), ProtocolError> {
        if !self.authenticated || !self.bound {
            return Err(ProtocolError::body("a SchemaChanged arrived on a connection bound to no database"));
        }
        if changed.schema_level <= self.schema_level {
            return Err(ProtocolError::body(format!(
                "a SchemaChanged reports the schema level {}, not above the {} already reported",
                changed.schema_level, self.schema_level
            )));
        }
        self.schema_level = changed.schema_level;
        self.events.push_back(Event::SchemaChanged(changed));
        Ok(())
    }

    /// Keeps a report that is newer than the last one; a server may send an old one again.
    fn take_report(&mut self, report: ServerReport) {
        if self.report.as_ref().is_none_or(|before| report.follows(before)) {
            self.report = Some(report.clone());
            self.events.push_back(Event::ServerGroup(report));
        }
    }

    fn route(&self, id: &str, kind: SubscriptionKind) -> Result<bool, ProtocolError> {
        match self.routes.get(id) {
            None => Ok(false),
            Some(known) if *known == kind => Ok(true),
            Some(known) => Err(ProtocolError::body(format!(
                "a {} push reached the {} subscription {id:?}",
                kind.as_str(),
                known.as_str()
            ))),
        }
    }

    fn handle_answer(&mut self, op: Opcode, body: &[u8]) -> Result<(), ProtocolError> {
        if body.len() < 4 {
            return Err(ProtocolError::body(format!("a {op} is too short to carry a request identifier")));
        }
        let id = u32::from_le_bytes([body[0], body[1], body[2], body[3]]);
        let Some(request) = self.requests.get(&id) else {
            return Err(ProtocolError::new(
                FaultCategory::Correlation,
                format!("a {op} names request {id}, which awaits no answer"),
            ));
        };
        let kind = request.kind;
        let error = if op == Opcode::Error { Some(ErrorFrame::parse(body, request.commit_outcome)?) } else { None };
        // Answers arrive in the order their requests were sent; only a refusal over the pending budget may overtake.
        let head = self.in_flight.front().copied();
        let budget_refusal =
            error.as_ref().is_some_and(|e| e.class == ErrorClass::ResourcePressure && e.code == "REQUEST_QUEUE_FULL");
        if head != Some(id) && !budget_refusal {
            return Err(ProtocolError::new(
                FaultCategory::Order,
                format!(
                    "a {op} answers request {id} while request {} sent before it awaits its answer",
                    head.unwrap_or(0)
                ),
            ));
        }
        if let Some(frame) = error {
            let repeated = self.repeat_connect(id, &frame);
            let request = self.settle(id, frame.session_state);
            if let Some(repeated_as) = repeated {
                self.events.push_back(Event::ConnectRepeated { request_id: id, repeated_as });
                return Ok(());
            }
            let cancelled = request.as_ref().is_some_and(|r| r.cancel_sent) && frame.to_error().answers_cancellation();
            let refused = (kind == RequestKind::Reset).then(|| frame.to_error());
            self.events.push_back(Event::Error { frame, cancelled });
            if let Some(error) = refused {
                self.reset_failed(error);
            }
            return Ok(());
        }
        match kind {
            RequestKind::Connect | RequestKind::Reset if op != Opcode::Ok => Err(ProtocolError::new(
                FaultCategory::Grammar,
                format!("a {op} answers the {} request {id}, which takes only Ok or Error", kind.as_str()),
            )),
            RequestKind::Connect => {
                let connect = self.requests.get(&id).and_then(|r| r.connect.as_ref());
                let (database, features) =
                    connect.map_or((String::new(), Features::NONE), |c| (c.database.clone(), c.features));
                let ok = ConnectOk::parse(body, features.contains(Features::SERVER_GROUP))?;
                // A Connect naming, byte for byte, the database already bound binds it again, whose level never
                // falls; any other binding starts its levels anew (`connection.md#rebinding`).
                let rebinding = self.bound && database == self.database;
                if rebinding && ok.schema_level < self.schema_level {
                    return Err(ProtocolError::body(format!(
                        "a Connect-Ok binding the database again reports the schema level {}, below the {} read before",
                        ok.schema_level, self.schema_level
                    )));
                }
                self.authenticated = true;
                self.phase = Phase::Ready;
                self.features = features;
                self.report.clone_from(&ok.report);
                self.bound = !is_blank(&database);
                self.database = if self.bound { database } else { String::new() };
                self.schema_level = ok.schema_level;
                self.server_version.clone_from(&ok.server_version);
                // A rebinding Connect replaces the whole session: no push of the old session's subscriptions follows.
                self.drop_routes(None);
                self.settle(id, SessionState::NONE);
                self.holds_state = false;
                self.events.push_back(Event::ConnectOk(ok));
                Ok(())
            }
            RequestKind::Reset => {
                let ok = ResetOk::parse(body)?;
                // The level a Reset-Ok reports is never below one read before it, and every SchemaChanged after it is
                // above it.
                if self.bound && ok.schema_level < self.schema_level {
                    return Err(ProtocolError::body(format!(
                        "a Reset-Ok reports the schema level {}, below the {} read before",
                        ok.schema_level, self.schema_level
                    )));
                }
                self.schema_level = self.schema_level.max(ok.schema_level);
                self.drop_routes(None);
                self.settle(id, SessionState::NONE);
                self.holds_state = false;
                self.events.push_back(Event::ResetOk(ok));
                Ok(())
            }
            RequestKind::Execute => self.handle_execute_answer(op, id, body),
        }
    }

    /// Closes a connection whose `ResetSession` was refused: the client must not reuse the session, so it closes the
    /// connection at once, failing every request behind the reset (`connection.md#reset-ok`).
    fn reset_failed(&mut self, error: ServerError) {
        let failure = Failure::ResetFailed(error);
        self.stop(Phase::Closed);
        self.failure = Some(failure.clone());
        self.fail_all(&failure);
        self.drop_routes(Some(&failure));
        self.events.push_back(Event::Closed(failure));
    }

    fn handle_execute_answer(&mut self, op: Opcode, id: u32, body: &[u8]) -> Result<(), ProtocolError> {
        let grammar = |message: String| Err(ProtocolError::new(FaultCategory::Grammar, message));
        let Some(request) = self.requests.get_mut(&id) else {
            return Ok(());
        };
        if request.annotated && !matches!(op, Opcode::ResultEnd | Opcode::MqlOk) {
            return grammar(format!(
                "a {op} answers request {id} after its StatementAnnotations, behind which only the answer's end comes"
            ));
        }
        match op {
            Opcode::StatementAnnotations => {
                let annotations = StatementAnnotations::parse(body)?;
                request.annotated = true;
                self.events.push_back(Event::Annotations(annotations));
                Ok(())
            }
            Opcode::ResultSchema => {
                if request.decoder.is_some() {
                    return grammar(format!("a second ResultSchema answers request {id}"));
                }
                let schema = Arc::new(decode_result_schema(&body[4..])?);
                request.decoder = Some(RowDecoder::new(Arc::clone(&schema)));
                self.events.push_back(Event::Schema { request_id: id, schema });
                Ok(())
            }
            Opcode::Row => {
                let Some(decoder) = &request.decoder else {
                    return grammar(format!("a Row answers request {id} before its ResultSchema"));
                };
                let row = decoder.decode(&body[4..])?;
                self.events.push_back(Event::Row { request_id: id, row, size: body.len() - 4 });
                Ok(())
            }
            Opcode::ResultEnd => {
                if request.decoder.is_none() {
                    return grammar(format!("a ResultEnd answers request {id} before its ResultSchema"));
                }
                let end = ResultEnd::parse(body)?;
                if !request.total_count && end.total_count != -1 {
                    return Err(ProtocolError::body(format!(
                        "the ResultEnd of request {id} carries the total count {}, which the request did not ask for",
                        end.total_count
                    )));
                }
                let cancelled = request.cancel_sent && !end.statement_outcome;
                self.settle(id, end.session_state);
                self.events.push_back(Event::ResultEnd { end, cancelled });
                Ok(())
            }
            Opcode::MqlOk => {
                if request.decoder.is_some() {
                    return grammar(format!("an MqlOk answers request {id} after its ResultSchema"));
                }
                let ok = MqlOk::parse(body)?;
                if let Some(subscription) = &ok.subscription {
                    if self.routes.contains_key(&subscription.id) {
                        return Err(ProtocolError::body(format!(
                            "SUBSCRIBE named the subscription {:?}, which the session already holds",
                            subscription.id
                        )));
                    }
                    // Routing starts, with the subscription's kind, before the next frame is read: its first push can
                    // follow at once.
                    self.routes.insert(subscription.id.clone(), subscription.kind);
                }
                self.settle(id, ok.session_state);
                self.events.push_back(Event::MqlOk(ok));
                Ok(())
            }
            _ => grammar(format!("an {op} answers the statement {id}, which takes no Ok")),
        }
    }
}
