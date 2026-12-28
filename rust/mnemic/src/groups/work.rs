// SPDX-License-Identifier: Apache-2.0

//! How a pool runs work, for both transports: it sends again what the table of `sent_again.rs` says
//! (`server-groups.md#what-is-sent-again`), and asks what became of a transaction whose `COMMIT` has no answer
//! (`server-groups.md#a-lost-commit`).

use std::borrow::Cow;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use mnemic_protocol::{DeclaredRead, Position, ServerFlags, Uuid, leading_word};

use super::ServerKey;
use super::hub::{Hub, Leased, Transport, Want, Wire};
use super::sent_again::{self, Asked, End, Next, Settled, Told, Work};
use crate::address::Reads;
use crate::error::{BatchStep, Error, RequestOutcome, Result};
use crate::known::TransactionOutcome;
use crate::outcome::Outcome;
use crate::statement::Statement;
use crate::telemetry::{Operation, Recording, batch_name, batch_text, leading_keyword};
use crate::transaction::{Backoff, Isolation, RetryPolicy};

/// How often a statement or a batch is sent at most.
const ATTEMPTS: u32 = 5;
/// The oldest transaction a server is asked about.
const OLDEST: Duration = Duration::from_secs(24 * 60 * 60);
/// How long a server waits for a transaction that runs still before it answers.
const LONGEST_WAIT: Duration = Duration::from_secs(5);

/// What a pool runs by itself.
pub(crate) enum Job<'a> {
    Execute(Cow<'a, Statement>),
    Query(Cow<'a, Statement>),
    Subscribe(Cow<'a, Statement>),
    Batch(&'a [Statement], Isolation),
}

/// What came of it.
pub(crate) enum Done<T: Runner> {
    Outcome(Outcome),
    Rows(T::Rows),
    Subscription(T::Subscription),
    Outcomes(Vec<Outcome>),
}

/// A transport that runs work on a connection.
pub(crate) trait Runner: Transport {
    type Rows: Send;
    type Subscription: Send;
    /// Runs the job, which an operation records already, and gives the lease back once it is over. The rows of a query are
    /// handed over once the first of them arrived when it `follows` a group, so that a query which broke off before can be
    /// sent again.
    fn run(
        leased: Leased<Self>,
        job: &Job<'_>,
        follows: bool,
        recording: Recording,
    ) -> impl Future<Output = Result<Done<Self>>> + Send;
    /// Asks what became of a transaction.
    fn ask(conn: &Self::Conn, statement: &Statement) -> impl Future<Output = Result<Outcome>> + Send;
}

impl<'a> Job<'a> {
    /// The text that names its operation, and what it asks of the servers.
    fn statement(&self) -> Option<&Statement> {
        match self {
            Self::Execute(statement) | Self::Query(statement) | Self::Subscribe(statement) => Some(statement),
            Self::Batch(..) => None,
        }
    }

    /// Whether it is a batch with a `COMMIT` of its own.
    fn commits_itself(&self) -> bool {
        let commits = |statement: &Statement| {
            leading_word(statement.text()).is_some_and(|word| word.eq_ignore_ascii_case("COMMIT"))
        };
        matches!(self, Self::Batch(statements, _) if statements.iter().any(commits))
    }

    /// The same job with its statement sent as this declared read, and within this time.
    fn prepared(&self, read: Option<DeclaredRead>, timeout: Option<Duration>) -> Job<'a> {
        let changed = |statement: &Cow<'a, Statement>| match (read, timeout) {
            (None, timeout) if timeout == statement.timeout() => statement.clone(),
            _ => Cow::Owned(statement.as_ref().clone().prepared(read, timeout)),
        };
        match self {
            Self::Execute(statement) => Job::Execute(changed(statement)),
            Self::Query(statement) => Job::Query(changed(statement)),
            Self::Subscribe(statement) => Job::Subscribe(changed(statement)),
            Self::Batch(statements, isolation) => Job::Batch(statements, *isolation),
        }
    }
}

/// How the attempt that failed with `error` ended, and `None` for a failure of the client's own, which nothing follows.
/// `only_reads` says that its server did not take writes.
fn end_of(error: &Error, only_reads: bool) -> Option<End> {
    let lost = |outcome: Option<RequestOutcome>| {
        if outcome == Some(RequestOutcome::NotSent) { End::NotWritten } else { End::Lost }
    };
    Some(match error {
        Error::SessionEnded(_) => End::NotRun,
        Error::Server(_) if error.ended_connection() => End::NotRun,
        Error::TransactionOutcomeUnknown(unknown) if unknown.cause().is_some() => End::Lost,
        Error::TransactionOutcomeUnknown(unknown) => {
            End::Answered { class: Some(unknown.error.class()), told: Told::InDoubt, refused_user: false }
        }
        Error::Server(server) => End::Answered {
            class: Some(server.class()),
            told: if server.nothing_committed() { Told::Nothing } else { Told::Unsaid },
            refused_user: only_reads && matches!(server.code(), "AUTHENTICATION_FAILED" | "INSUFFICIENT_PRIVILEGE"),
        },
        Error::Connection(_) | Error::Protocol(_) => lost(error.outcome()),
        // Until its COMMIT is written, nothing of a batch takes effect.
        Error::Batch(batch) => match end_of(batch.error(), only_reads)? {
            End::NotWritten if batch.step() == BatchStep::Begin => End::NotWritten,
            End::NotWritten => End::NotRun,
            End::Lost if batch.step() != BatchStep::Commit => End::NotRun,
            End::Answered { class, .. } if batch.step() != BatchStep::Commit => {
                End::Answered { class, told: Told::Nothing, refused_user: false }
            }
            end => end,
        },
        _ => return None,
    })
}

/// The moment before a transaction's `BEGIN` was sent, by the clock that never goes back and by the wall clock: the first
/// may stand still while the machine sleeps, and the second may be set back.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Begun(Instant, SystemTime);

impl Begun {
    pub(crate) fn now() -> Self {
        Self(Instant::now(), SystemTime::now())
    }

    fn age(self) -> Duration {
        Self::longer(self.0.elapsed(), self.1.elapsed().ok())
    }

    fn longer(steady: Duration, wall: Option<Duration>) -> Duration {
        steady.max(wall.unwrap_or_default())
    }
}

/// The question about a transaction, its age rounded up; without one when it is unknown or past a day.
fn question(transaction: Uuid, age: Option<Duration>, wait: Option<Duration>) -> Statement {
    let mut options = Vec::new();
    if let Some(age) = age {
        options.push(format!("AGE '{}s'", age.as_secs() + 1));
    }
    if let Some(wait) = wait {
        options.push(format!("WAIT '{}ms'", wait.min(LONGEST_WAIT).as_millis().max(1)));
    }
    let options = if options.is_empty() { String::new() } else { format!(" OPTION({})", options.join(", ")) };
    Statement::new(format!("SHOW TRANSACTION OUTCOME '{transaction}'{options}"))
}

/// What a transaction function does after an attempt that failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Follow {
    /// It runs again, after a pause.
    Again,
    /// It asks what became of the transaction.
    Settle,
    /// It fails with the error that ended the attempt.
    Fail,
}

/// What came of asking about a transaction function's `COMMIT`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    Committed,
    NotCommitted,
    Unknown,
}

/// The attempts in a row of which nothing was written, since their connections had ended before. The first is followed by the
/// next at once. Then the pauses begin and grow, though the attempts do not count, for a server may end each session as it
/// begins.
pub(crate) struct Unwritten {
    policy: RetryPolicy,
    backoff: Backoff,
    row: u32,
}

impl Unwritten {
    pub(crate) fn new(policy: RetryPolicy) -> Self {
        Self { policy, backoff: Backoff::new(policy), row: 0 }
    }

    /// Notes an attempt that ended, and returns which pause follows, 0 for none; `None` when something was written, whose
    /// attempts have pauses of their own.
    pub(crate) fn ended(&mut self, unwritten: bool) -> Option<u32> {
        if !unwritten {
            self.row = 0;
            return None;
        }
        if self.row == 0 {
            self.backoff = Backoff::new(self.policy);
        }
        self.row += 1;
        Some(self.row - 1)
    }
}

/// The attempts of one transaction function.
pub(crate) struct Tries {
    pub(crate) want: Want,
    policy: RetryPolicy,
    backoff: Backoff,
    /// The attempts that count, the one that runs included.
    pub(crate) attempt: u32,
    unwritten: Unwritten,
    /// Which pause follows an attempt of which nothing was written.
    uncounted: Option<u32>,
}

impl Tries {
    pub(crate) fn new(policy: RetryPolicy) -> Self {
        let (backoff, unwritten) = (Backoff::new(policy), Unwritten::new(policy));
        Self { want: Want::writes(), policy, backoff, attempt: 1, unwritten, uncounted: None }
    }

    /// What follows the attempt that `error` decided, on this server; `commit_written` says that its `COMMIT` was written,
    /// and `stops` that nothing runs it again whatever failed.
    pub(crate) fn follow<T: Runner>(
        &mut self,
        leased: &Leased<T>,
        error: &Error,
        commit_written: bool,
        stops: bool,
    ) -> Follow {
        let Some(end) = end_of(error, false) else {
            return Follow::Fail;
        };
        match sent_again::after(Work::Transaction { commit_written }, end, false) {
            Next::Settle => Follow::Settle,
            _ if stops || error.code() == Some("ROLLBACK_CLEANUP_FAILED") => Follow::Fail,
            next @ (Next::Again | Next::Uncounted) => {
                self.failed_on(leased, end);
                self.again(next == Next::Again)
            }
            Next::OnWritable | Next::Unknown | Next::Fail => Follow::Fail,
        }
    }

    fn failed_on<T: Runner>(&mut self, leased: &Leased<T>, end: End) {
        failed_on(&mut self.want, leased, end);
    }

    /// Whether another attempt is left, which `counts` or not.
    pub(crate) fn again(&mut self, counts: bool) -> Follow {
        self.uncounted = self.unwritten.ended(!counts);
        if counts {
            // One of which nothing was written shares its time with those before it.
            (self.want.time, self.want.sent) = (None, true);
            if self.attempt >= self.policy.max_attempts() {
                return Follow::Fail;
            }
            self.attempt += 1;
        }
        Follow::Again
    }

    /// Waits before the next attempt. The first pause is left out when another server that fits is known.
    pub(crate) async fn pause<T: Runner>(&mut self, hub: &Hub<T>) {
        let (first, pause) = match self.uncounted {
            Some(0) => return,
            Some(nth) => (nth == 1, self.unwritten.backoff.next_delay()),
            None => (self.attempt == 2, self.backoff.next_delay()),
        };
        if !first || !hub.pause(&self.want, 1).is_zero() {
            hub.rest(pause, &self.want).await;
        }
    }
}

/// Has the server of an attempt that ended go last, unless its error says nothing about the server.
fn failed_on<T: Runner>(want: &mut Want, leased: &Leased<T>, end: End) {
    let keeps = matches!(end, End::Answered { class, .. } if sent_again::keeps_its_server(class));
    if let Some(server) = leased.server().filter(|server| !keeps && !want.failed_on.contains(server)) {
        want.failed_on.push(server);
    }
}

/// Has the server that gave no answer go last.
fn asked_last(want: &mut Want, server: Option<ServerKey>) {
    if let Some(server) = server.filter(|server| !want.failed_on.contains(server)) {
        want.failed_on.push(server);
    }
}

/// Says that the position of a write is unknown when a settlement is given up before its end.
pub(crate) struct Settling<'a, T: Runner> {
    hub: &'a Arc<Hub<T>>,
    armed: bool,
}

impl<'a, T: Runner> Settling<'a, T> {
    /// `armed` when there is something to settle.
    pub(crate) fn new(hub: &'a Arc<Hub<T>>, armed: bool) -> Self {
        Self { hub, armed }
    }
}

impl<T: Runner> Drop for Settling<'_, T> {
    fn drop(&mut self) {
        if self.armed {
            self.hub.settled(None, Instant::now());
        }
    }
}

impl<T: Runner> Hub<T> {
    /// The attributes of an operation, at the address given first until the server is chosen.
    pub(crate) fn operation<'a>(
        &'a self,
        name: Option<Cow<'a, str>>,
        batch_size: Option<usize>,
        text: Option<Cow<'a, str>>,
    ) -> Operation<'a> {
        let config = &self.config.config;
        Operation {
            name,
            batch_size,
            namespace: (!config.is_server_level()).then_some(config.database.as_str()),
            server_address: &config.host,
            server_port: config.port,
            text,
        }
    }

    pub(crate) fn record_statement(&self, text: &str) -> Recording {
        Recording::start(self.config.config.telemetry.as_ref(), || {
            self.operation(leading_keyword(text).map(Cow::Borrowed), None, Some(Cow::Borrowed(text)))
        })
    }

    pub(crate) fn record_job(&self, job: &Job<'_>) -> Recording {
        match job {
            Job::Batch(statements, _) => {
                let texts: Vec<&str> = statements.iter().map(Statement::text).collect();
                Recording::start(self.config.config.telemetry.as_ref(), || {
                    let (name, size) = batch_name(&texts);
                    self.operation(name, size, batch_text(&texts))
                })
            }
            _ => self.record_statement(job.statement().map_or("", Statement::text)),
        }
    }

    /// What a job asks of the servers: a query is a declared read by the pool's `reads`, and any other statement only by
    /// its own.
    pub(crate) fn want(&self, job: &Job<'_>) -> Result<Want> {
        let mut want = Want::writes();
        let Some(statement) = job.statement() else {
            return Ok(want);
        };
        let config = &self.config.config;
        let query = matches!(job, Job::Query(_));
        want.after = statement.after()?;
        if !matches!(job, Job::Subscribe(_)) {
            want.reads = statement.reads().or(query.then(|| config.reads())).unwrap_or(Reads::Writable);
        }
        if want.reads != Reads::Writable {
            want.staleness = statement.staleness().or(config.staleness());
        }
        want.until = statement.timeout().and_then(|given| Some((Instant::now().checked_add(given)?, given)));
        Ok(want)
    }

    /// Leases a connection for an operation the client did not refuse: `checked` is its verdict on what the operation
    /// would send, decided before it waits for a lease, so a refused statement is refused as itself even while every
    /// connection is leased or the server is down; either failure ends the operation's record.
    pub(crate) async fn lease_for(
        self: &Arc<Self>,
        want: &mut Want,
        recording: &mut Recording,
        checked: Result<()>,
    ) -> Result<Leased<T>> {
        let leased = match checked {
            Ok(()) => self.lease(want).await,
            Err(refused) => Err(refused),
        };
        match &leased {
            Ok(leased) => recording.reached(leased.address()),
            Err(e) => recording.end(Some(e)),
        }
        leased
    }

    /// Runs a job, and again where the table says, on another server where one fits.
    pub(crate) async fn run(self: &Arc<Self>, job: Job<'_>, checked: Result<()>) -> Result<Done<T>> {
        let (mut attempt, mut unwritten) = (1, Unwritten::new(RetryPolicy::default()));
        let mut recording = self.record_job(&job);
        let mut want = match checked.and_then(|()| self.want(&job)) {
            Ok(want) => want,
            Err(refused) => {
                recording.end(Some(&refused));
                return Err(refused);
            }
        };
        let given = want.until;
        if !self.follows_more() {
            want.in_a_group = want.until.take();
        }
        loop {
            let leased = self.lease_for(&mut want, &mut recording, Ok(())).await?;
            let follows = self.follows();
            let read = self.bounds(&want);
            let report = leased.conn().report();
            let only_reads = report.as_ref().is_some_and(|r| !r.flags.contains(ServerFlags::TAKES_WRITES));
            let time = match (want.until, given) {
                (Some((until, _)), _) => {
                    Some(until.saturating_duration_since(Instant::now()).max(Duration::from_millis(1)))
                }
                (None, given) => given.map(|(_, given)| given),
            };
            let place = leased.server();
            let error = match T::run(leased, &job.prepared(read, time), follows, recording).await {
                Ok(done) => return Ok(done),
                Err(error) => error,
            };
            let work = if want.reads == Reads::Writable { Work::Statement } else { Work::DeclaredRead };
            let end = end_of(&error, only_reads).filter(|_| follows && !matches!(job, Job::Subscribe(_)));
            // What a COMMIT among the statements of a batch saved is not undone with the rest.
            let Some(end) = end.filter(|end| *end == End::NotWritten || !job.commits_itself()) else {
                return Err(error);
            };
            let next = sent_again::after(work, end, false);
            match next {
                Next::Again | Next::Uncounted | Next::OnWritable => {}
                Next::Settle | Next::Unknown | Next::Fail => return Err(error),
            }
            let keeps = matches!(end, End::Answered { class, .. } if sent_again::keeps_its_server(class));
            if let Some(server) = place.filter(|server| !keeps && !want.failed_on.contains(server)) {
                want.failed_on.push(server);
            }
            want.writable_decides |= next == Next::OnWritable;
            let pause = match unwritten.ended(next == Next::Uncounted).unwrap_or(attempt) {
                0 => Duration::ZERO,
                nth => self.pause(&want, nth),
            };
            if next != Next::Uncounted {
                if attempt >= ATTEMPTS {
                    return Err(error);
                }
                (want.time, want.sent) = (None, true);
                attempt += 1;
            }
            if next != Next::OnWritable {
                self.rest(pause, &want).await;
            }
            // A pool that closed meanwhile says so itself.
            recording = self.record_job(&job);
        }
    }

    /// Whether the pool may choose among servers, so that a caller's time covers the choice.
    fn follows_more(&self) -> bool {
        self.follows() || (!self.config.config.is_direct() && self.config.config.addresses().len() > 1)
    }

    /// Asks the server that takes writes what became of the transaction a function committed without an answer, until it
    /// says so or the settling time ends.
    pub(crate) async fn settle(
        self: &Arc<Self>,
        mut settling: Settling<'_, T>,
        transaction: Option<Uuid>,
        begun: Begun,
    ) -> Verdict {
        let deadline = Instant::now() + self.config.settle_timeout;
        let mut backoff = Backoff::new(RetryPolicy::default());
        let Some(transaction) = transaction else {
            return Verdict::Unknown;
        };
        let mut want = Want::writes();
        want.sent = true;
        loop {
            want.time = Some(self.time_until(deadline));
            want.until = Some((deadline, self.config.settle_timeout));
            let Ok(leased) = self.lease(&mut want).await else {
                return Verdict::Unknown;
            };
            let sent_at = Instant::now();
            let age = begun.age();
            if age >= OLDEST {
                return Verdict::Unknown;
            }
            let left = deadline.saturating_duration_since(sent_at);
            let asked = question(transaction, Some(age), Some(left)).with_timeout(left.max(Duration::from_millis(1)));
            let server = leased.server();
            let answered = self.put(leased, &asked).await;
            let (word, position) = match &answered {
                Ok(Some((word, position, _))) => (Asked::Word(word), *position),
                Ok(None) => (Asked::NotAnswered, None),
                Err(error) => match end_of(error, false) {
                    Some(End::Answered { class, .. }) => (Asked::Refused(class), None),
                    Some(_) => (Asked::Lost, None),
                    None => (Asked::NotAnswered, None),
                },
            };
            match sent_again::settled(word) {
                Settled::Return => {
                    settling.armed = false;
                    self.settled(position, sent_at);
                    return Verdict::Committed;
                }
                Settled::Again => {
                    settling.armed = false;
                    return Verdict::NotCommitted;
                }
                Settled::Unknown => return Verdict::Unknown,
                Settled::Ask => {
                    if answered.is_err() {
                        asked_last(&mut want, server);
                    }
                    self.rest(backoff.next_delay(), &want).await;
                    if self.is_closed() || Instant::now() >= deadline {
                        return Verdict::Unknown;
                    }
                }
            }
        }
    }

    /// Puts the question to a server; `None` when it does not answer such questions. The answer is its word, the position
    /// and its reason.
    #[allow(clippy::type_complexity)]
    async fn put(
        &self,
        leased: Leased<T>,
        question: &Statement,
    ) -> Result<Option<(String, Option<i64>, Option<String>)>> {
        let answers = |report: &mnemic_protocol::ServerReport| report.flags.contains(ServerFlags::ANSWERS_OUTCOMES);
        if leased.conn().report().is_some_and(|report| !answers(&report)) {
            leased.release().await;
            return Ok(None);
        }
        let asks = self.asks(&leased);
        let answered = T::ask(leased.conn(), question).await;
        drop(asks);
        leased.release().await;
        let outcome = answered?;
        let Some(row) = outcome.rows().first() else {
            return Err(Error::connection("the answer about a transaction has no row", RequestOutcome::Unknown));
        };
        let position = row.get::<Option<i64>>("Position").ok().flatten();
        let reason = row.get::<Option<String>>("Reason").ok().flatten();
        Ok(Some((row.get("Outcome")?, position, reason)))
    }

    /// The error of a call that could not learn what became of a transaction, `error` being what it failed with last.
    pub(crate) fn unsettled(&self, error: Error, transaction: Option<Uuid>) -> Error {
        if self.is_closed() { error.unsettled_at_close(transaction) } else { error.unsettled(transaction) }
    }

    /// What became of a transaction, asked by the application, which may know how long ago it began. A question changes
    /// nothing, so one whose answer is lost is put again until the settling time ends, and then the outcome is unknown.
    pub(crate) async fn outcome_of(
        self: &Arc<Self>,
        transaction: Uuid,
        age: Option<Duration>,
    ) -> Result<TransactionOutcome> {
        let asked_at = Begun::now();
        let deadline = Instant::now() + self.config.settle_timeout;
        let mut want = Want::writes();
        let mut backoff = Backoff::new(RetryPolicy::default());
        // A pool that was closed before the call says so itself; one that closes meanwhile leaves the outcome unknown.
        let (open, mut asked_before) = (!self.is_closed(), false);
        let (word, position, reason) = loop {
            let mut recording = self.record_statement("SHOW TRANSACTION OUTCOME");
            let leased = match self.lease_for(&mut want, &mut recording, Ok(())).await {
                Ok(leased) => leased,
                Err(error) if asked_before || (open && self.is_closed()) => {
                    return Err(self.unsettled(error, Some(transaction)));
                }
                Err(error) => return Err(error),
            };
            asked_before = true;
            let server = leased.server();
            let age = age.and_then(|age| age.checked_add(asked_at.age())).filter(|age| *age < OLDEST);
            let answered = self.put(leased, &question(transaction, age, None)).await;
            recording.end(answered.as_ref().err());
            let error = match answered {
                Ok(Some(answer)) => break answer,
                Ok(None) => return Ok(TransactionOutcome::Unknown(None)),
                Err(error) => error,
            };
            let asked = match end_of(&error, false) {
                Some(End::Answered { class, .. }) => Asked::Refused(class),
                Some(_) => Asked::Lost,
                None => return Err(error),
            };
            if sent_again::settled(asked) != Settled::Ask {
                return Err(error);
            }
            let pause = backoff.next_delay();
            if Instant::now() + pause >= deadline {
                return Err(self.unsettled(error, Some(transaction)));
            }
            asked_last(&mut want, server);
            self.rest(pause, &want).await;
            want.time = Some(self.time_until(deadline));
        };
        let database = &self.config.config.database;
        Ok(match word.as_str() {
            "committed" => TransactionOutcome::Committed(
                position.and_then(|value| Some(Position { group: self.group()?, value, database: database.clone() })),
            ),
            "not-committed" => TransactionOutcome::NotCommitted,
            "running" => TransactionOutcome::Running,
            _ => TransactionOutcome::Unknown(reason),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The first attempt of which nothing was written is followed by the next at once, and from the second in a row on the
    /// pauses grow, in a transaction function too. An attempt that was written starts anew.
    #[test]
    fn attempts_of_which_nothing_was_written_pause_from_the_second_on() {
        let policy = RetryPolicy::default();
        let mut row = Unwritten::new(policy);
        assert_eq!(row.ended(false), None, "an attempt that was written");
        assert_eq!(row.ended(true), Some(0), "the first in a row");
        assert_eq!(row.ended(true), Some(1), "the second");
        assert_eq!(row.ended(true), Some(2), "the third");
        assert_eq!(row.ended(false), None, "one that was written");
        assert_eq!(row.ended(true), Some(0), "the first of another row");
    }

    /// The first clock may stand still while the machine sleeps, and the second may be set back, so the age is the longer
    /// of the two, and rounded up.
    #[test]
    fn the_age_of_a_transaction_is_never_too_short() {
        let second = Duration::from_secs(1);
        assert_eq!(Begun::longer(second * 2, Some(second * 7)), second * 7);
        assert_eq!(Begun::longer(second * 7, Some(second * 2)), second * 7);
        assert_eq!(Begun::longer(second * 7, None), second * 7);
        let id: Uuid = "0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13".parse().unwrap();
        let text = |age, wait| question(id, age, wait).text().to_owned();
        assert_eq!(
            text(Some(Duration::from_millis(11_001)), Some(second * 30)),
            format!("SHOW TRANSACTION OUTCOME '{id}' OPTION(AGE '12s', WAIT '5000ms')")
        );
        assert_eq!(text(None, None), format!("SHOW TRANSACTION OUTCOME '{id}'"));
    }
}
