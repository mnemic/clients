// SPDX-License-Identifier: Apache-2.0

//! The client's one error type.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use crate::known::NoServer;
use mnemic_protocol::{
    COMMIT_OUTCOME_UNKNOWN, ErrorClass, FaultCategory, ProtocolError, ServerError, SessionEnded, SessionState, Uuid,
};

use crate::outcome::Outcome;

/// What is known about a request that failed without its answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RequestOutcome {
    /// The client never wrote the request, so it had no effect.
    NotSent,
    /// The client wrote the request and its answer never arrived: a write it carried may have committed.
    Unknown,
}

impl fmt::Display for RequestOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotSent => "not sent",
            Self::Unknown => "unknown",
        })
    }
}

/// Why a request was cancelled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CancelReason {
    /// Its timeout passed.
    Timeout(Duration),
    /// The application stopped waiting for it, by dropping its future or its rows.
    Abandoned,
}

impl fmt::Display for CancelReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout(d) => write!(f, "its timeout of {d:?} passed"),
            Self::Abandoned => f.write_str("the application stopped waiting for it"),
        }
    }
}

/// A server that broke the protocol, which faulted the connection.
#[derive(Clone, Debug)]
pub struct ProtocolFault {
    pub(crate) fault: ProtocolError,
    pub(crate) outcome: Option<RequestOutcome>,
}

impl ProtocolFault {
    /// The rule the frame broke, in the conformance kit's terms.
    #[must_use]
    pub fn category(&self) -> FaultCategory {
        self.fault.category()
    }

    /// Which frame and which field.
    #[must_use]
    pub fn message(&self) -> &str {
        self.fault.message()
    }

    /// What is known of the request the fault failed, when it failed one.
    #[must_use]
    pub fn outcome(&self) -> Option<RequestOutcome> {
        self.outcome
    }
}

/// A failure of the transport: the socket, TLS, the end of the server's stream, or a connection the client closed.
#[derive(Clone, Debug)]
pub struct ConnectionError {
    pub(crate) message: String,
    pub(crate) outcome: RequestOutcome,
    pub(crate) timeout: bool,
    pub(crate) source: Option<Arc<dyn std::error::Error + Send + Sync>>,
}

impl ConnectionError {
    pub(crate) fn new(message: impl Into<String>, outcome: RequestOutcome) -> Self {
        Self { message: message.into(), outcome, timeout: false, source: None }
    }

    pub(crate) fn timed_out(mut self) -> Self {
        self.timeout = true;
        self
    }

    pub(crate) fn with_source(mut self, source: impl std::error::Error + Send + Sync + 'static) -> Self {
        self.source = Some(Arc::new(source));
        self
    }

    /// What happened.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    /// Whether the request it failed was written, in which case what it did is unknown.
    #[must_use]
    pub fn outcome(&self) -> RequestOutcome {
        self.outcome
    }

    /// Whether a bound of the client's passed: opening the connection, its TLS handshake, the `Connect`'s answer, a
    /// cancelled request's grace, a pool's probe or a pool's reset.
    #[must_use]
    pub fn is_timeout(&self) -> bool {
        self.timeout
    }
}

/// A request the client cancelled whose answer the cancellation table reports as cancellation, or one withdrawn
/// before it was written.
#[derive(Clone, Debug)]
pub struct Cancelled {
    pub(crate) reason: CancelReason,
    pub(crate) sent: bool,
    pub(crate) server: Option<ServerError>,
    pub(crate) session_state: Option<SessionState>,
}

impl Cancelled {
    /// Why it was cancelled.
    #[must_use]
    pub fn reason(&self) -> CancelReason {
        self.reason
    }

    /// Whether the request had been written; one withdrawn before it was written never reached the server.
    #[must_use]
    pub fn was_sent(&self) -> bool {
        self.sent
    }

    /// The `Cancellation`-class error the server answered with, when it answered with one.
    #[must_use]
    pub fn server_error(&self) -> Option<&ServerError> {
        self.server.as_ref()
    }

    /// What the session held once the request settled, when the server answered it.
    #[must_use]
    pub fn session_state(&self) -> Option<SessionState> {
        self.session_state
    }
}

/// Something the client refused to do, before it sent anything for it, for what it holds, for a limit or on a handle
/// the application finished: a malformed URL or certificate fingerprint, a value it cannot bind, a statement whose
/// values would not be parameters, a conversion that would change a value, a frame over the limit in force, a statement
/// on a connection that used every request identifier, which has not ended but takes no further request, or on a
/// closed pool. A statement on a connection that ended fails with that end instead (`conventions.md#telemetry`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub(crate) message: String,
    pub(crate) rule: Option<&'static str>,
}

impl Refusal {
    /// Why.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    /// The rule a refusal breaks, as the conformance kit names it: for a connection URL the rule of the grammar
    /// `urls.json` names (`scheme`, `query`, `fragment`, `path`, `at`, `user`, `percent`, `utf8`, `host`, `ipv6` or
    /// `port`), and for a name MQL reads as no name the rule `names.json` names (`empty`, `white-space` or `nul`).
    #[must_use]
    pub fn rule(&self) -> Option<&'static str> {
        self.rule
    }
}

/// A pool that leased no connection within its wait: every connection it may hold was leased all along, so nothing
/// reached the server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoolExhausted {
    pub(crate) address: String,
    pub(crate) database: String,
    pub(crate) max_connections: usize,
    pub(crate) waited: Duration,
}

impl PoolExhausted {
    /// The server's host and port.
    #[must_use]
    pub fn address(&self) -> &str {
        &self.address
    }

    /// The database the pool's connections are bound to.
    #[must_use]
    pub fn database(&self) -> &str {
        &self.database
    }

    /// The most connections the pool holds.
    #[must_use]
    pub fn max_connections(&self) -> usize {
        self.max_connections
    }

    /// How long the lease waited.
    #[must_use]
    pub fn waited(&self) -> Duration {
        self.waited
    }
}

/// Where a batch stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BatchStep {
    /// Its `BEGIN TRANSACTION`, before any of its statements was sent.
    Begin,
    /// The statement at this position.
    Statement(usize),
    /// Its `COMMIT`, after every statement succeeded.
    Commit,
}

/// A batch that stopped at its first failure: where, the outcomes of its statements before it, and the failure. The
/// batch committed nothing but what its statements commit by themselves, as a `GRANT` does, a `COMMIT` of its own that the
/// outcomes hold, and each statement that ran outside its transaction, behind such a `COMMIT` or a `ROLLBACK`: one whose answer
/// the end of the connection took may be saved too. Once something of the batch is saved by such a `COMMIT` or outside a
/// transaction, the error is never [retryable](Error::is_retryable), since running the batch again would apply that twice. A
/// `COMMIT` of the client's whose outcome it cannot know is no such error: the batch then fails with
/// [`Error::TransactionOutcomeUnknown`], which names the transaction that `COMMIT` was sent into, or, for one written and
/// never answered on a connection that does not report unknown commit outcomes, with the connection's failure, whose message
/// says that the batch may have committed. Nor is a `COMMIT` among the statements that was written and never answered: it is
/// that failure of the connection on every connection, since what stands behind it is not saved and its transaction says
/// nothing of the batch.
#[derive(Clone, Debug)]
pub struct BatchError {
    pub(crate) step: BatchStep,
    pub(crate) outcomes: Vec<Outcome>,
    pub(crate) error: Error,
    /// The error the server answered the `ROLLBACK` with.
    pub(crate) rollback: Option<Error>,
    /// Whether nothing sends it again, whatever class its failure is of, as its caller stopped the statement it failed at.
    pub(crate) stops: bool,
}

impl BatchError {
    /// Where the batch stopped.
    #[must_use]
    pub fn step(&self) -> BatchStep {
        self.step
    }

    /// The outcomes of the statements that succeeded before it stopped.
    #[must_use]
    pub fn outcomes(&self) -> &[Outcome] {
        &self.outcomes
    }

    /// The failure that stopped it.
    #[must_use]
    pub fn error(&self) -> &Error {
        &self.error
    }

    /// The error the server answered the `ROLLBACK` after it with, `None` when it rolled back or the connection ended,
    /// which rolls back too. The session may have held the transaction still, so its connection was closed and the batch
    /// was not sent again.
    #[must_use]
    pub fn rollback(&self) -> Option<&Error> {
        self.rollback.as_ref()
    }
}

/// A transaction attempt that failed and whose `ROLLBACK` failed after it: the session may still hold the
/// transaction, so the connection was closed and nothing ran again.
#[derive(Clone, Debug)]
pub struct RollbackFailed {
    pub(crate) failure: Arc<dyn std::error::Error + Send + Sync>,
    pub(crate) rollback: Error,
}

impl RollbackFailed {
    /// The attempt's failure.
    #[must_use]
    pub fn failure(&self) -> &(dyn std::error::Error + Send + Sync + 'static) {
        &*self.failure
    }

    /// The `ROLLBACK`'s failure.
    #[must_use]
    pub fn rollback(&self) -> &Error {
        &self.rollback
    }

    /// The attempt's failure as the client's [`Error`], when it is one, which the error reports first: its server
    /// error, code, class and `error.type` are the failure's (`conventions.md#retrying-transactions`).
    pub(crate) fn attempt(&self) -> Option<&Error> {
        self.failure.downcast_ref::<Error>()
    }
}

/// Whether a commit took effect cannot be known (`conventions.md#unknown-commit-outcomes`): running the work again may
/// apply it twice, and dropping it may lose it.
#[derive(Clone, Debug)]
pub struct TransactionOutcomeUnknown {
    pub(crate) transaction_id: Uuid,
    pub(crate) error: ServerError,
    pub(crate) cause: Option<Error>,
}

impl TransactionOutcomeUnknown {
    /// The transaction that may have committed.
    #[must_use]
    pub fn transaction_id(&self) -> Uuid {
        self.transaction_id
    }

    /// The error the server answered, with its class and code; `Cancellation / COMMIT_OUTCOME_UNKNOWN` when no answer
    /// came.
    #[must_use]
    pub fn server_error(&self) -> &ServerError {
        &self.error
    }

    /// The connection's failure when no answer came, and `None` for an error the server answered.
    #[must_use]
    pub fn cause(&self) -> Option<&Error> {
        self.cause.as_ref()
    }
}

/// Every failure the client reports.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum Error {
    /// The server answered the request with an Error frame, or ended the session (`Cancellation /
    /// SESSION_TERMINATED`); decide what to do from its class and code, never its message.
    Server(ServerError),
    /// A server plugin ended the session for a reason of its own (`Transient / SESSION_ENDED`), once it ran no request
    /// and held no transaction or migration. None of the requests it fails ran, so each may be sent again on a new
    /// connection.
    SessionEnded(SessionEnded),
    /// Whether a commit took effect cannot be known: an error the server marked with the transaction it left in doubt, a
    /// transaction's or a batch's `COMMIT` answered `COMMIT_OUTCOME_UNKNOWN`, or, with
    /// [`Config::with_unknown_commit_outcomes`](crate::Config::with_unknown_commit_outcomes), a `COMMIT` or a statement
    /// sent on its own that was written and never answered. A transaction function never runs its work again after one.
    TransactionOutcomeUnknown(Box<TransactionOutcomeUnknown>),
    /// The server broke the protocol and the connection faulted; it is never reused.
    Protocol(ProtocolFault),
    /// The transport failed, the server's stream ended, or the connection was closed.
    Connection(ConnectionError),
    /// The request was cancelled.
    Cancelled(Cancelled),
    /// The client refused before sending anything.
    Refused(Refusal),
    /// A pool leased no connection within its wait.
    PoolExhausted(PoolExhausted),
    /// No server fits the call, or none answered, within its wait: a client of several servers makes it itself.
    NoServer(Box<NoServer>),
    /// A batch stopped at its first failure.
    Batch(Box<BatchError>),
    /// A transaction's `ROLLBACK` failed after its attempt failed.
    RollbackFailed(Box<RollbackFailed>),
}

impl Error {
    /// A refusal, `Error::Refused` with `message` and no rule: what a type of the application's own returns from its
    /// [`FromValue`](crate::FromValue) for a value it cannot hold, such as one no member of its enum names, or from
    /// its [`ToParameter`](crate::ToParameter) for one it cannot bind, as the client's own types refuse theirs. A
    /// model's field that reads the type refuses its row with the message, after the model's and the field's names.
    #[must_use]
    pub fn refused(message: impl Into<String>) -> Self {
        Self::Refused(Refusal { message: message.into(), rule: None })
    }

    /// The error the server answered a request with, of unknown outcome when it names the transaction it left in doubt.
    pub(crate) fn answered(error: ServerError) -> Self {
        match error.transaction_in_doubt() {
            Some(transaction_id) => Self::TransactionOutcomeUnknown(Box::new(TransactionOutcomeUnknown {
                transaction_id,
                error,
                cause: None,
            })),
            None => Self::Server(error),
        }
    }

    /// The unknown outcome of a commit whose request was written and never answered, since the connection failed.
    pub(crate) fn unanswered(transaction_id: Uuid, cause: Self) -> Self {
        let message = "the connection ended after the request was written and before its answer arrived, so its \
                       transaction may have committed";
        let error = ServerError::new(ErrorClass::Cancellation, COMMIT_OUTCOME_UNKNOWN, message, None)
            .with_transaction_in_doubt(transaction_id);
        Self::TransactionOutcomeUnknown(Box::new(TransactionOutcomeUnknown {
            transaction_id,
            error,
            cause: Some(cause),
        }))
    }

    /// The error of a transaction function that could not learn what became of its `COMMIT`.
    pub(crate) fn unsettled(self, transaction: Option<Uuid>) -> Self {
        match (self, transaction) {
            (error @ Self::TransactionOutcomeUnknown(_), _) | (error, None) => error,
            (cause, Some(transaction)) => Self::unanswered(transaction, cause),
        }
    }

    /// The same where the pool was closed before a server said what became of the transaction.
    pub(crate) fn unsettled_at_close(self, transaction: Option<Uuid>) -> Self {
        let Some(transaction_id) = transaction else {
            return self;
        };
        let message =
            "the pool was closed before a server said what became of the transaction, which may have committed";
        let error = ServerError::new(ErrorClass::Cancellation, COMMIT_OUTCOME_UNKNOWN, message, None)
            .with_transaction_in_doubt(transaction_id);
        Self::TransactionOutcomeUnknown(Box::new(TransactionOutcomeUnknown {
            transaction_id,
            error,
            cause: Some(match self {
                Self::TransactionOutcomeUnknown(unknown) => unknown.cause.unwrap_or(Self::Server(unknown.error)),
                error => error,
            }),
        }))
    }

    /// The error that ended the attempt of a transaction which turned out not to have committed: no longer one of unknown
    /// outcome.
    pub(crate) fn not_committed(self) -> Self {
        match self {
            Self::TransactionOutcomeUnknown(unknown) => {
                let error = unknown.error;
                unknown.cause.unwrap_or_else(|| {
                    Self::Server(ServerError::new(error.class(), error.code(), error.message(), error.session_state()))
                })
            }
            error => error,
        }
    }

    /// The failure of the `COMMIT` of a transaction, which its `BEGIN TRANSACTION` named: one answered
    /// `COMMIT_OUTCOME_UNKNOWN` names the transaction, and any other is itself.
    pub(crate) fn of_commit(self, transaction: Option<Uuid>) -> Self {
        match (self, transaction) {
            (Self::Server(error), Some(transaction)) if error.code() == COMMIT_OUTCOME_UNKNOWN => {
                Self::answered(error.with_transaction_in_doubt(transaction))
            }
            (error, _) => error,
        }
    }

    /// The failure of a batch of which something is saved, which no retry follows.
    pub(crate) fn of_saved_batch(self) -> Self {
        match self {
            Self::Server(error) => Self::Server(error.with_batch_saved()),
            Self::SessionEnded(mut ended) => {
                ended.error = ended.error.with_batch_saved();
                Self::SessionEnded(ended)
            }
            Self::Cancelled(mut cancelled) => {
                cancelled.server = cancelled.server.map(ServerError::with_batch_saved);
                Self::Cancelled(cancelled)
            }
            error => error,
        }
    }

    /// The connection's failure under `what`, a batch's `COMMIT` or one among its statements, written and never answered,
    /// where no transaction is named: the same kind of error, whose message says what running the batch again may do.
    pub(crate) fn of_batch_commit(self, what: &str) -> Self {
        let message = |cause: &str| {
            format!(
                "the connection ended before {what} was answered, so the outcome of the commit is unknown, and running the \
                 batch again may apply it twice: {cause}"
            )
        };
        match self {
            Self::Connection(mut error) => {
                error.message = message(&error.message);
                Self::Connection(error)
            }
            Self::Protocol(mut error) => {
                error.fault = ProtocolError::new(error.fault.category(), message(error.fault.message()));
                Self::Protocol(error)
            }
            error => error,
        }
    }

    pub(crate) fn connection(message: impl Into<String>, outcome: RequestOutcome) -> Self {
        Self::Connection(ConnectionError::new(message, outcome))
    }

    /// The server's error, when the server reported one: a cancellation the server answered included, a batch's
    /// failure, and the failure of a transaction attempt whose `ROLLBACK` failed after it, when that failure is a
    /// client error, since the error reports the attempt's failure first. A connection's failure has none, also when a
    /// refusal of the server's ended it.
    #[must_use]
    pub fn server_error(&self) -> Option<&ServerError> {
        match self {
            Self::Server(e) | Self::SessionEnded(SessionEnded { error: e, .. }) => Some(e),
            Self::TransactionOutcomeUnknown(u) => Some(&u.error),
            Self::Cancelled(c) => c.server.as_ref(),
            Self::Batch(b) => b.error.server_error(),
            Self::RollbackFailed(r) => r.attempt().and_then(Self::server_error),
            Self::Protocol(_) | Self::Connection(_) | Self::Refused(_) | Self::PoolExhausted(_) | Self::NoServer(_) => {
                None
            }
        }
    }

    /// The [server error](Self::server_error)'s class, or that of a [`NoServer`].
    #[must_use]
    pub fn class(&self) -> Option<ErrorClass> {
        match self {
            Self::NoServer(none) => Some(none.class()),
            _ => self.server_error().map(ServerError::class),
        }
    }

    /// The [server error](Self::server_error)'s code, such as `UNIQUE_VIOLATION`, or that of a [`NoServer`].
    #[must_use]
    pub fn code(&self) -> Option<&str> {
        match self {
            Self::NoServer(none) => Some(none.code()),
            _ => self.server_error().map(ServerError::code),
        }
    }

    /// Whether the [server error](Self::server_error) is of a class a retried transaction runs again on: `Transient`,
    /// `Conflict` or `ResourcePressure`, by the class alone, and never one of unknown outcome, nor one that stopped a
    /// statement its caller cancelled, which is that cancellation, nor one that stopped a batch of which something is saved.
    #[must_use]
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Cancelled(_) => false,
            Self::NoServer(none) => none.is_retryable(),
            Self::Batch(b) => b.error.is_retryable(),
            Self::RollbackFailed(r) => r.attempt().is_some_and(Self::is_retryable),
            _ => self.server_error().is_some_and(ServerError::is_retryable),
        }
    }

    /// What is known of the request, for a failure without its answer; for a batch, of the request it stopped at.
    #[must_use]
    pub fn outcome(&self) -> Option<RequestOutcome> {
        match self {
            Self::Protocol(p) => p.outcome,
            Self::Connection(c) => Some(c.outcome),
            Self::TransactionOutcomeUnknown(u) if u.cause.is_some() => Some(RequestOutcome::Unknown),
            Self::Cancelled(c) if !c.sent => Some(RequestOutcome::NotSent),
            Self::NoServer(none) if none.sent => None,
            Self::Refused(_) | Self::PoolExhausted(_) | Self::NoServer(_) => Some(RequestOutcome::NotSent),
            Self::Batch(b) => b.error.outcome(),
            _ => None,
        }
    }

    /// Whether the failure ended the connection or its session before the answer arrived: the connection failed,
    /// faulted or was closed, or the server ended the session, which rolls a transaction it held back.
    pub(crate) fn ended_connection(&self) -> bool {
        match self {
            Self::Connection(_) | Self::Protocol(_) | Self::SessionEnded(_) => true,
            Self::Server(e) => e.code() == "SESSION_TERMINATED" && e.class() == ErrorClass::Cancellation,
            _ => false,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Server(e) => write!(f, "mnemic: {e}"),
            Self::SessionEnded(ended) => write!(f, "mnemic: {} ({})", ended.error, ended.reason),
            Self::TransactionOutcomeUnknown(u) => {
                write!(f, "mnemic: {} (whether transaction {} committed is unknown)", u.error, u.transaction_id)
            }
            Self::Protocol(p) => {
                write!(f, "mnemic: {}", p.fault)?;
                if let Some(outcome) = p.outcome {
                    write!(f, " (the request's outcome is {outcome})")?;
                }
                Ok(())
            }
            Self::Connection(c) => {
                write!(f, "mnemic: {} (the request's outcome is {})", c.message, c.outcome)?;
                if let Some(source) = &c.source {
                    write!(f, ": {source}")?;
                }
                Ok(())
            }
            Self::Cancelled(c) => {
                write!(f, "mnemic: the request was cancelled: {}", c.reason)?;
                if !c.sent {
                    f.write_str("; it was withdrawn before it was written")?;
                }
                Ok(())
            }
            Self::Refused(r) => write!(f, "mnemic: {}", r.message),
            Self::PoolExhausted(p) => write!(
                f,
                "mnemic: the pool of {} connections to {}/{} leased none within {:?}: every one was leased",
                p.max_connections, p.address, p.database, p.waited
            ),
            Self::NoServer(none) => write!(f, "mnemic: {none}"),
            Self::Batch(b) => {
                let at = match b.step {
                    BatchStep::Begin => "its BEGIN TRANSACTION".to_owned(),
                    BatchStep::Statement(i) => format!("statement {i}"),
                    BatchStep::Commit => "its COMMIT".to_owned(),
                };
                let error = b.error.to_string();
                write!(f, "mnemic: the batch stopped at {at}: {}", error.strip_prefix("mnemic: ").unwrap_or(&error))
            }
            Self::RollbackFailed(r) => {
                let rollback = r.rollback.to_string();
                write!(
                    f,
                    "mnemic: the transaction failed ({}), and its ROLLBACK failed too ({}), so the connection was closed",
                    r.failure,
                    rollback.strip_prefix("mnemic: ").unwrap_or(&rollback)
                )
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Server(e) | Self::SessionEnded(SessionEnded { error: e, .. }) => Some(e),
            Self::TransactionOutcomeUnknown(u) => {
                Some(u.cause.as_ref().map_or(&u.error as &(dyn std::error::Error + 'static), |cause| cause))
            }
            Self::Protocol(p) => Some(&p.fault),
            Self::Connection(c) => c.source.as_deref().map(|s| s as &(dyn std::error::Error + 'static)),
            Self::Cancelled(c) => c.server.as_ref().map(|s| s as &(dyn std::error::Error + 'static)),
            Self::NoServer(none) => none.last.as_ref().map(|last| last as _),
            Self::Refused(_) | Self::PoolExhausted(_) => None,
            Self::Batch(b) => Some(&b.error),
            Self::RollbackFailed(r) => Some(&*r.failure),
        }
    }
}

impl From<mnemic_protocol::ValueError> for Error {
    fn from(e: mnemic_protocol::ValueError) -> Self {
        Self::refused(e.message())
    }
}

/// A result of the client.
pub type Result<T, E = Error> = std::result::Result<T, E>;
