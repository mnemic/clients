// SPDX-License-Identifier: Apache-2.0

//! What the transactions and batches of both APIs share: the isolation a transaction asks for, the retry policy of a
//! transaction function and its full-jitter waits, the rule that decides whether a failed attempt runs again and
//! where (`conventions.md#retrying-transactions`), and the record a transaction keeps of the failures that decide it.

use std::any::Any;
use std::borrow::Cow;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::ops::Range;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mnemic_protocol::{ExecuteMql, RequestOptions, SessionState, Uuid, leading_word};

use crate::error::{BatchError, BatchStep, CancelReason, Cancelled, Error, RequestOutcome, RollbackFailed};
use crate::outcome::Outcome;
use crate::statement::Statement;

/// The attempts a transaction function makes by default, its first run included.
pub const DEFAULT_MAX_ATTEMPTS: u32 = 5;
/// The ceiling of the random wait after a transaction function's first failed attempt, by default.
pub const DEFAULT_INITIAL_DELAY: Duration = Duration::from_millis(20);
/// The most a wait between attempts may become, by default.
pub const DEFAULT_MAX_DELAY: Duration = Duration::from_secs(1);

/// The isolation a transaction asks for (`transactions.md#isolation-levels`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Isolation {
    /// The server's default, snapshot isolation: `BEGIN TRANSACTION`.
    #[default]
    Default,
    /// `BEGIN TRANSACTION ISOLATION SNAPSHOT`.
    Snapshot,
    /// `BEGIN TRANSACTION ISOLATION SERIALIZABLE`, whose `COMMIT` can also fail with a `Conflict` a retry cures.
    Serializable,
}

impl Isolation {
    /// The statement that begins a transaction of this isolation.
    pub(crate) fn begin(self) -> &'static str {
        match self {
            Self::Default => "BEGIN TRANSACTION",
            Self::Snapshot => "BEGIN TRANSACTION ISOLATION SNAPSHOT",
            Self::Serializable => "BEGIN TRANSACTION ISOLATION SERIALIZABLE",
        }
    }
}

/// How a transaction function runs again: at most `max_attempts` runs, the first included, each after a random wait
/// below a ceiling that starts at `initial_delay` and doubles after each attempt up to `max_delay`. On a pool that follows
/// a server group it is for the attempts that ended in a `Conflict` or a `ResourcePressure` alone: another server that takes
/// over the writes has a time and no number (`server-groups.md#how-often-it-is-sent-again`). A `max_attempts` of 1 keeps the
/// work from running again there too.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetryPolicy {
    max_attempts: u32,
    initial_delay: Duration,
    max_delay: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self { max_attempts: DEFAULT_MAX_ATTEMPTS, initial_delay: DEFAULT_INITIAL_DELAY, max_delay: DEFAULT_MAX_DELAY }
    }
}

impl RetryPolicy {
    /// At most `attempts` runs, the first included, so 1 runs the function once; 5 by default.
    #[must_use]
    pub fn with_max_attempts(mut self, attempts: u32) -> Self {
        self.max_attempts = attempts.max(1);
        self
    }

    /// The ceiling of the wait after the first failed attempt; 20 ms by default.
    #[must_use]
    pub fn with_initial_delay(mut self, delay: Duration) -> Self {
        self.initial_delay = delay;
        self
    }

    /// The most the ceiling grows to; 1 second by default.
    #[must_use]
    pub fn with_max_delay(mut self, delay: Duration) -> Self {
        self.max_delay = delay;
        self
    }

    /// The attempts, the first run included.
    #[must_use]
    pub fn max_attempts(&self) -> u32 {
        self.max_attempts
    }

    /// The first wait's ceiling.
    #[must_use]
    pub fn initial_delay(&self) -> Duration {
        self.initial_delay
    }

    /// The largest ceiling.
    #[must_use]
    pub fn max_delay(&self) -> Duration {
        self.max_delay
    }

    /// The wait after the `nth` failed attempt, from 1: `unit` of its ceiling, a number drawn from 0 up to 1.
    pub(crate) fn pause(&self, nth: u32, unit: f64) -> Duration {
        let doubled = 1_u32 << nth.saturating_sub(1).min(20);
        self.initial_delay.saturating_mul(doubled).min(self.max_delay).mul_f64(unit)
    }
}

/// How a transaction function runs: its transactions' isolation, its retry policy and how long it may take.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TransactionOptions {
    isolation: Isolation,
    retry: RetryPolicy,
    timeout: Option<Duration>,
}

impl TransactionOptions {
    /// Each transaction begun with this isolation.
    #[must_use]
    pub fn with_isolation(mut self, isolation: Isolation) -> Self {
        self.isolation = isolation;
        self
    }

    /// Attempts made by this policy.
    #[must_use]
    pub fn with_retry(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    /// How long the whole call may take, with all its attempts, the waits between them and the wait for a server; no
    /// limit by default. When the time is over, no attempt begins any more and the call fails with [`Error::Cancelled`]. A
    /// statement that runs then ends as by [a timeout of its own](Statement::with_timeout), whose failure the call gives. A
    /// `COMMIT` is never cut short, and asking what became of one takes as long as
    /// [`PoolConfig::with_settle_timeout`](crate::PoolConfig::with_settle_timeout) says.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// The isolation.
    #[must_use]
    pub fn isolation(&self) -> Isolation {
        self.isolation
    }

    /// How long the whole call may take, `None` without a limit.
    #[must_use]
    pub fn timeout(&self) -> Option<Duration> {
        self.timeout
    }

    /// When a call that begins now is over, and the time it was given.
    pub(crate) fn until(&self) -> Option<(Instant, Duration)> {
        self.timeout.and_then(|given| Some((Instant::now().checked_add(given)?, given)))
    }

    /// The retry policy.
    #[must_use]
    pub fn retry(&self) -> RetryPolicy {
        self.retry
    }
}

/// The waits between attempts: full jitter, a random time below a ceiling that doubles after each attempt.
#[derive(Debug)]
pub(crate) struct Backoff {
    ceiling: Duration,
    max: Duration,
    state: u64,
}

impl Backoff {
    pub(crate) fn new(policy: RetryPolicy) -> Self {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u128(SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
        Self { ceiling: policy.initial_delay.min(policy.max_delay), max: policy.max_delay, state: hasher.finish() | 1 }
    }

    /// The next wait, below the current ceiling, which then doubles up to its most.
    pub(crate) fn next_delay(&mut self) -> Duration {
        // xorshift64*: enough to spread retries, which need no secrecy.
        self.state ^= self.state >> 12;
        self.state ^= self.state << 25;
        self.state ^= self.state >> 27;
        let random = self.state.wrapping_mul(0x2545_F491_4F6C_DD1D);
        let ceiling = u64::try_from(self.ceiling.as_nanos()).unwrap_or(u64::MAX);
        let wait = if ceiling == 0 { 0 } else { random % ceiling };
        self.ceiling = (self.ceiling * 2).min(self.max);
        Duration::from_nanos(wait)
    }
}

/// What a failed attempt of a transaction function leads to, as its deciding failure says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Next {
    /// Run the function again, after a wait: an error of a retryable class decided, so on the same connection, or on
    /// another where the connection ended after it.
    Retry,
    /// Run it again on another connection, after a wait: the connection ended before the `COMMIT` was written, a
    /// `SessionTerminated` that failed a statement or the `COMMIT` included, so nothing of the attempt committed.
    RetryElsewhere,
    /// Report the failure.
    Stop,
}

impl Next {
    /// Whether the attempt runs again on the connection it ran on, which is still `open`; otherwise it runs again on
    /// another connection, where the caller has one, or the failure is reported.
    pub(crate) fn here(self, open: bool) -> bool {
        self == Self::Retry && open
    }
}

/// The statement of a transaction function's run with no more time than the call has left.
pub(crate) fn within(statement: &Statement, until: Option<(Instant, Duration)>) -> Cow<'_, Statement> {
    let left = until.map(|(until, _)| until.saturating_duration_since(Instant::now()).max(Duration::from_millis(1)));
    match left.filter(|left| statement.timeout().is_none_or(|own| own > *left)) {
        Some(left) => Cow::Owned(statement.clone().with_timeout(left)),
        None => Cow::Borrowed(statement),
    }
}

/// The error of a call whose time is over, `None` while it is not.
pub(crate) fn out_of_time(until: Option<(Instant, Duration)>, sent: bool) -> Option<Error> {
    let (until, given) = until?;
    (until <= Instant::now()).then(|| {
        let reason = CancelReason::Timeout(given);
        Error::Cancelled(Cancelled { reason, sent, server: None, session_state: None })
    })
}

/// How the end of a transaction failed.
pub(crate) struct Finish {
    /// The failure of the `COMMIT`, or of the statement after which the client sent none.
    pub(crate) failure: Error,
    /// Whether it is the `COMMIT`'s.
    pub(crate) committing: bool,
    /// The failure of the `ROLLBACK` after it.
    pub(crate) rollback: Option<Error>,
}

impl Finish {
    /// Whether the session may still hold the transaction, so that nothing runs again.
    pub(crate) fn may_hold_it(&self) -> bool {
        self.rollback.as_ref().is_some_and(|rollback| !is_lost(rollback))
    }

    /// The error that tells of all of it.
    pub(crate) fn into_error(self) -> Error {
        match self.rollback {
            None => self.failure,
            Some(rollback) => {
                Error::RollbackFailed(Box::new(RollbackFailed { failure: Arc::new(self.failure), rollback }))
            }
        }
    }
}

/// Whether a `ROLLBACK` that failed was lost with its connection, whose end rolls the transaction back whether the
/// `ROLLBACK` ran or not, rather than answered with an error (`conventions.md#retrying-transactions`).
pub(crate) fn is_lost(rollback: &Error) -> bool {
    rollback.ended_connection()
}

/// Whether a call that failed with this left the outcome of a transaction unknown.
pub(crate) fn is_unknown<E: 'static>(failure: &E) -> bool {
    let unknown = |error: &Error| match error {
        Error::TransactionOutcomeUnknown(_) => true,
        Error::RollbackFailed(failed) => {
            matches!(failed.failure.downcast_ref::<Error>(), Some(Error::TransactionOutcomeUnknown(_)))
        }
        _ => false,
    };
    matches!(Reading::of(failure), Reading::Client(error) if unknown(&error))
}

/// Whether a run of a transaction function ended the call or failed.
pub(crate) enum Attempt<T, E> {
    Done(Result<T, E>),
    Failed(Box<FailedRun<T, E>>),
}

/// A run of a transaction function that failed.
pub(crate) struct FailedRun<T, E> {
    /// What the call returns when nothing runs it again.
    pub(crate) error: E,
    /// The failure that decided it.
    pub(crate) deciding: Error,
    /// What the work returned and its transaction, when the `COMMIT` failed.
    pub(crate) commit: Option<(T, Option<Uuid>)>,
    /// Whether nothing runs it again, whatever class the failure is of.
    pub(crate) stops: bool,
}

impl<T, E> FailedRun<T, E> {
    /// Whether the client wrote the `COMMIT`, so that it may have taken effect.
    pub(crate) fn wrote_commit(&self) -> bool {
        self.commit.is_some() && self.deciding.outcome() != Some(RequestOutcome::NotSent)
    }

    /// Whether the function runs again on a server alone.
    pub(crate) fn next(&self) -> Next {
        let unanswered = self.commit.is_some() && self.deciding.outcome() == Some(RequestOutcome::Unknown);
        after_failure(&self.deciding, unanswered, self.stops)
    }
}

/// Whether the attempt whose deciding failure is `failure` runs again (`conventions.md#retrying-transactions`): an
/// error of a retryable class runs it again; the end of the connection runs it again on another connection unless it
/// left a written `COMMIT` without its answer, whose outcome is unknown; `stops` it does as its record says
/// ([`Shared::stops`]), and so does every other failure, also when the connection ended after it.
pub(crate) fn after_failure(failure: &Error, commit_written: bool, stops: bool) -> Next {
    if stops || failure.code() == Some("ROLLBACK_CLEANUP_FAILED") {
        return Next::Stop;
    }
    if failure.ended_connection() {
        // The notice that ends a session fails a COMMIT the session never started; any other end after the COMMIT was written
        // leaves its outcome unknown.
        let terminated = matches!(failure, Error::Server(_) | Error::SessionEnded(_));
        return if !commit_written || terminated { Next::RetryElsewhere } else { Next::Stop };
    }
    if failure.is_retryable() { Next::Retry } else { Next::Stop }
}

/// What a transaction or a batch remembers of its statements (`conventions.md#retrying-transactions`): the first failure
/// of a statement the server received, first by the order the statements were written, which decides the attempt even when
/// the work caught it, since a failed statement makes the transaction abort-only and the connection's end rolls it
/// back; the first statement the client failed because the connection had ended before it was written, which reports
/// that end should the work let it through; and whether any statement failed with `ROLLBACK_CLEANUP_FAILED`.
#[derive(Debug, Default)]
pub(crate) struct Record {
    first: Option<Failed>,
    ended: Option<Error>,
    cleanup_failed: bool,
    /// The first statement that succeeded and left the session without the transaction.
    ended_in: Option<u32>,
    /// The `COMMIT` statements of the work's own or among a batch's, by request identifier.
    commits: Vec<u32>,
    /// The transaction a statement of the application began, while the session holds it.
    held: Option<Uuid>,
    /// Its `BEGIN` and the statements of the application that may begin or end a transaction, by request identifier.
    boundaries: Vec<u32>,
}

/// The failure of a statement the server received, by its request identifier, which a connection gives its requests
/// in the order it writes them.
#[derive(Debug)]
struct Failed {
    id: u32,
    error: Error,
    /// Whether the client gave up on the statement before its answer arrived, which the answer replaces when it is an
    /// error.
    abandoned: bool,
    /// Whether nothing runs the attempt again, whatever class the failure is of: the caller had cancelled the
    /// statement, by its timeout or by dropping its future or its rows, whatever answered it, or nothing at all; or it is
    /// a `COMMIT` of the work's own, written and never answered, which may have committed.
    stops: bool,
}

/// A transaction's record, shared by its statements' futures and rows and by the session, which settles each
/// statement into it as it reads the statement's answer.
#[derive(Clone, Debug, Default)]
pub(crate) struct Shared(Arc<Mutex<Record>>);

impl Shared {
    fn with<R>(&self, f: impl FnOnce(&mut Record) -> R) -> R {
        f(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// A statement the client refused before sending it. Why it refused says what the failure is, never whether the
    /// connection had ended meanwhile: one refused for what it holds, such as a value it cannot bind, is the work's
    /// own failure to return or to catch; one refused because the connection had already ended, the
    /// `SessionTerminated` error every later request fails with included, reports that end should the work return it.
    pub(crate) fn refused(&self, error: &Error) {
        if error.ended_connection() {
            self.with(|record| {
                record.ended.get_or_insert_with(|| error.clone());
            });
        }
    }

    /// Statement `id` ended with `error`, as the session read its answer, whether or not the work ever reads it;
    /// `unwritten` when the connection's end failed it before it was written. A failure of a statement the server
    /// received decides the attempt, the end of the connection under it, before its answer or while its rows arrive,
    /// included; one the server never received, withdrawn by its timeout or failed by the end before it was written,
    /// aborted nothing and is a refusal of the client's. `cancelled` when its caller had cancelled it.
    pub(crate) fn settled(&self, id: u32, error: &Error, unwritten: bool, cancelled: bool) {
        match error {
            Error::Cancelled(cancelled) if !cancelled.was_sent() => {}
            _ if unwritten || error.outcome() == Some(RequestOutcome::NotSent) => self.refused(error),
            _ => self.failed(id, error, false, cancelled),
        }
    }

    /// Statement `id`, which the server received, failed: it is the first failure when no statement written before it
    /// failed, and an error answered to a statement the client gave up on replaces the record of giving up.
    fn failed(&self, id: u32, error: &Error, abandoned: bool, stops: bool) {
        self.with(|record| {
            if error.code() == Some("ROLLBACK_CLEANUP_FAILED") {
                record.cleanup_failed = true;
            }
            let first = match &record.first {
                None => true,
                Some(first) => id < first.id || (id == first.id && first.abandoned && !abandoned),
            };
            // A COMMIT of the work's own, written and never answered, may have committed.
            let in_doubt = matches!(error, Error::Connection(_) | Error::Protocol(_)) && record.commits.contains(&id);
            let stops = stops || in_doubt;
            if first {
                record.first = Some(Failed { id, error: error.clone(), abandoned, stops });
            }
        });
    }

    /// Statement `id` was given up on before its answer ended: one the client had written did what is not known, so
    /// the transaction does not commit; one still waiting to be written is withdrawn, never reaches the server and
    /// aborts nothing.
    pub(crate) fn abandoned(&self, id: u32, written: bool) {
        if written {
            let error = Error::Cancelled(Cancelled {
                reason: CancelReason::Abandoned,
                sent: true,
                server: None,
                session_state: None,
            });
            self.failed(id, &error, true, true);
        }
    }

    /// The failure that decides an attempt whose work returned `failure`: the first failure of a statement the server
    /// received, and without one, the work's own. The work's error is read where its type lets the client read it, as
    /// a [`mnemic::Error`](Error) or a boxed error holding one along its sources: an error of a retryable class
    /// decides as itself, wherever the work met it; an error that ended a connection reports this connection's end
    /// only when the work let a refusal of that end through, and is otherwise the work's own, which runs nothing
    /// again. An error of a type the client cannot read is the work's own, whatever the work met before it, since
    /// nothing tells whether it holds a refusal of the connection's end or the work caught that and failed of its own.
    /// `None` is the work's own failure of any other kind, which ends the call.
    pub(crate) fn deciding<E: 'static>(&self, failure: &E) -> Option<Error> {
        let (first, ended) = self.with(|record| (record.first.as_ref().map(|f| f.error.clone()), record.ended.clone()));
        if first.is_some() {
            return first;
        }
        match Reading::of(failure) {
            Reading::Client(error) if error.is_retryable() => Some(error),
            Reading::Client(error) => (ended.is_some() && error.ended_connection()).then_some(error),
            Reading::Other => None,
        }
    }

    /// The first failure of a statement the server received, which keeps the transaction from committing.
    pub(crate) fn first_failure(&self) -> Option<Error> {
        self.with(|record| record.first.as_ref().map(|f| f.error.clone()))
    }

    /// Notes statement `id`, by its text: whether it is a `COMMIT` of the work's own.
    pub(crate) fn sent(&self, id: u32, mql: &str) {
        if leading_word(mql).is_some_and(|word| word.eq_ignore_ascii_case("COMMIT")) {
            self.with(|record| record.commits.push(id));
        }
    }

    /// Request `id` is a boundary of the transaction's or the batch's own.
    pub(crate) fn bounded(&self, id: u32) {
        self.with(|record| record.boundaries.push(id));
    }

    pub(crate) fn is_bounded_by(&self, id: u32) -> bool {
        self.with(|record| record.boundaries.contains(&id))
    }

    /// Statement `id` succeeded, and its answer reported a session that holds a transaction it began or not, and named
    /// `transaction`, as the one that begins it does. The session hands the answers over in their order.
    pub(crate) fn answered(&self, id: u32, holds: bool, transaction: Option<Uuid>) {
        self.with(|record| {
            if !holds {
                record.ended_in = Some(record.ended_in.map_or(id, |first| first.min(id)));
                record.held = None;
            } else if transaction.is_some() {
                record.held = transaction;
            }
        });
    }

    /// The transaction the session holds, `begun` until a statement of the application's ended it, and then the one another
    /// began, if one did.
    pub(crate) fn held(&self, begun: Option<Uuid>) -> Option<Uuid> {
        self.with(|record| record.held.or(if record.ended_in.is_none() { begun } else { None }))
    }

    /// Whether the work ended the transaction itself, by a `COMMIT` or a `ROLLBACK` it sent as a statement before any
    /// statement failed: what it did is done, so the client commits nothing and runs nothing again. A failed statement
    /// makes the transaction abort-only, so what ends it after that rolled it back, and the failure decides.
    pub(crate) fn ended_by_work(&self) -> bool {
        self.with(|record| {
            record.ended_in.is_some_and(|ended| record.first.as_ref().is_none_or(|first| ended < first.id))
        })
    }

    /// Whether nothing runs the attempt again, whatever class its failure is of: a statement failed with
    /// `ROLLBACK_CLEANUP_FAILED`, the caller had cancelled the one that decides, or that one is a `COMMIT` of the work's
    /// own whose outcome nobody knows.
    pub(crate) fn stops(&self) -> bool {
        self.with(|record| record.cleanup_failed || record.first.as_ref().is_some_and(|first| first.stops))
    }
}

/// What the client reads of a transaction function's failure.
enum Reading {
    /// The client's [`Error`]: the failure itself, or one a boxed failure is or holds along its sources.
    Client(Error),
    /// A failure that holds no client error the client can read: a boxed one holding none, or one of a type the
    /// client cannot look into.
    Other,
}

impl Reading {
    fn of<E: 'static>(failure: &E) -> Self {
        let failure: &dyn Any = failure;
        if let Some(error) = failure.downcast_ref::<Error>() {
            return Self::Client(error.clone());
        }
        let boxed: Option<&(dyn std::error::Error + 'static)> =
            if let Some(b) = failure.downcast_ref::<Box<dyn std::error::Error + Send + Sync>>() {
                Some(&**b)
            } else if let Some(b) = failure.downcast_ref::<Box<dyn std::error::Error + Send>>() {
                Some(&**b)
            } else {
                failure.downcast_ref::<Box<dyn std::error::Error>>().map(|b| &**b)
            };
        let Some(mut next) = boxed else {
            return Self::Other;
        };
        loop {
            if let Some(client) = next.downcast_ref::<Error>() {
                return Self::Client(client.clone());
            }
            match next.source() {
                Some(source) => next = source,
                None => return Self::Other,
            }
        }
    }
}

/// The first words of the statements that take effect only with the transaction they run in
/// (`server-groups.md#what-is-sent-again`). A `COMMIT` saves what stands before it, what follows a `ROLLBACK` commits by
/// itself, and others commit beside the transaction, such as `GRANT` or a statement a plugin adds. No list of those stays
/// complete, so this one names the safe ones.
const COMMIT_WITH_THEIR_TRANSACTION: [&str; 8] =
    ["FROM", "WITH", "INSERT", "UPDATE", "REPLACE", "DELETE", "SEAL", "UNSEAL"];

fn begins_with(mql: &str, words: &[&str]) -> bool {
    leading_word(mql).is_some_and(|first| words.iter().any(|word| first.eq_ignore_ascii_case(word)))
}

/// Whether a statement is known to take effect only with the transaction it runs in.
pub(crate) fn commits_with_its_transaction(mql: &str) -> bool {
    begins_with(mql, &COMMIT_WITH_THEIR_TRANSACTION)
}

/// Whether a statement may commit beside the transaction it runs in, which it neither begins nor ends.
pub(crate) fn may_commit_beside_its_transaction(mql: &str) -> bool {
    !commits_with_its_transaction(mql) && !begins_with(mql, &["BEGIN", "COMMIT", "ROLLBACK"])
}

/// Who sends a statement, which decides whether it names a transaction of its own to commit in, on a connection that
/// reports unknown commit outcomes (`conventions.md#unknown-commit-outcomes`).
#[derive(Clone, Debug)]
pub(crate) enum Sender {
    /// The application, on its own; `collected` when the client reads the whole answer before its caller sees any of it.
    Application { collected: bool },
    /// A transaction or a batch, its `BEGIN TRANSACTION`, which names none.
    Begin(Shared),
    /// A transaction or a batch, its `ROLLBACK` included, which names none. The statement of a transaction settles its failure
    /// into the transaction's record.
    Transaction(Option<Shared>),
    /// A batch, a statement the application gave it, whose failure is settled into the batch's record.
    Batch(Shared),
    /// A transaction or a batch, its `COMMIT` of the transaction `begun`, which a `BEGIN TRANSACTION` named; `settles` when
    /// the client asks what became of it where the answer is lost.
    Commit { begun: Option<Uuid>, settles: bool },
    /// The client, its question what became of a transaction.
    Question,
}

/// A fresh transaction identifier, a version 4 UUID whose bits the standard library's hasher gives, which the operating
/// system seeds with 128 random ones for each thread and which steps with every state made.
pub(crate) fn fresh_transaction() -> Uuid {
    let state = RandomState::new();
    let mut bytes = [0; 16];
    bytes[..8].copy_from_slice(&state.hash_one(0).to_le_bytes());
    bytes[8..].copy_from_slice(&state.hash_one(1).to_le_bytes());
    bytes[6] = bytes[6] & 0x0F | 0x40;
    bytes[8] = bytes[8] & 0x3F | 0x80;
    Uuid::from_bytes(bytes)
}

/// A statement the client sends for a transaction or a batch, with no parameters and no options.
pub(crate) fn plain(mql: &str) -> ExecuteMql {
    ExecuteMql { mql: mql.to_owned(), parameters: Vec::new(), options: RequestOptions::default() }
}

/// Whether the session still holds a transaction it began, which a `ROLLBACK` ends, as the session state of the answer
/// read last reports it: a refused `COMMIT` already ended the transaction.
pub(crate) fn holds_transaction(state: SessionState) -> bool {
    state.contains(SessionState::TRANSACTION)
}

/// Whether the session holds what the `ROLLBACK` of a stopped batch ends: its transaction, or a migration its statements
/// began, which nothing else ends when the client gave up on the statement the batch stopped at.
pub(crate) fn holds_of_batch(state: SessionState) -> bool {
    holds_transaction(state) || state.contains(SessionState::MIGRATION)
}

/// The words that begin the statements which change what transaction or migration a session holds.
const BOUNDARIES: [&str; 5] = ["BEGIN", "COMMIT", "ROLLBACK", "JOIN", "ABORT"];

/// How far a batch came by the answers read so far, which decides what may be written next, whether a `COMMIT` follows and
/// what a failure is reported as: the rules both APIs' batches go by (`conventions.md#batches`).
pub(crate) struct Progress<'a> {
    statements: &'a [Statement],
    /// Whether no statement changes what the session holds, so that all of them go out at once.
    whole: bool,
    state: SessionState,
    held: Option<Uuid>,
    /// Whether something is saved for good, by a `COMMIT` among the statements or by one that ran outside a transaction.
    saved: bool,
    /// Whether the last statement that changed what the session holds ended that, and by its answer left nothing.
    over: bool,
    outcomes: Vec<Outcome>,
}

impl<'a> Progress<'a> {
    /// The progress of a batch whose `BEGIN TRANSACTION` was answered with `begun`.
    pub(crate) fn new(begun: &Outcome, statements: &'a [Statement]) -> Self {
        Self {
            statements,
            whole: !statements.iter().any(|statement| begins_with(statement.text(), &BOUNDARIES)),
            state: begun.session_state(),
            held: begun.transaction_id(),
            saved: false,
            over: false,
            outcomes: Vec::with_capacity(statements.len()),
        }
    }

    /// The statements to write now that every one before them succeeded, without waiting for each other's answers, or `None`
    /// once all of them did. One that changes what the session holds goes alone, since the server runs what stands behind an
    /// error, and a failed read leaves a transaction that a `COMMIT` behind it would commit. Outside a transaction the batch
    /// began each one goes alone, since it commits by itself, or with the transaction another call began meanwhile.
    pub(crate) fn piece(&self) -> Option<Range<usize>> {
        let from = self.outcomes.len();
        let left = self.statements.get(from..).filter(|left| !left.is_empty())?;
        let many = if self.whole {
            left.len()
        } else if !self.over && holds_transaction(self.state) {
            let next = left.iter().position(|statement| begins_with(statement.text(), &BOUNDARIES));
            next.unwrap_or(left.len()).max(1)
        } else {
            1
        };
        Some(from..from + many)
    }

    /// The next statement succeeded with `outcome`.
    pub(crate) fn answered(&mut self, outcome: Outcome) {
        let statement = self.statements[self.outcomes.len()].text();
        let state = outcome.session_state();
        if begins_with(statement, &BOUNDARIES) {
            self.saved |= begins_with(statement, &["COMMIT"]);
            self.over = !begins_with(statement, &["BEGIN", "JOIN"])
                && !holds_of_batch(state)
                && !state.contains(SessionState::JOINED_TRANSACTION);
        } else if !self.whole {
            self.saved |= !holds_of_batch(self.state) && !self.state.contains(SessionState::JOINED_TRANSACTION);
        }
        self.held = if holds_transaction(state) { outcome.transaction_id().or(self.held) } else { None };
        self.state = state;
        self.outcomes.push(outcome);
    }

    /// Whether something of the batch is open, which its own `COMMIT` or `ROLLBACK` ends: not where its statements ended their
    /// last transaction or migration themselves. What the session holds behind that is another call's, also when a statement
    /// of the batch ran in it.
    pub(crate) fn is_open(&self) -> bool {
        !self.over
    }

    /// Whether the next statement begins or joins something while nothing of the batch is open.
    #[cfg_attr(not(feature = "tokio"), allow(dead_code))]
    pub(crate) fn begins_anew(&self) -> bool {
        self.over && begins_with(self.statements[self.outcomes.len()].text(), &["BEGIN", "JOIN"])
    }

    /// The transaction the session holds, which the client's own `COMMIT` ends: the batch's own, unless its statements ended
    /// that one and began another; `None` when it holds none it began, or none the client can name.
    pub(crate) fn held(&self) -> Option<Uuid> {
        self.held
    }

    pub(crate) fn into_outcomes(self) -> Vec<Outcome> {
        self.outcomes
    }

    /// The failure of a batch that stopped at its next statement. A `COMMIT` among the statements that was written and never
    /// answered is the connection's failure and names no transaction, since what stands behind it is not saved.
    pub(crate) fn stopped(self, error: Error, rollback: Option<Error>, stops: bool) -> Error {
        let at = self.outcomes.len();
        if begins_with(self.statements[at].text(), &["COMMIT"])
            && matches!(error, Error::Connection(_) | Error::Protocol(_))
            && error.outcome() == Some(RequestOutcome::Unknown)
        {
            return error.of_batch_commit("a COMMIT among the batch's statements");
        }
        self.failed(BatchStep::Statement(at), error, rollback, stops)
    }

    /// The failure of a batch whose own `COMMIT` failed.
    pub(crate) fn uncommitted(self, error: Error, rollback: Option<Error>, stops: bool) -> Error {
        match error.of_commit(self.held) {
            // A batch's error says that its last transaction is not saved, which an unknown outcome does not.
            unknown @ Error::TransactionOutcomeUnknown(_) => unknown,
            error if error.outcome() == Some(RequestOutcome::Unknown) => error.of_batch_commit("the batch's COMMIT"),
            error => self.failed(BatchStep::Commit, error, rollback, stops),
        }
    }

    fn failed(self, step: BatchStep, error: Error, rollback: Option<Error>, stops: bool) -> Error {
        let (error, rollback) =
            if self.saved { (error.of_saved_batch(), rollback.map(Error::of_saved_batch)) } else { (error, rollback) };
        Error::Batch(Box::new(BatchError { step, outcomes: self.outcomes, error, rollback, stops }))
    }
}

/// The failure of a batch whose `BEGIN TRANSACTION` failed.
pub(crate) fn not_begun(error: Error, stops: bool) -> Error {
    Error::Batch(Box::new(BatchError { step: BatchStep::Begin, outcomes: Vec::new(), error, rollback: None, stops }))
}

/// The text of the `ROLLBACK` that ends a failed attempt.
pub(crate) const ROLLBACK: &str = "ROLLBACK";

/// Why a `ROLLBACK` that was written and then failed closes its connection.
pub(crate) const ROLLBACK_FAILED: &str = "the ROLLBACK of a failed transaction failed";

/// The failure of an attempt whose `ROLLBACK` failed too, as an application's error type takes it.
pub(crate) fn rollback_failed<E>(failure: E, rollback: Error) -> E
where
    E: From<Error> + Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let failure: Box<dyn std::error::Error + Send + Sync> = failure.into();
    E::from(Error::RollbackFailed(Box::new(RollbackFailed { failure: Arc::from(failure), rollback })))
}
