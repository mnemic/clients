// SPDX-License-Identifier: Apache-2.0

//! Transactions and batches on tokio (`requests.md#pipelining-and-transactions`): a transaction handle whose
//! statements run behind its successful `BEGIN` and whose `COMMIT` follows only their successful answers, a
//! transaction function that runs again as the failure that decides its attempt says
//! (`conventions.md#retrying-transactions`), and batches by the recipe.

use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use futures_core::Stream;
use mnemic_protocol::{ResultSchema, SessionState, Uuid};

use crate::async_conn::{Connection, Rows};
use crate::decode::Row;
use crate::error::{Error, Result};
use crate::outcome::Outcome;
use crate::statement::{Statement, batch_requests};
use crate::telemetry::{Recording, batch_name, batch_text};
use crate::transaction::{
    Attempt, Backoff, FailedRun, Finish, Isolation, Progress, ROLLBACK, ROLLBACK_FAILED, Sender, Shared as Record,
    TransactionOptions, holds_of_batch, holds_transaction, is_lost, not_begun, out_of_time, plain, rollback_failed,
    within,
};

/// A transaction on one connection, begun by [`Connection::begin`] or a lease's `begin`. Its statements are sent
/// only behind its successful `BEGIN TRANSACTION`, and [`commit`](Self::commit) sends `COMMIT` only once every one of
/// them succeeded: after a failed statement, one the caller handled included, it rolls back and returns that failure.
/// Dropping a transaction that was neither committed nor rolled back rolls it back, and so does dropping the future of its
/// `BEGIN`, its [`commit`](Self::commit) or its [`rollback`](Self::rollback) before the answer came, though a `COMMIT` that was
/// sent may have committed by then. A transaction a lease began
/// borrows the lease for `'l`, so the lease cannot be given back while the transaction lives and nothing of it
/// reaches the connection's next holder (`conventions.md#connection-pools`); a connection's owns what it needs, so
/// its `'l` is `'static`.
pub struct Transaction<'l> {
    conn: Connection,
    record: Record,
    id: Option<Uuid>,
    open: bool,
    /// Whether the client asks what became of the commit when its answer is lost.
    settles: bool,
    /// When the call of the transaction function is over that runs it, and the time it was given.
    until: Option<(Instant, Duration)>,
    lease: PhantomData<&'l ()>,
}

impl std::fmt::Debug for Transaction<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Transaction").field("id", &self.id).field("open", &self.open).finish_non_exhaustive()
    }
}

impl Connection {
    /// Begins a transaction of the server's default isolation, returning it once the server answered.
    ///
    /// Tasks that run transactions on one shared connection can lose it when one of them gives up, by dropping the future of
    /// its `begin` or its `commit`, so open a connection or a lease for each unit of work.
    pub async fn begin(&self) -> Result<Transaction<'static>> {
        self.begin_with(Isolation::Default).await
    }

    /// Begins a transaction of `isolation`, returning it once the server answered.
    pub async fn begin_with(&self, isolation: Isolation) -> Result<Transaction<'static>> {
        self.begin_recorded(isolation, self.shared().record(isolation.begin()), None).await
    }

    /// Begins a transaction whose `BEGIN TRANSACTION` is the operation `recording` already records, as a pool's
    /// transaction function's is from before the pool leases it a connection.
    async fn begin_recorded(
        &self,
        isolation: Isolation,
        recording: Recording,
        until: Option<(Instant, Duration)>,
    ) -> Result<Transaction<'static>> {
        let first = Statement::new(isolation.begin());
        let record = Record::default();
        let begun = self.begun(&within(&first, until), recording, &record).await?;
        Ok(Transaction {
            conn: self.clone(),
            record,
            id: begun.transaction_id(),
            open: true,
            settles: false,
            until,
            lease: PhantomData,
        })
    }

    /// Sends a `BEGIN TRANSACTION` and returns its answer. Dropped before it came, it leaves no transaction open.
    async fn begun(&self, begin: &Statement, mut recording: Recording, record: &Record) -> Result<Outcome> {
        let id = self.send_recorded(begin, &mut recording, &Sender::Begin(record.clone()))?;
        let answer = async move { self.rows_of(id, recording, None).await?.into_outcome().await };
        Begin { conn: self, id, answer: Box::pin(answer), done: false }.await
    }

    /// Runs `work` in a transaction and commits it when `work` returns `Ok`, rolling it back when it returns `Err`.
    /// One failure decides whether it runs `work` again, after a random wait: the first failure of a statement the
    /// server received, first in the order the statements were sent however late `work` reads it, even one `work`
    /// caught or never read, the end of the connection under it included, and without one the failure that ended the
    /// attempt, its `BEGIN`'s, the work's own or its `COMMIT`'s. It runs again when that is an error of a retryable
    /// class, `Transient`, `Conflict` or `ResourcePressure`; never after any other failure, a `COMMIT` whose outcome
    /// is unknown, or a `ROLLBACK` answered with an error, which closes the connection. One lost with its connection is
    /// no failure, since the end of the session rolled the transaction back. A connection has no other
    /// connection to run it on, so the end of its connection is reported, as is a retryable error after which the
    /// connection ended; a [`Pool`](crate::Pool)'s runs again on a new lease then. The client reads the work's own
    /// error as an [`Error`] or a boxed error holding one along its sources, a retryable one met on another connection
    /// included, and a refusal of the connection's end it returns as that end; an error of another type, which it
    /// cannot read, is the work's own and runs nothing again.
    ///
    /// Each run is a clone of `work`, so it begins with the values `work` was given. `work` may borrow whatever its caller
    /// does, also in a task of its own (`tokio::spawn`), but it cannot change a variable of its caller: what a run learns is
    /// what it returns.
    ///
    /// Tasks that run transactions on one shared connection can lose it when one of them drops its future, so open a
    /// connection or a lease for each unit of work.
    pub async fn transaction<T, E, F>(&self, options: TransactionOptions, work: F) -> Result<T, E>
    where
        F: AsyncFnOnce(&Transaction<'_>) -> Result<T, E> + Clone,
        E: From<Error> + Into<Box<dyn std::error::Error + Send + Sync>> + 'static,
    {
        let mut backoff = Backoff::new(options.retry());
        let (mut attempts, until) = (0, options.until());
        loop {
            attempts += 1;
            match attempt(self, options.isolation(), work.clone(), None, (false, until)).await {
                Attempt::Done(result) => return result,
                Attempt::Failed(failed) => {
                    if !failed.next().here(self.is_open()) || attempts >= options.retry().max_attempts() {
                        return Err(failed.error);
                    }
                }
            }
            let left = until.map(|(until, _)| until.saturating_duration_since(Instant::now()));
            let pause = backoff.next_delay();
            tokio::time::sleep(left.map_or(pause, |left| left.min(pause))).await;
            if let Some(late) = out_of_time(until, true) {
                return Err(E::from(late));
            }
        }
    }

    /// Runs `statements` as one transaction in about three round trips, by the batch recipe: `BEGIN TRANSACTION`
    /// and its answer, every statement sent at once within the pending window, and `COMMIT` once every one of them
    /// succeeded. Every statement is checked before anything is sent, and an empty batch sends nothing.
    ///
    /// The statements may end the transaction with a `COMMIT` or a `ROLLBACK` of their own and begin another. Such a statement
    /// is sent once every one before it succeeded, and nothing behind it before it did. Outside a transaction the statements go
    /// one at a time, each once the one before succeeded, and each commits by itself. When the statements ended their last
    /// transaction themselves, no `COMMIT` follows them, and the batch is a success.
    ///
    /// Dropping the future, at any moment, stops the batch and rolls its open transaction back, and nothing tells what its
    /// statements had saved by then, such as by a `COMMIT` of their own. It closes a connection on which
    /// another task may have begun a transaction meanwhile, so open a connection or a lease for each unit of work.
    pub async fn batch<I>(&self, statements: I) -> Result<Vec<Outcome>>
    where
        I: IntoIterator,
        I::Item: Into<Statement>,
    {
        self.batch_with(statements, Isolation::Default).await
    }

    /// [`batch`](Self::batch), in a transaction of `isolation`. The first failure stops the batch: the statements
    /// still unanswered are cancelled, the transaction is rolled back, and the failure is an
    /// [`Error::Batch`](crate::Error::Batch) that names where it stopped and holds the outcomes before it. A batch
    /// does not run again on its own.
    pub async fn batch_with<I>(&self, statements: I, isolation: Isolation) -> Result<Vec<Outcome>>
    where
        I: IntoIterator,
        I::Item: Into<Statement>,
    {
        let statements: Vec<Statement> = statements.into_iter().map(Into::into).collect();
        let recording = self.record_batch(&statements);
        self.batch_recorded(&statements, isolation, recording).await
    }

    pub(crate) fn record_batch(&self, statements: &[Statement]) -> Recording {
        let texts: Vec<&str> = statements.iter().map(Statement::text).collect();
        Recording::start(self.shared().telemetry(), || {
            let (name, size) = batch_name(&texts);
            self.shared().operation(name, size, batch_text(&texts))
        })
    }

    pub(crate) async fn batch_recorded(
        &self,
        statements: &[Statement],
        isolation: Isolation,
        mut recording: Recording,
    ) -> Result<Vec<Outcome>> {
        let result = self.run_batch(statements, isolation).await;
        recording.end(result.as_ref().err());
        result
    }

    async fn run_batch(&self, statements: &[Statement], isolation: Isolation) -> Result<Vec<Outcome>> {
        let record = Record::default();
        let requests = batch_requests(statements)?;
        if requests.is_empty() {
            return Ok(Vec::new());
        }
        let begun = self
            .begun(&Statement::new(isolation.begin()), Recording::none(), &record)
            .await
            .map_err(|e| not_begun(e, record.stops()))?;
        let mut progress = Progress::new(&begun, statements);
        let mut guard = BatchGuard {
            conn: self.clone(),
            record: record.clone(),
            ids: Vec::with_capacity(requests.len()),
            next: 0,
            open: true,
        };
        let mut failure = None;
        while failure.is_none()
            && let Some(piece) = progress.piece()
        {
            for at in piece {
                match self.shared().with(|s, now| {
                    s.execute(&requests[at], statements[at].timeout(), now, &Sender::Batch(record.clone()))
                        .inspect(|id| record.sent(*id, statements[at].text()))
                }) {
                    Ok(id) => guard.ids.push(id),
                    Err(e) => {
                        failure = Some(e);
                        break;
                    }
                }
            }
            while guard.next < guard.ids.len() {
                let id = guard.ids[guard.next];
                guard.next += 1;
                let answer = async { self.rows_of(id, Recording::none(), None).await?.into_outcome().await };
                let answered = if progress.begins_anew() {
                    // Dropped on the way, only what this one may have begun is the batch's to take back.
                    Begin { conn: self, id, answer: Box::pin(answer), done: false }.await
                } else {
                    answer.await
                };
                match answered {
                    Ok(outcome) => {
                        progress.answered(outcome);
                        guard.open = progress.is_open();
                    }
                    Err(e) => {
                        failure = Some(e);
                        break;
                    }
                }
            }
        }
        if let Some(error) = failure {
            let rolled_back = guard.stop(&error).await;
            return Err(progress.stopped(error, rolled_back, record.stops()));
        }
        if !progress.is_open() {
            return Ok(progress.into_outcomes());
        }
        let commit = Sender::Commit { begun: progress.held(), settles: false };
        match self.execute_unrecorded(&plain("COMMIT"), &commit).await {
            Ok(_) => {
                guard.open = false;
                Ok(progress.into_outcomes())
            }
            Err(error) => {
                let rolled_back = guard.stop(&error).await;
                Err(progress.uncommitted(error, rolled_back, record.stops()))
            }
        }
    }
}

/// One run of a transaction function: `BEGIN`, `work`, and `COMMIT` or `ROLLBACK`, and how it failed; `settles` when the
/// caller asks what became of a `COMMIT` without an answer, and `until` when the call is over.
pub(crate) async fn attempt<T, E, F>(
    conn: &Connection,
    isolation: Isolation,
    work: F,
    begin: Option<Recording>,
    (settles, until): (bool, Option<(Instant, Duration)>),
) -> Attempt<T, E>
where
    F: AsyncFnOnce(&Transaction<'_>) -> Result<T, E> + Clone,
    E: From<Error> + Into<Box<dyn std::error::Error + Send + Sync>> + 'static,
{
    let begin = begin.unwrap_or_else(|| conn.shared().record(isolation.begin()));
    let failed =
        |error, deciding, commit, stops| Attempt::Failed(Box::new(FailedRun { error, deciding, commit, stops }));
    let mut tx = match conn.begin_recorded(isolation, begin, until).await {
        Ok(tx) => tx,
        Err(e) => return failed(E::from(e.clone()), e, None, false),
    };
    tx.settles = settles;
    let transaction = tx.id;
    let worked = work(&tx).await;
    let record = tx.record.clone();
    if record.ended_by_work() {
        // No COMMIT follows what the work ended, and nothing runs again, whatever failed after it.
        return Attempt::Done(worked);
    }
    match worked {
        Ok(value) => match tx.finish().await {
            Ok(()) => Attempt::Done(Ok(value)),
            Err(finish) if finish.may_hold_it() => Attempt::Done(Err(E::from(finish.into_error()))),
            Err(finish) => {
                let Finish { failure, committing, .. } = *finish;
                let commit = committing.then_some((value, transaction));
                failed(E::from(failure.clone()), failure, commit, record.stops())
            }
        },
        Err(failure) => {
            if let Err(rollback) = tx.abort().await
                && !is_lost(&rollback)
            {
                return Attempt::Done(Err(rollback_failed(failure, rollback)));
            }
            match record.deciding(&failure) {
                Some(deciding) => failed(failure, deciding, None, record.stops()),
                None => Attempt::Done(Err(failure)),
            }
        }
    }
}

/// Ends a failed transaction with `ROLLBACK`, sent only while the session holds it, as the last answer's session
/// state reports, and the connection is open: a refused `COMMIT` already ended it, and a session that ended rolled
/// it back. A `ROLLBACK` the session ended before it was written is no failure; one written that then failed, by an
/// error, the end of the connection or a `SessionTerminated`, closes the connection, whose end rolls the transaction
/// back, and is returned (`conventions.md#retrying-transactions`). `answered` is the failure of the transaction's own `COMMIT`
/// or of a batch's statement, whose answer tells what it left, whatever another call began since. Where the session may hold
/// another call's transaction, the connection closes, and no `ROLLBACK` goes out
/// ([`Session::take_back`](crate::session::Session::take_back)).
async fn rollback(
    conn: &Connection,
    record: &Record,
    holds: fn(SessionState) -> bool,
    answered: Option<&Error>,
) -> Result<()> {
    let state = answered.and_then(Error::server_error).and_then(mnemic_protocol::ServerError::session_state);
    if !holds(state.unwrap_or_else(|| conn.session_state())) || !conn.is_open() {
        return Ok(());
    }
    if conn.shared().lock().is_shared(record) {
        conn.shared().with(|s, now| s.take_back(record, now));
        return Ok(());
    }
    let statement = Statement::new(ROLLBACK);
    let mut recording = conn.shared().record(statement.text());
    let Ok(id) = conn.send_recorded(&statement, &mut recording, &Sender::Transaction(None)) else {
        // Never written: the session ended first, or the connection sends nothing more, whose closing ends it.
        conn.abort("the connection could not send the ROLLBACK of a failed transaction");
        return Ok(());
    };
    let rolled = match conn.rows_of(id, recording, None).await {
        Ok(rows) => rows.into_outcome().await.map(drop),
        Err(e) => Err(e),
    };
    match rolled {
        Err(e) if !conn.shared().lock().failed_unwritten(id) => {
            conn.abort(ROLLBACK_FAILED);
            Err(e)
        }
        _ => Ok(()),
    }
}

/// A `BEGIN TRANSACTION` awaited. Dropped before its answer came, it is given up on with the `ROLLBACK` that takes back what it
/// may have begun, before the answer it holds drops, which would cancel it alone.
struct Begin<'a, F> {
    conn: &'a Connection,
    id: u32,
    answer: Pin<Box<F>>,
    done: bool,
}

impl<F: Future<Output = Result<Outcome>>> Future for Begin<'_, F> {
    type Output = Result<Outcome>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let polled = self.answer.as_mut().poll(cx);
        self.done = polled.is_ready();
        polled
    }
}

impl<F> Drop for Begin<'_, F> {
    fn drop(&mut self) {
        if !self.done {
            self.conn.shared().with(|s, now| s.abandon_begin(self.id, now));
        }
    }
}

/// A statement of a transaction awaited (`conventions.md#retrying-transactions`): the session settles its failure in
/// the transaction's record as it reads the answer, and dropped before its answer ended, it is abandoned, which keeps
/// the transaction from committing only when its request had been written; that is read before the future it holds
/// drops, withdrawing a request not written yet.
struct Watched<'a, F> {
    conn: &'a Connection,
    record: &'a Record,
    id: u32,
    future: Pin<Box<F>>,
    done: bool,
}

impl<'a, F> Watched<'a, F> {
    fn new(tx: &'a Transaction<'_>, id: u32, future: F) -> Self {
        Self { conn: &tx.conn, record: &tx.record, id, future: Box::pin(future), done: false }
    }
}

impl<T, F: Future<Output = Result<T>>> Future for Watched<'_, F> {
    type Output = Result<T>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let polled = self.future.as_mut().poll(cx);
        if polled.is_ready() {
            self.done = true;
        }
        polled
    }
}

impl<F> Drop for Watched<'_, F> {
    fn drop(&mut self) {
        if !self.done {
            let written = {
                let session = self.conn.shared().lock();
                !session.is_queued(self.id) && !session.failed_unwritten(self.id)
            };
            self.record.abandoned(self.id, written);
        }
    }
}

impl Transaction<'_> {
    /// The transaction's identifier, as `BEGIN TRANSACTION` named it.
    #[must_use]
    pub fn id(&self) -> Option<Uuid> {
        self.id
    }

    /// Sends a statement of the transaction and returns its whole answer.
    pub async fn execute(&self, statement: impl Into<Statement>) -> Result<Outcome> {
        let (id, recording) = self.send(&statement.into())?;
        Watched::new(self, id, async move { self.conn.rows_of(id, recording, None).await?.into_outcome().await }).await
    }

    /// Sends a statement of the transaction and returns its rows as they stream; the transaction commits only once
    /// they were read to their end.
    pub async fn query(&self, statement: impl Into<Statement>) -> Result<TransactionRows<'_>> {
        let (id, recording) = self.send(&statement.into())?;
        let rows = Watched::new(self, id, self.conn.rows_of(id, recording, None)).await?;
        Ok(TransactionRows { rows, id, record: self.record.clone(), settled: false, _tx: PhantomData })
    }

    /// Sends a statement of the transaction, recorded as an operation, whose failure the session settles in the
    /// transaction's record as it reads the answer; a statement the client refuses before sending it is recorded there
    /// by why it was refused.
    fn send(&self, statement: &Statement) -> Result<(u32, Recording)> {
        let mut recording = self.conn.shared().record(statement.text());
        let statement = &*within(statement, self.until);
        match self.conn.send_recorded(statement, &mut recording, &Sender::Transaction(Some(self.record.clone()))) {
            Ok(id) => {
                self.record.sent(id, statement.text());
                Ok((id, recording))
            }
            Err(e) => {
                self.record.refused(&e);
                Err(e)
            }
        }
    }

    /// Commits the transaction: `COMMIT` once every statement succeeded, or, after a failed statement, `ROLLBACK`
    /// and that statement's failure.
    ///
    /// Dropping the future rolls back what the session then may still hold, and closes a connection on which another task may
    /// have begun a transaction meanwhile, so open a connection or a lease for each unit of work.
    pub async fn commit(self) -> Result<()> {
        self.finish().await.map_err(|finish| finish.into_error())
    }

    /// Rolls the transaction back: `ROLLBACK` while the session holds it; a session that ended rolled it back. A
    /// `ROLLBACK` lost with its connection is reported here.
    pub async fn rollback(self) -> Result<()> {
        self.abort().await
    }

    async fn finish(mut self) -> std::result::Result<(), Box<Finish>> {
        let finished = self.end().await;
        self.open = false;
        finished
    }

    /// Commits, or rolls back after a failed statement. The handle stays open until this is over, so that dropping it on the way,
    /// which cancels the `COMMIT` or the `ROLLBACK` it waits for, rolls back what the session then may still hold.
    async fn end(&self) -> std::result::Result<(), Box<Finish>> {
        if let Some(failure) = self.record.first_failure() {
            let rollback = rollback(&self.conn, &self.record, holds_transaction, None).await.err();
            // The answer of a statement given up on, read before the ROLLBACK's, may have told how it failed.
            let failure = self.record.first_failure().unwrap_or(failure);
            return Err(Box::new(Finish { failure, committing: false, rollback }));
        }
        // Another transaction than the one it was made for, when a statement ended that one and a second began this.
        let held = self.record.held(self.id);
        match self.conn.execute_plain("COMMIT", &Sender::Commit { begun: held, settles: self.settles }).await {
            Ok(_) => Ok(()),
            // A refused COMMIT ended the transaction; one that never ran left it held and abort-only.
            Err(failure) => {
                let rollback = rollback(&self.conn, &self.record, holds_transaction, Some(&failure)).await.err();
                let failure = failure.of_commit(held);
                Err(Box::new(Finish { failure, committing: true, rollback }))
            }
        }
    }

    /// Rolls back, as after the work failed.
    async fn abort(mut self) -> Result<()> {
        let rolled_back = rollback(&self.conn, &self.record, holds_transaction, None).await;
        self.open = false;
        rolled_back
    }
}

impl Drop for Transaction<'_> {
    fn drop(&mut self) {
        if self.open && self.conn.is_open() && holds_transaction(self.conn.session_state()) {
            self.conn.shared().with(|s, now| s.take_back(&self.record, now));
        }
    }
}

/// The rows of a transaction's statement. A statement whose rows end in an error, or are dropped before they
/// ran out, keeps the transaction from committing.
pub struct TransactionRows<'tx> {
    rows: Rows,
    id: u32,
    record: Record,
    settled: bool,
    _tx: PhantomData<&'tx ()>,
}

impl std::fmt::Debug for TransactionRows<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.rows.fmt(f)
    }
}

impl TransactionRows<'_> {
    /// The schema the rows are laid out by.
    #[must_use]
    pub fn schema(&self) -> Option<&Arc<ResultSchema>> {
        self.rows.schema()
    }

    /// The next row, `None` once the answer ended.
    pub async fn next(&mut self) -> Option<Result<Row>> {
        std::future::poll_fn(|cx| Pin::new(&mut *self).poll_next(cx)).await
    }

    /// Every row left, read until the answer ends.
    pub async fn collect(mut self) -> Result<Vec<Row>> {
        let mut rows = Vec::new();
        while let Some(row) = self.next().await {
            rows.push(row?);
        }
        Ok(rows)
    }

    /// The answer's outcome, once the rows ran out.
    #[must_use]
    pub fn outcome(&self) -> Option<&Outcome> {
        self.rows.outcome()
    }
}

impl Stream for TransactionRows<'_> {
    type Item = Result<Row>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        let polled = Pin::new(&mut this.rows).poll_next(cx);
        // The session settled a failure of the rows in the transaction's record as it read it.
        if matches!(polled, Poll::Ready(Some(Err(_)) | None)) {
            this.settled = true;
        }
        polled
    }
}

impl Drop for TransactionRows<'_> {
    fn drop(&mut self) {
        if !self.settled {
            self.record.abandoned(self.id, true);
        }
    }
}

/// The statements of a batch still in flight; dropping the batch's future cancels them and rolls back what it has open.
struct BatchGuard {
    conn: Connection,
    record: Record,
    ids: Vec<u32>,
    next: usize,
    /// Whether something of the batch may be open; behind a `COMMIT` of its own what the session holds is another call's.
    open: bool,
}

impl BatchGuard {
    /// Stops the batch at its first failure: the statements not answered yet are cancelled, those not written
    /// withdrawn, and the transaction rolled back behind them, whose answer arrives once theirs did.
    /// Returns the error the `ROLLBACK` was answered with. `answered` is the failure it stopped with.
    async fn stop(&mut self, answered: &Error) -> Option<Error> {
        self.abandon();
        if !self.open {
            return None;
        }
        let rolled_back = rollback(&self.conn, &self.record, holds_of_batch, Some(answered))
            .await
            .err()
            .filter(|rollback| !is_lost(rollback));
        // Open until then: dropped on the way, the batch cancels this ROLLBACK, and another has to follow it.
        self.open = false;
        rolled_back
    }

    fn abandon(&mut self) {
        let rest: Vec<u32> = self.ids.drain(self.next.min(self.ids.len())..).collect();
        self.conn.shared().with(|s, now| {
            for id in rest {
                s.abandon(id, now);
            }
        });
    }
}

impl Drop for BatchGuard {
    fn drop(&mut self) {
        if self.open {
            self.abandon();
            if self.conn.is_open() {
                self.conn.shared().with(|s, now| s.take_back(&self.record, now));
            }
        }
    }
}
