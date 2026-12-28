// SPDX-License-Identifier: Apache-2.0

//! What happens to work whose attempt ended without a result (`server-groups.md#what-is-sent-again`), and what a
//! transaction function does with the answer to its question about a lost `COMMIT`. Every combination has one answer
//! here, the one the conformance kit's tables give.

use mnemic_protocol::ErrorClass;

/// What an attempt carried.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Work {
    /// A statement that is not a declared read, or a batch.
    Statement,
    /// A query that may go to a server that only reads.
    DeclaredRead,
    /// A transaction function, and whether its `COMMIT` was written.
    Transaction { commit_written: bool },
    /// What runs on a lease, in a transaction begun by hand or on a single connection. Nothing sends it again, so only the
    /// kit's table names it.
    #[cfg_attr(not(test), allow(dead_code))]
    Pinned,
}

/// Whether the error that answered a request says what became of its commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Told {
    /// Nothing of it committed.
    Nothing,
    /// The commit may have taken effect.
    InDoubt,
    /// The error does not say.
    Unsaid,
}

/// How an attempt ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum End {
    /// Not a byte of it was written.
    NotWritten,
    /// The server said it ended the session, so it never ran it.
    NotRun,
    /// An error answered it; `None` is a class this client does not know. `refused_user` says that a server that only
    /// reads refused the user.
    Answered { class: Option<ErrorClass>, told: Told, refused_user: bool },
    /// The request was written and its answer never came.
    Lost,
}

/// What follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Next {
    /// It runs again after a conflict or for a lack of resources, a few times.
    Again,
    /// It is sent again, or runs again, since its server changed or went away, for as long as a change may take.
    Changed,
    /// The same, and nothing of the attempt was written.
    Uncounted,
    /// It is sent once more, to the server that takes writes, whose answer is final.
    OnWritable,
    /// The server that takes writes is asked what became of the transaction.
    Settle,
    /// It fails with an unknown outcome.
    Unknown,
    /// It fails with the error that ended the attempt.
    Fail,
}

/// What follows an attempt of `work` that ended by `end`; `rows` says whether the application was handed a row.
pub(crate) fn after(work: Work, end: End, rows: bool) -> Next {
    // Nothing of a declared read takes effect, so an error that names a transaction in doubt means nothing to it.
    let again_unless_rows = |next| if rows { Next::Fail } else { next };
    match (work, end) {
        (Work::Pinned, _) => Next::Fail,
        (Work::Transaction { .. }, End::NotWritten) => Next::Uncounted,
        (Work::Transaction { .. }, End::NotRun) => Next::Changed,
        (_, End::NotWritten) => again_unless_rows(Next::Uncounted),
        (_, End::NotRun) | (Work::DeclaredRead, End::Lost) => again_unless_rows(Next::Changed),
        (Work::Statement, End::Lost) => Next::Unknown,
        (Work::Statement, End::Answered { class, told, .. }) => match told {
            Told::InDoubt => Next::Unknown,
            Told::Nothing if class == Some(ErrorClass::Transient) => again_unless_rows(Next::Changed),
            Told::Nothing | Told::Unsaid => Next::Fail,
        },
        (Work::DeclaredRead, End::Answered { refused_user: true, .. }) => again_unless_rows(Next::OnWritable),
        (Work::DeclaredRead, End::Answered { class, told, .. }) => match class {
            Some(ErrorClass::Transient) if told != Told::InDoubt => again_unless_rows(Next::Changed),
            _ => Next::Fail,
        },
        (Work::Transaction { commit_written }, End::Lost) => {
            if commit_written {
                Next::Settle
            } else {
                Next::Changed
            }
        }
        (Work::Transaction { commit_written }, End::Answered { class, told, .. }) => {
            if told == Told::InDoubt || (told == Told::Unsaid && commit_written) {
                Next::Settle
            } else if keeps_its_server(class) {
                Next::Again
            } else if class == Some(ErrorClass::Transient) {
                Next::Changed
            } else {
                Next::Fail
            }
        }
    }
}

/// Whether an error of this class says nothing about the server that answered, which then does not go last.
pub(crate) fn keeps_its_server(class: Option<ErrorClass>) -> bool {
    matches!(class, Some(ErrorClass::Conflict | ErrorClass::ResourcePressure))
}

/// What the question about a lost `COMMIT` brought.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Asked<'a> {
    /// The word the server answered with.
    Word(&'a str),
    /// An error of this class, or of one this client does not know.
    Refused(Option<ErrorClass>),
    /// The answer was lost.
    Lost,
    /// The server does not answer such questions.
    NotAnswered,
}

/// What the transaction function does then.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Settled {
    /// It returns the value its work returned.
    Return,
    /// It runs its work again, as after a change of the server.
    Changed,
    /// It asks again after a pause.
    Ask,
    /// It fails with an unknown outcome.
    Unknown,
}

/// What an answer about a lost `COMMIT` means.
pub(crate) fn settled(asked: Asked<'_>) -> Settled {
    match asked {
        Asked::Word("committed") => Settled::Return,
        Asked::Word("not-committed") => Settled::Changed,
        Asked::Word("running") | Asked::Lost | Asked::Refused(Some(ErrorClass::Transient)) => Settled::Ask,
        Asked::Word(_) | Asked::Refused(_) | Asked::NotAnswered => Settled::Unknown,
    }
}
