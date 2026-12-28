// SPDX-License-Identifier: Apache-2.0

//! The hooks the client reports its work through, which a telemetry implementation such as `mnemic-opentelemetry`
//! fills in (`conventions.md#telemetry`): one [`OperationRecord`] for each statement and each batch, carrying the
//! OpenTelemetry database-client attributes an [`Operation`] names, and one [`PoolRecord`] for each pool, with its
//! connections' [`PoolStats`]. A connection without a [`Telemetry`] records nothing, at the cost of one comparison per
//! statement.

use std::borrow::Cow;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use crate::address::ServerAddress;
use crate::error::Error;

/// The version of the semantic conventions the client's telemetry follows.
pub const SEMANTIC_CONVENTIONS_VERSION: &str = "1.45.0";

/// The schema URL of [`SEMANTIC_CONVENTIONS_VERSION`].
pub const SCHEMA_URL: &str = "https://opentelemetry.io/schemas/1.45.0";

/// The instrumentation scope's name: the client's crate, as crates.io lists it.
pub const SCOPE_NAME: &str = "mnemic";

/// What the client reports to: an implementation is given to [`Config::with_telemetry`](crate::Config::with_telemetry)
/// and is called for every operation of the connections made with it, and for every pool made from that
/// configuration.
pub trait Telemetry: Send + Sync + 'static {
    /// An operation, a statement or a batch, began; the record ends with it.
    fn operation(&self, operation: &Operation<'_>) -> Box<dyn OperationRecord>;

    /// A pool was made; `stats` reads its connections whenever a metric is collected, `None` once the pool is gone.
    fn pool(&self, pool: &PoolInfo, stats: PoolStatsSource) -> Box<dyn PoolRecord>;
}

/// One operation's record, ended once with how the operation ended.
pub trait OperationRecord: Send + Sync {
    /// The operation runs on the server at this address, which may be another than its [`Operation`] named: a pool that
    /// works with several servers chooses one after the operation began.
    fn server(&mut self, address: &str, port: u16) {
        let _ = (address, port);
    }

    /// The operation ended: with `None` when it succeeded, otherwise with its failure.
    fn end(self: Box<Self>, error: Option<&Error>);
}

/// One pool's record of its connections.
pub trait PoolRecord: Send + Sync {
    /// A connection was opened, in `took`.
    fn connection_created(&self, took: Duration);
    /// A lease obtained its connection after waiting `waited`.
    fn lease_waited(&self, waited: Duration);
    /// A lease gave its connection back after holding it `held`.
    fn lease_used(&self, held: Duration);
    /// A lease gave up waiting for a connection.
    fn lease_timed_out(&self);
    /// A call waited this long until a server fitted it, without opening the connection, or until it failed as none was
    /// `found`; `read` says that it was a declared read. A pool with one server in no group has none to choose, and tells
    /// nothing.
    fn server_waited(&self, waited: Duration, read: bool, found: bool) {
        let _ = (waited, read, found);
    }
    /// A call went on at another server than its attempt before.
    fn server_moved(&self) {}
    /// Another server took over the writes.
    fn writable_changed(&self) {}
    /// A call failed without anybody knowing whether its transaction committed.
    fn outcome_unknown(&self) {}
}

/// Reads a pool's connections, `None` once the pool is gone.
pub type PoolStatsSource = Arc<dyn Fn() -> Option<PoolStats> + Send + Sync>;

/// A pool's connections at one moment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PoolStats {
    /// Connections waiting in the pool to be leased.
    pub idle: usize,
    /// Connections leased, being probed for a lease or being reset on their return.
    pub used: usize,
    /// Connections being opened, which count as neither idle nor used.
    pub opening: usize,
    /// Leases waiting for a connection.
    pub pending: usize,
    /// The most connections the pool holds.
    pub max: usize,
}

/// What names a pool in its metrics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoolInfo {
    /// `db.client.connection.pool.name`.
    pub name: String,
    /// `db.namespace`: the database its connections are bound to, `None` for server-level connections.
    pub namespace: Option<String>,
    /// `server.address`.
    pub server_address: String,
    /// `server.port`.
    pub server_port: u16,
}

/// One operation, by the attributes of the OpenTelemetry semantic conventions for database clients.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Operation<'a> {
    /// `db.operation.name`: the leading keyword as the statement writes it, `BATCH` and the keyword a batch's
    /// statements share, or `None` for a statement that begins with no keyword.
    pub name: Option<Cow<'a, str>>,
    /// `db.operation.batch.size`: the statements of a batch of two or more, `0` for an empty batch.
    pub batch_size: Option<usize>,
    /// `db.namespace`: the bound database, `None` on a server-level connection.
    pub namespace: Option<&'a str>,
    /// `server.address`.
    pub server_address: &'a str,
    /// `server.port`.
    pub server_port: u16,
    /// `db.query.text`, which an implementation records only when its application opts in: the statement's text,
    /// with its parameters' names and never their values; a batch's shared text, or its texts joined by `; `.
    pub text: Option<Cow<'a, str>>,
}

impl Operation<'_> {
    /// The span's name, `{db.operation.name} {target}`, where the target is the namespace or, on a server-level
    /// connection, `server.address:server.port` with an IPv6 address in brackets: the target alone without a name,
    /// and `mnemic` without either.
    #[must_use]
    pub fn span_name(&self) -> String {
        let target = match self.namespace {
            Some(namespace) => namespace.to_owned(),
            None if self.server_address.is_empty() => String::new(),
            // The server as a URL's authority writes it, an IPv6 address in brackets.
            None if self.server_address.contains(':') => format!("[{}]:{}", self.server_address, self.server_port),
            None => format!("{}:{}", self.server_address, self.server_port),
        };
        match (&self.name, target.is_empty()) {
            (Some(name), false) => format!("{name} {target}"),
            (Some(name), true) => name.to_string(),
            (None, false) => target,
            (None, true) => SCOPE_NAME.to_owned(),
        }
    }
}

/// `db.operation.name` of a statement's text: past the white space MQL skips, U+0020 and U+0009 to U+000D alone,
/// `--` line comments and nested `/* */` block comments, the run of ASCII letters and `_` its first word begins with,
/// in its own case; `None` when it begins with no word, as text that begins with a digit or any other white space,
/// such as U+00A0, does. The statement's first word is the core's [`leading_word`](mnemic_protocol::leading_word), so a
/// word that runs on into digits, such as `begin_work1`, is named by the letters before them.
#[must_use]
pub fn leading_keyword(text: &str) -> Option<&str> {
    let word = mnemic_protocol::leading_word(text)?;
    let letters = word.bytes().position(|b| !(b.is_ascii_alphabetic() || b == b'_')).unwrap_or(word.len());
    // A word begins with an ASCII letter or `_`, so its run of them is never empty.
    Some(&word[..letters])
}

/// The name and size of a batch: one statement is reported as itself, two or more as `BATCH` and the keyword every
/// one of them begins with, compared with case, or `BATCH` alone, and an empty batch as `BATCH` of size 0.
#[must_use]
pub fn batch_name<'a>(texts: &[&'a str]) -> (Option<Cow<'a, str>>, Option<usize>) {
    match texts {
        [] => (Some(Cow::Borrowed("BATCH")), Some(0)),
        [one] => (leading_keyword(one).map(Cow::Borrowed), None),
        many => {
            let first = leading_keyword(many[0]);
            let shared = first.filter(|keyword| many.iter().all(|text| leading_keyword(text) == Some(*keyword)));
            let name = shared.map_or(Cow::Borrowed("BATCH"), |keyword| Cow::Owned(format!("BATCH {keyword}")));
            (Some(name), Some(many.len()))
        }
    }
}

/// `db.query.text` of a batch: the text every statement has, or their texts joined by `; `; none for an empty
/// batch.
#[must_use]
pub fn batch_text<'a>(texts: &[&'a str]) -> Option<Cow<'a, str>> {
    match texts {
        [] => None,
        [first, rest @ ..] if rest.iter().all(|text| text == first) => Some(Cow::Borrowed(first)),
        many => Some(Cow::Owned(many.join("; "))),
    }
}

/// `error.type` and `db.response.status_code` of a failure: a server error's `<Class>/<CODE>` and its code, a
/// cancellation the server answered included, or for a failure the server did not answer one of the client values
/// every client shares, without a code: `Timeout` for a bound of the client's or a statement's own timeout,
/// `Cancelled` for a statement the application gave up on, `ConnectionFailed`, `ProtocolFault`, `PoolExhausted`,
/// `Refused`, and `_OTHER`. A failed `ROLLBACK` reports the failure of the attempt it ended.
#[must_use]
pub fn error_type(error: &Error) -> (Cow<'static, str>, Option<String>) {
    if let Error::TransactionOutcomeUnknown(unknown) = error
        && let Some(cause) = unknown.cause()
    {
        // The server answered nothing: the failure is the connection's.
        return error_type(cause);
    }
    if let Some(server) = error.server_error() {
        return (Cow::Owned(format!("{}/{}", server.class().as_str(), server.code())), Some(server.code().to_owned()));
    }
    let kind = match error {
        Error::Cancelled(c) if matches!(c.reason(), crate::error::CancelReason::Timeout(_)) => "Timeout",
        Error::Cancelled(_) => "Cancelled",
        Error::Connection(c) if c.is_timeout() => "Timeout",
        Error::Connection(_) => "ConnectionFailed",
        Error::Protocol(_) => "ProtocolFault",
        Error::PoolExhausted(_) => "PoolExhausted",
        Error::NoServer(_) => "NoServer",
        Error::Refused(_) => "Refused",
        Error::Batch(batch) => return error_type(batch.error()),
        Error::RollbackFailed(failed) => match failed.attempt() {
            Some(attempt) => return error_type(attempt),
            None => "_OTHER",
        },
        Error::Server(_) | Error::SessionEnded(_) | Error::TransactionOutcomeUnknown(_) => "_OTHER",
    };
    (Cow::Borrowed(kind), None)
}

/// An operation's record while it runs; every path that ends the operation ends it here, and a record dropped
/// without an end was given up on.
pub(crate) struct Recording(Option<Box<dyn OperationRecord>>);

impl Recording {
    pub(crate) fn none() -> Self {
        Self(None)
    }

    /// Starts recording an operation, when the connection reports to a telemetry implementation; `operation` is made
    /// only then.
    pub(crate) fn start<'a>(telemetry: Option<&Arc<dyn Telemetry>>, operation: impl FnOnce() -> Operation<'a>) -> Self {
        Self(telemetry.map(|t| t.operation(&operation())))
    }

    /// The operation runs on the server at this address.
    pub(crate) fn reached(&mut self, address: Option<&ServerAddress>) {
        if let (Some(record), Some(address)) = (&mut self.0, address) {
            record.server(address.host(), address.port());
        }
    }

    pub(crate) fn end(&mut self, error: Option<&Error>) {
        if let Some(record) = self.0.take() {
            record.end(error);
        }
    }
}

impl fmt::Debug for Recording {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.0.is_some() { "Recording" } else { "Recording(none)" })
    }
}

impl Drop for Recording {
    /// An operation nobody ended was given up on: its future or its rows were dropped.
    fn drop(&mut self) {
        if let Some(record) = self.0.take() {
            record.end(Some(&Error::Cancelled(crate::error::Cancelled {
                reason: crate::error::CancelReason::Abandoned,
                sent: true,
                server: None,
                session_state: None,
            })));
        }
    }
}
