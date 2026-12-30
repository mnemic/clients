// SPDX-License-Identifier: Apache-2.0

//! Transactions and batches of the blocking API (`requests.md#pipelining-and-transactions`), by the same rules as the
//! async API's.

use std::marker::PhantomData;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mnemic_protocol::{ResultSchema, Uuid};

use super::{Connection, Rows};
use crate::decode::Row;
use crate::error::{BatchError, BatchStep, Error, RequestOutcome, Result};
use crate::outcome::Outcome;
use crate::statement::{Statement, batch_requests};
use crate::telemetry::{Recording, batch_name, batch_text};
use crate::transaction::{
    Attempt, Backoff, FailedRun, Finish, Isolation, ROLLBACK, ROLLBACK_FAILED, Sender, Shared as Record,
    TransactionOptions, held_after, holds_transaction, is_lost, out_of_time, plain, rollback_failed, within,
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
    pub fn begin(&self) -> Result<Transaction<'static>> {
        self.begin_with(Isolation::Default)
    }

    /// Begins a transaction of `isolation`, returning it once the server answered.
    pub fn begin_with(&self, isolation: Isolation) -> Result<Transaction<'static>> {
        self.begin_recorded(isolation, self.inner().record(isolation.begin()), None)
    }

    /// Begins a transaction whose `BEGIN TRANSACTION` is the operation `recording` already records, as a pool's
    /// transaction function's is from before the pool leases it a connection.
    fn begin_recorded(
        &self,
        isolation: Isolation,
        recording: Recording,
        until: Option<(Instant, Duration)>,
    ) -> Result<Transaction<'static>> {
        let first = Statement::new(isolation.begin());
        let begun = self.execute_recorded(&within(&first, until), recording, &Sender::Transaction(None))?;
        Ok(Transaction {
            conn: self.clone(),
            record: Record::default(),
            id: begun.transaction_id(),
            open: true,
            settles: false,
            until,
            lease: PhantomData,
        })
    }

    /// Runs `work` in a transaction and commits it when `work` returns `Ok`, rolling it back when it returns `Err`,
    /// and runs it again by the rules of [`crate::Connection::transaction`].
    pub fn transaction<T, E, F>(&self, options: TransactionOptions, mut work: F) -> Result<T, E>
    where
        F: FnMut(&Transaction<'_>) -> Result<T, E>,
        E: From<Error> + Into<Box<dyn std::error::Error + Send + Sync>> + 'static,
    {
        let mut backoff = Backoff::new(options.retry());
        let (mut attempts, until) = (0, options.until());
        loop {
            attempts += 1;
            match attempt(self, options.isolation(), &mut work, None, (false, until)) {
                Attempt::Done(result) => return result,
                Attempt::Failed(failed) => {
                    if !failed.next().here(self.is_open()) || attempts >= options.retry().max_attempts() {
                        return Err(failed.error);
                    }
                }
            }
            let left = until.map(|(until, _)| until.saturating_duration_since(Instant::now()));
            let pause = backoff.next_delay();
            std::thread::sleep(left.map_or(pause, |left| left.min(pause)));
            if let Some(late) = out_of_time(until, true) {
                return Err(E::from(late));
            }
        }
    }

    /// Runs `statements` as one transaction by the batch recipe, as [`crate::Connection::batch`] does.
    pub fn batch<I>(&self, statements: I) -> Result<Vec<Outcome>>
    where
        I: IntoIterator,
        I::Item: Into<Statement>,
    {
        self.batch_with(statements, Isolation::Default)
    }

    /// [`batch`](Self::batch), in a transaction of `isolation`.
    pub fn batch_with<I>(&self, statements: I, isolation: Isolation) -> Result<Vec<Outcome>>
    where
        I: IntoIterator,
        I::Item: Into<Statement>,
    {
        let statements: Vec<Statement> = statements.into_iter().map(Into::into).collect();
        let texts: Vec<&str> = statements.iter().map(Statement::text).collect();
        let recording = Recording::start(self.inner().telemetry.as_ref(), || {
            let (name, size) = batch_name(&texts);
            self.inner().operation(name, size, batch_text(&texts))
        });
        self.batch_recorded(&statements, isolation, recording)
    }

    pub(crate) fn batch_recorded(
        &self,
        statements: &[Statement],
        isolation: Isolation,
        mut recording: Recording,
    ) -> Result<Vec<Outcome>> {
        let result = self.run_batch(statements, isolation);
        recording.end(result.as_ref().err());
        result
    }

    fn run_batch(&self, statements: &[Statement], isolation: Isolation) -> Result<Vec<Outcome>> {
        let record = Record::default();
        let stop = |step, outcomes, error, rollback| {
            Error::Batch(Box::new(BatchError { step, outcomes, error, rollback, stops: record.stops() }))
        };
        let requests = batch_requests(statements)?;
        if requests.is_empty() {
            return Ok(Vec::new());
        }
        let begun = self
            .execute_unrecorded(&plain(isolation.begin()), &Sender::Transaction(None))
            .map_err(|e| stop(BatchStep::Begin, Vec::new(), e, None))?;
        let mut ids = Vec::with_capacity(requests.len());
        let mut failure = None;
        for (i, (request, statement)) in requests.iter().zip(statements).enumerate() {
            match self.inner().with(|s, now| {
                s.execute(request, statement.timeout(), now, &Sender::Batch(record.clone()))
                    .inspect(|id| record.sent(*id, statement.text()))
            }) {
                Ok(id) => ids.push(id),
                Err(e) => {
                    failure = Some((i, e));
                    break;
                }
            }
        }
        let mut outcomes = Vec::with_capacity(ids.len());
        let mut next = 0;
        while next < ids.len() && failure.is_none() {
            let answered = self.rows_of(ids[next], Recording::none(), None).and_then(Rows::into_outcome);
            match answered {
                Ok(outcome) => outcomes.push(outcome),
                Err(e) => failure = Some((next, e)),
            }
            next += 1;
        }
        if let Some((i, error)) = failure {
            // The statements not answered yet are cancelled, those not written withdrawn, and the transaction rolled
            // back behind them, whose answer arrives once theirs did. A COMMIT among them may have taken effect, so its
            // answer is awaited too: no ROLLBACK is sent where the answers read so far report no transaction.
            let rest = &ids[next.min(ids.len())..];
            let commit = record.last_commit(rest);
            self.inner().with(|s, now| s.give_up(rest, commit, now));
            if let Some(commit) = commit {
                // Its failure is in the record.
                let _ = self.rows_of(commit, Recording::none(), None);
            }
            let rolled_back = rollback(self).err().filter(|rollback| !is_lost(rollback));
            if let Some(lost) = record.lost_commit(&error) {
                return Err(lost.of_batch_commit("a COMMIT among the batch's statements"));
            }
            return Err(stop(BatchStep::Statement(i), outcomes, error, rolled_back));
        }
        // The transaction this COMMIT ends: the batch's own, unless its statements ended that one.
        let held = held_after(&begun, &outcomes);
        match self.execute_unrecorded(&plain("COMMIT"), &Sender::Commit { begun: held, settles: false }) {
            Ok(_) => Ok(outcomes),
            Err(error) => {
                let rolled_back = rollback(self).err().filter(|rollback| !is_lost(rollback));
                match error.of_commit(held) {
                    // A batch's error says that nothing committed, which an unknown outcome does not.
                    unknown @ Error::TransactionOutcomeUnknown(_) => Err(unknown),
                    error if error.outcome() == Some(RequestOutcome::Unknown) => {
                        Err(error.of_batch_commit("the batch's COMMIT"))
                    }
                    error => Err(stop(BatchStep::Commit, outcomes, error, rolled_back)),
                }
            }
        }
    }
}

/// One run of a transaction function: `BEGIN`, `work`, and `COMMIT` or `ROLLBACK`, and how it failed; `settles` when the
/// caller asks what became of a `COMMIT` without an answer, and `until` when the call is over.
pub(crate) fn attempt<T, E, F>(
    conn: &Connection,
    isolation: Isolation,
    work: &mut F,
    begin: Option<Recording>,
    (settles, until): (bool, Option<(Instant, Duration)>),
) -> Attempt<T, E>
where
    F: FnMut(&Transaction<'_>) -> Result<T, E>,
    E: From<Error> + Into<Box<dyn std::error::Error + Send + Sync>> + 'static,
{
    let begin = begin.unwrap_or_else(|| conn.inner().record(isolation.begin()));
    let failed =
        |error, deciding, commit, stops| Attempt::Failed(Box::new(FailedRun { error, deciding, commit, stops }));
    let mut tx = match conn.begin_recorded(isolation, begin, until) {
        Ok(tx) => tx,
        Err(e) => return failed(E::from(e.clone()), e, None, false),
    };
    tx.settles = settles;
    let transaction = tx.id;
    let worked = work(&tx);
    let record = tx.record.clone();
    if record.ended_by_work() {
        // No COMMIT follows what the work ended, and nothing runs again, whatever failed after it.
        return Attempt::Done(worked);
    }
    match worked {
        Ok(value) => match tx.finish() {
            Ok(()) => Attempt::Done(Ok(value)),
            Err(finish) if finish.may_hold_it() => Attempt::Done(Err(E::from(finish.into_error()))),
            Err(finish) => {
                let Finish { failure, committing, .. } = *finish;
                let commit = committing.then_some((value, transaction));
                failed(E::from(failure.clone()), failure, commit, record.stops())
            }
        },
        Err(failure) => {
            if let Err(rollback) = tx.abort()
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

/// Ends a failed transaction with `ROLLBACK`, by the rules of the async API's: sent only while the session holds the
/// transaction and the connection is open, no failure when the session ended before it was written, and when written
/// and then failed, closing the connection and returned.
fn rollback(conn: &Connection) -> Result<()> {
    if !holds_transaction(conn.session_state()) || !conn.is_open() {
        return Ok(());
    }
    let statement = Statement::new(ROLLBACK);
    let mut recording = conn.inner().record(statement.text());
    let Ok(id) = conn.send_recorded(&statement, &mut recording, &Sender::Transaction(None)) else {
        // Never written: the session ended first, or the connection sends nothing more, whose closing ends it.
        conn.abort("the connection could not send the ROLLBACK of a failed transaction");
        return Ok(());
    };
    match conn.rows_of(id, recording, None).and_then(Rows::into_outcome) {
        Err(e) if !conn.inner().lock().failed_unwritten(id) => {
            conn.abort(ROLLBACK_FAILED);
            Err(e)
        }
        _ => Ok(()),
    }
}

impl Transaction<'_> {
    /// The transaction's identifier, as `BEGIN TRANSACTION` named it.
    #[must_use]
    pub fn id(&self) -> Option<Uuid> {
        self.id
    }

    /// Sends a statement of the transaction and returns its whole answer.
    pub fn execute(&self, statement: impl Into<Statement>) -> Result<Outcome> {
        let (id, recording) = self.send(&statement.into())?;
        self.conn.rows_of(id, recording, None).and_then(Rows::into_outcome)
    }

    /// Sends a statement of the transaction and returns its rows as they arrive; the transaction commits only once
    /// they were read to their end.
    pub fn query(&self, statement: impl Into<Statement>) -> Result<TransactionRows<'_>> {
        let (id, recording) = self.send(&statement.into())?;
        let rows = self.conn.rows_of(id, recording, None)?;
        Ok(TransactionRows { rows, id, record: self.record.clone(), settled: false, _tx: PhantomData })
    }

    /// Sends a statement of the transaction, recorded as an operation, whose failure the session settles in the
    /// transaction's record as it reads the answer; a statement the client refuses before sending it is recorded there
    /// by why it was refused.
    fn send(&self, statement: &Statement) -> Result<(u32, Recording)> {
        let mut recording = self.conn.inner().record(statement.text());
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
    pub fn commit(self) -> Result<()> {
        self.finish().map_err(|finish| finish.into_error())
    }

    /// Rolls the transaction back: `ROLLBACK` while the session holds it; a session that ended rolled it back.
    pub fn rollback(mut self) -> Result<()> {
        self.open = false;
        rollback(&self.conn)
    }

    fn finish(mut self) -> std::result::Result<(), Box<Finish>> {
        self.open = false;
        if let Some(failure) = self.record.first_failure() {
            let rollback = rollback(&self.conn).err();
            // The answer of a statement given up on, read before the ROLLBACK's, may have told how it failed.
            let failure = self.record.first_failure().unwrap_or(failure);
            return Err(Box::new(Finish { failure, committing: false, rollback }));
        }
        match self.conn.execute_plain("COMMIT", &Sender::Commit { begun: self.id, settles: self.settles }) {
            Ok(_) => Ok(()),
            // A refused COMMIT ended the transaction; one that never ran left it held and abort-only.
            Err(failure) => {
                let failure = failure.of_commit(self.id);
                let rollback = rollback(&self.conn).err();
                Err(Box::new(Finish { failure, committing: true, rollback }))
            }
        }
    }

    /// Rolls back after the work failed.
    fn abort(mut self) -> Result<()> {
        self.open = false;
        rollback(&self.conn)
    }
}

impl Drop for Transaction<'_> {
    fn drop(&mut self) {
        if self.open && self.conn.is_open() && holds_transaction(self.conn.session_state()) {
            self.conn.execute_detached(ROLLBACK);
        }
    }
}

/// The rows of a transaction's statement. A statement whose rows end in an error, or are dropped before they ran
/// out, keeps the transaction from committing.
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

    /// The answer's outcome, once the rows ran out.
    #[must_use]
    pub fn outcome(&self) -> Option<&Outcome> {
        self.rows.outcome()
    }
}

impl Iterator for TransactionRows<'_> {
    type Item = Result<Row>;

    fn next(&mut self) -> Option<Self::Item> {
        let next = self.rows.next();
        // The session settled a failure of the rows in the transaction's record as it read it.
        if matches!(next, Some(Err(_)) | None) {
            self.settled = true;
        }
        next
    }
}

impl Drop for TransactionRows<'_> {
    fn drop(&mut self) {
        if !self.settled {
            self.record.abandoned(self.id, true);
        }
    }
}
