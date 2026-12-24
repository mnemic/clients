// SPDX-License-Identifier: Apache-2.0

//! Transactions and batches on tokio (`requests.md#pipelining-and-transactions`): a transaction handle whose
//! statements run behind its successful `BEGIN` and whose `COMMIT` follows only their successful answers, a
//! transaction function that runs again as the failure that decides its attempt says
//! (`conventions.md#retrying-transactions`), and batches by the recipe.

use std::borrow::Cow;
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use futures_core::Stream;
use mnemic_protocol::{ResultSchema, Uuid};

use crate::async_conn::{Connection, Rows};
use crate::decode::Row;
use crate::error::{BatchError, BatchStep, Error, RequestOutcome, Result, RollbackFailed};
use crate::outcome::Outcome;
use crate::statement::{Statement, batch_requests};
use crate::telemetry::{Recording, batch_name, batch_text};
use crate::transaction::{
    Backoff, Isolation, Next, ROLLBACK, ROLLBACK_FAILED, Sender, Shared as Record, TransactionOptions, after_failure,
    holds_transaction, plain, rollback_failed,
};

/// A transaction on one connection, begun by [`Connection::begin`] or a lease's `begin`. Its statements are sent
/// only behind its successful `BEGIN TRANSACTION`, and [`commit`](Self::commit) sends `COMMIT` only once every one of
/// them succeeded: after a failed statement, one the caller handled included, it rolls back and returns that failure.
/// Dropping a transaction that was neither committed nor rolled back rolls it back. A transaction a lease began
/// borrows the lease for `'l`, so the lease cannot be given back while the transaction lives and nothing of it
/// reaches the connection's next holder (`conventions.md#connection-pools`); a connection's owns what it needs, so
/// its `'l` is `'static`.
pub struct Transaction<'l> {
    conn: Connection,
    record: Record,
    id: Option<Uuid>,
    open: bool,
    lease: PhantomData<&'l ()>,
}

impl std::fmt::Debug for Transaction<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Transaction").field("id", &self.id).field("open", &self.open).finish_non_exhaustive()
    }
}

impl Connection {
    /// Begins a transaction of the server's default isolation, returning it once the server answered.
    pub async fn begin(&self) -> Result<Transaction<'static>> {
        self.begin_with(Isolation::Default).await
    }

    /// Begins a transaction of `isolation`, returning it once the server answered.
    pub async fn begin_with(&self, isolation: Isolation) -> Result<Transaction<'static>> {
        self.begin_recorded(isolation, self.shared().record(isolation.begin())).await
    }

    /// Begins a transaction whose `BEGIN TRANSACTION` is the operation `recording` already records, as a pool's
    /// transaction function's is from before the pool leases it a connection.
    async fn begin_recorded(&self, isolation: Isolation, recording: Recording) -> Result<Transaction<'static>> {
        let begun =
            self.execute_recorded(&Statement::new(isolation.begin()), recording, &Sender::Transaction(None)).await?;
        Ok(Transaction {
            conn: self.clone(),
            record: Record::default(),
            id: begun.transaction_id(),
            open: true,
            lease: PhantomData,
        })
    }

    /// Runs `work` in a transaction and commits it when `work` returns `Ok`, rolling it back when it returns `Err`.
    /// One failure decides whether it runs `work` again, after a random wait: the first failure of a statement the
    /// server received, first in the order the statements were sent however late `work` reads it, even one `work`
    /// caught or never read, the end of the connection under it included, and without one the failure that ended the
    /// attempt, its `BEGIN`'s, the work's own or its `COMMIT`'s. It runs again when that is an error of a retryable
    /// class, `Transient`, `Conflict` or `ResourcePressure`; never after any other failure, a `COMMIT` whose outcome
    /// is unknown, or a written `ROLLBACK` that failed, which closes the connection. A connection has no other
    /// connection to run it on, so the end of its connection is reported, as is a retryable error after which the
    /// connection ended; a [`Pool`](crate::Pool)'s runs again on a new lease then. The client reads the work's own
    /// error as an [`Error`] or a boxed error holding one along its sources, a retryable one met on another connection
    /// included, and a refusal of the connection's end it returns as that end; an error of another type, which it
    /// cannot read, is the work's own and runs nothing again.
    pub async fn transaction<T, E, F>(&self, options: TransactionOptions, mut work: F) -> Result<T, E>
    where
        F: AsyncFnMut(&Transaction<'_>) -> Result<T, E>,
        E: From<Error> + Into<Box<dyn std::error::Error + Send + Sync>> + 'static,
    {
        let mut backoff = Backoff::new(options.retry());
        let mut attempts = 0;
        loop {
            attempts += 1;
            match attempt(self, options.isolation(), &mut work, None).await {
                Attempt::Done(result) => return result,
                Attempt::Again(failure, next) => {
                    if !next.here(self.is_open()) || attempts >= options.retry().max_attempts() {
                        return Err(failure);
                    }
                }
            }
            tokio::time::sleep(backoff.next_delay()).await;
        }
    }

    /// Runs `statements` as one transaction in about three round trips, by the batch recipe: `BEGIN TRANSACTION`
    /// and its answer, every statement sent at once within the pending window, and `COMMIT` once every one of them
    /// succeeded. Every statement is checked before anything is sent, and an empty batch sends nothing.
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
        let stop = |step, outcomes, error| Error::Batch(Box::new(BatchError { step, outcomes, error }));
        let requests = batch_requests(statements)?;
        if requests.is_empty() {
            return Ok(Vec::new());
        }
        let begun = self
            .execute_unrecorded(&plain(isolation.begin()), &Sender::Transaction(None))
            .await
            .map_err(|e| stop(BatchStep::Begin, Vec::new(), e))?;
        let mut guard = BatchGuard { conn: self.clone(), ids: Vec::new(), next: 0, open: true };
        let mut failure = None;
        for (i, (request, statement)) in requests.iter().zip(statements).enumerate() {
            match self.shared().with(|s, now| s.execute(request, statement.timeout(), now, &Sender::Transaction(None)))
            {
                Ok(id) => guard.ids.push(id),
                Err(e) => {
                    failure = Some((i, e));
                    break;
                }
            }
        }
        let mut outcomes = Vec::with_capacity(guard.ids.len());
        while guard.next < guard.ids.len() && failure.is_none() {
            let id = guard.ids[guard.next];
            guard.next += 1;
            match self.rows_of(id, Recording::none(), None).await {
                Ok(rows) => match rows.into_outcome().await {
                    Ok(outcome) => outcomes.push(outcome),
                    Err(e) => failure = Some((guard.next - 1, e)),
                },
                Err(e) => failure = Some((guard.next - 1, e)),
            }
        }
        if let Some((i, error)) = failure {
            guard.stop().await;
            return Err(stop(BatchStep::Statement(i), outcomes, error));
        }
        let committed = self.execute_unrecorded(&plain("COMMIT"), &Sender::Commit(begun.transaction_id())).await;
        guard.open = false;
        match committed {
            Ok(_) => Ok(outcomes),
            Err(error) => {
                rollback(self).await.ok();
                match error.of_commit(begun.transaction_id()) {
                    // A batch's error says that nothing committed, which an unknown outcome does not.
                    unknown @ Error::TransactionOutcomeUnknown(_) => Err(unknown),
                    error if error.outcome() == Some(RequestOutcome::Unknown) => Err(error.of_batch_commit()),
                    error => Err(stop(BatchStep::Commit, outcomes, error)),
                }
            }
        }
    }
}

/// Whether a failed attempt ends the call or runs again.
pub(crate) enum Attempt<T, E> {
    Done(Result<T, E>),
    Again(E, Next),
}

/// One run of a transaction function: `BEGIN`, `work`, and `COMMIT` or `ROLLBACK`, with what its deciding failure
/// says follows.
pub(crate) async fn attempt<T, E, F>(
    conn: &Connection,
    isolation: Isolation,
    work: &mut F,
    begin: Option<Recording>,
) -> Attempt<T, E>
where
    F: AsyncFnMut(&Transaction<'_>) -> Result<T, E>,
    E: From<Error> + Into<Box<dyn std::error::Error + Send + Sync>> + 'static,
{
    let begin = begin.unwrap_or_else(|| conn.shared().record(isolation.begin()));
    let tx = match conn.begin_recorded(isolation, begin).await {
        Ok(tx) => tx,
        Err(e) => {
            let next = after_failure(&e, false, false);
            return Attempt::Again(E::from(e), next);
        }
    };
    let worked = work(&tx).await;
    let record = tx.record.clone();
    if record.ended_by_work() {
        // No COMMIT follows what the work ended, and nothing runs again, whatever failed after it.
        return Attempt::Done(worked);
    }
    match worked {
        Ok(value) => match tx.finish().await {
            Ok(()) => Attempt::Done(Ok(value)),
            Err(Finish::RolledBack(failure)) => {
                let next = after_failure(&failure, false, record.stops());
                Attempt::Again(E::from(failure), next)
            }
            Err(Finish::Commit(failure)) => {
                let written = failure.outcome() == Some(RequestOutcome::Unknown);
                let next = after_failure(&failure, written, record.stops());
                Attempt::Again(E::from(failure), next)
            }
            Err(Finish::RollbackFailed(error)) => Attempt::Done(Err(E::from(error))),
        },
        Err(failure) => {
            if let Err(rollback) = tx.abort().await {
                return Attempt::Done(Err(rollback_failed(failure, rollback)));
            }
            match record.deciding(&failure) {
                Some(deciding) => {
                    let next = after_failure(&deciding, false, record.stops());
                    Attempt::Again(failure, next)
                }
                None => Attempt::Done(Err(failure)),
            }
        }
    }
}

/// How a transaction's end failed.
enum Finish {
    /// A statement had failed, so it rolled back instead of committing.
    RolledBack(Error),
    /// The `COMMIT` failed.
    Commit(Error),
    /// The `ROLLBACK` after a failed statement failed too.
    RollbackFailed(Error),
}

/// Ends a failed transaction with `ROLLBACK`, sent only while the session holds it, as the last answer's session
/// state reports, and the connection is open: a refused `COMMIT` already ended it, and a session that ended rolled
/// it back. A `ROLLBACK` the session ended before it was written is no failure; one written that then failed, by an
/// error, the end of the connection or a `SessionTerminated`, closes the connection, whose end rolls the transaction
/// back, and is returned (`conventions.md#retrying-transactions`).
async fn rollback(conn: &Connection) -> Result<()> {
    if !holds_transaction(conn.session_state()) || !conn.is_open() {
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
    pub async fn commit(self) -> Result<()> {
        self.finish().await.map_err(|failure| match failure {
            Finish::RolledBack(e) | Finish::Commit(e) | Finish::RollbackFailed(e) => e,
        })
    }

    /// Rolls the transaction back: `ROLLBACK` while the session holds it; a session that ended rolled it back.
    pub async fn rollback(mut self) -> Result<()> {
        self.open = false;
        rollback(&self.conn).await
    }

    async fn finish(mut self) -> std::result::Result<(), Finish> {
        self.open = false;
        let failed = |failure: Error, rollback| {
            Finish::RollbackFailed(Error::RollbackFailed(Box::new(RollbackFailed {
                failure: Arc::new(failure),
                rollback,
            })))
        };
        if let Some(failure) = self.record.first_failure() {
            return match rollback(&self.conn).await {
                // The answer of a statement given up on, read before the ROLLBACK's, may have told how it failed.
                Ok(()) => Err(Finish::RolledBack(self.record.first_failure().unwrap_or(failure))),
                Err(rollback) => Err(failed(failure, rollback)),
            };
        }
        match self.conn.execute_plain("COMMIT", &Sender::Commit(self.id)).await {
            Ok(_) => Ok(()),
            // A refused COMMIT ended the transaction; one that never ran left it held and abort-only.
            Err(failure) => {
                let failure = failure.of_commit(self.id);
                match rollback(&self.conn).await {
                    Ok(()) => Err(Finish::Commit(failure)),
                    Err(rollback) => Err(failed(failure, rollback)),
                }
            }
        }
    }

    /// Rolls back after the work failed.
    async fn abort(mut self) -> Result<()> {
        self.open = false;
        rollback(&self.conn).await
    }
}

impl Drop for Transaction<'_> {
    fn drop(&mut self) {
        if self.open && self.conn.is_open() && holds_transaction(self.conn.session_state()) {
            self.conn.execute_detached(ROLLBACK);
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

/// The statements of a batch still in flight; dropping the batch's future cancels them and rolls back.
struct BatchGuard {
    conn: Connection,
    ids: Vec<u32>,
    next: usize,
    open: bool,
}

impl BatchGuard {
    /// Stops the batch at its first failure: the statements not answered yet are cancelled, those not written
    /// withdrawn, and the transaction rolled back behind them, whose answer arrives once theirs did.
    async fn stop(&mut self) {
        self.abandon();
        self.open = false;
        rollback(&self.conn).await.ok();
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
                self.conn.execute_detached(ROLLBACK);
            }
        }
    }
}

/// The name of a batch's operation and its text, which a pool's batch records before it has a connection.
pub(crate) fn batch_operation(statements: &[Statement]) -> (Option<Cow<'_, str>>, Option<usize>, Option<Cow<'_, str>>) {
    let texts: Vec<&str> = statements.iter().map(Statement::text).collect();
    let (name, size) = batch_name(&texts);
    let name = name.map(|n| Cow::Owned(n.into_owned()));
    let text = batch_text(&texts).map(|t| Cow::Owned(t.into_owned()));
    (name, size, text)
}
