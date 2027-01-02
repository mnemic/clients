// SPDX-License-Identifier: Apache-2.0

//! What a statement's answer reports.

use std::collections::BTreeMap;
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use mnemic_protocol::{
    AnnotationValue, MqlOk, Position, ResultEnd, ResultKind, ResultSchema, SessionState, SubscriptionRef, Uuid,
};

use crate::decode::Row;

/// What a statement reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutcomeKind {
    /// It changed this many documents, possibly none.
    Affected(i64),
    /// It is done, with no count.
    Done,
    /// It answered with this many rows.
    Rows(u64),
}

/// The whole answer to a statement: what it reports, what the session holds afterwards, the transaction or
/// subscription it names, and, from [`execute`](crate::Connection::execute), its rows.
#[derive(Clone, Debug)]
pub struct Outcome {
    pub(crate) kind: OutcomeKind,
    pub(crate) session_state: SessionState,
    pub(crate) message: String,
    pub(crate) transaction_id: Option<Uuid>,
    pub(crate) subscription: Option<SubscriptionRef>,
    pub(crate) total_count: Option<i64>,
    pub(crate) completed: bool,
    pub(crate) schema: Option<Arc<ResultSchema>>,
    pub(crate) rows: Vec<Row>,
    pub(crate) position: Option<Position>,
}

impl Outcome {
    pub(crate) fn from_ok(ok: MqlOk, position: Option<Position>) -> Self {
        Self {
            position,
            kind: match ok.result_kind {
                ResultKind::Affected => OutcomeKind::Affected(ok.affected_count),
                ResultKind::Done => OutcomeKind::Done,
            },
            session_state: ok.session_state,
            message: ok.message,
            transaction_id: ok.transaction_id,
            subscription: ok.subscription,
            total_count: None,
            completed: true,
            schema: None,
            rows: Vec::new(),
        }
    }

    pub(crate) fn from_end(
        end: &ResultEnd,
        schema: Arc<ResultSchema>,
        count: u64,
        rows: Vec<Row>,
        position: Option<Position>,
    ) -> Self {
        Self {
            position,
            kind: OutcomeKind::Rows(count),
            session_state: end.session_state,
            message: String::new(),
            transaction_id: None,
            subscription: None,
            total_count: (end.total_count >= 0).then_some(end.total_count),
            completed: end.statement_outcome,
            schema: Some(schema),
            rows,
        }
    }

    /// What the statement reports.
    #[must_use]
    pub fn kind(&self) -> OutcomeKind {
        self.kind
    }

    /// The documents the statement changed, for a statement that counts them.
    #[must_use]
    pub fn affected_count(&self) -> Option<i64> {
        match self.kind {
            OutcomeKind::Affected(n) => Some(n),
            _ => None,
        }
    }

    /// What the session holds once the statement settled.
    #[must_use]
    pub fn session_state(&self) -> SessionState {
        self.session_state
    }

    /// The server's message, for people; empty for an answer with rows.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    /// The transaction `BEGIN TRANSACTION` began or `JOIN TRANSACTION` joined.
    #[must_use]
    pub fn transaction_id(&self) -> Option<Uuid> {
        self.transaction_id
    }

    /// The subscription `SUBSCRIBE` made, by its identifier and kind.
    #[must_use]
    pub fn subscription(&self) -> Option<&SubscriptionRef> {
        self.subscription.as_ref()
    }

    /// The number of rows the statement returns, when the statement asked for it with its total count.
    #[must_use]
    pub fn total_count(&self) -> Option<i64> {
        self.total_count
    }

    /// Whether the rows are the outcome of a statement that ran to completion, such as a write's `RETURNING`,
    /// rather than a query's.
    #[must_use]
    pub fn is_statement_outcome(&self) -> bool {
        self.completed
    }

    /// The schema of the answer's rows, for an answer with rows.
    #[must_use]
    pub fn schema(&self) -> Option<&Arc<ResultSchema>> {
        self.schema.as_ref()
    }

    /// The rows [`execute`](crate::Connection::execute) read; empty for an outcome of a stream of rows.
    #[must_use]
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// The position of the database that covers what this answer shows or wrote, where its server told one: a server of a
    /// server group does. Its text is what another process gives to
    /// [`Statement::with_after`](crate::Statement::with_after) to read the same (`server-groups.md#own-writes`).
    #[must_use]
    pub fn position(&self) -> Option<&Position> {
        self.position.as_ref()
    }

    /// The rows, taken.
    #[must_use]
    pub fn into_rows(self) -> Vec<Row> {
        self.rows
    }
}

/// The answer to a statement, as the handler [`Config::with_statement_answered`](crate::Config::with_statement_answered)
/// takes receives it.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct StatementAnswer {
    /// The statement's text.
    pub mql: String,
    /// Whether the server answered with rows or an acknowledgement, not with an error.
    pub succeeded: bool,
    /// The values the server's plugins set on the answer, by name, a plugin's namespace, a dot and a name; empty when it
    /// carried none.
    pub annotations: BTreeMap<String, AnnotationValue>,
}

/// What receives each statement's answer.
#[derive(Clone)]
pub(crate) struct AnswerHandler(pub(crate) Arc<dyn Fn(&StatementAnswer) + Send + Sync>);

impl AnswerHandler {
    /// Hands the application an answer; what the handler panics with is dropped, since an observer of the answers never
    /// stops one from reaching its caller.
    pub(crate) fn call(&self, answer: &StatementAnswer) {
        let _ = catch_unwind(AssertUnwindSafe(|| (self.0)(answer)));
    }
}

impl fmt::Debug for AnswerHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AnswerHandler")
    }
}
