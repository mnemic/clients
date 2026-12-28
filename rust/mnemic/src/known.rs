// SPDX-License-Identifier: Apache-2.0

//! What an application is shown of the servers a pool knows, and the error of a call that found none.

use std::fmt;
use std::time::Duration;

use mnemic_protocol::{ErrorClass, Position};

use crate::address::ServerAddress;
use crate::error::Error;
use crate::groups::{Failure, Refusal, ServerState as Known, ServerView};

/// What a pool knows of whether a server answers (`server-groups.md#states`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ServerState {
    /// It was not asked yet.
    New,
    /// It answers and gets work.
    Up,
    /// It failed a moment ago and is asked again at once.
    Suspect,
    /// It does not answer, and is asked again from time to time.
    Down,
    /// It answers and is none the pool can use: it refused the user or the password, its certificate is not trusted, or it
    /// is of another server group or of none.
    Refused,
}

impl fmt::Display for ServerState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::New => "New",
            Self::Up => "Up",
            Self::Suspect => "Suspect",
            Self::Down => "Down",
            Self::Refused => "Refused",
        })
    }
}

/// One server a pool knows, as [`Pool::servers`](crate::Pool::servers) and an [`Error::NoServer`](crate::Error::NoServer)
/// show it.
#[derive(Clone, Debug, PartialEq)]
pub struct KnownServer {
    pub(crate) id: Option<String>,
    pub(crate) address: ServerAddress,
    pub(crate) state: ServerState,
    pub(crate) takes_writes: bool,
    pub(crate) epoch: Option<i64>,
    pub(crate) staleness: Option<Duration>,
    pub(crate) reason: Option<String>,
    pub(crate) round_trip: Option<Duration>,
    pub(crate) last_failure: Option<(&'static str, Duration)>,
}

impl KnownServer {
    /// The server as the rules know it at `now`, in the milliseconds they count.
    pub(crate) fn of(view: &ServerView, now: u64) -> Self {
        let failure = |(failure, at): (Failure, u64)| {
            let what = match failure {
                Failure::Opening => "no connection could be opened",
                Failure::Ping => "no answer to a Ping",
                Failure::Ended | Failure::WatchEnded => "the connection ended",
                Failure::Credentials => "it refused the user or the password",
                Failure::Certificate => "its certificate is not trusted",
                Failure::AnotherGroup => "it is not of this server group",
                Failure::ConnectRefused => "it refused the session",
                Failure::ConnectBusy => "it had no place for a session",
            };
            (what, Duration::from_millis(now.saturating_sub(at)))
        };
        Self {
            id: view.id.clone(),
            address: view.address.clone(),
            state: match view.state {
                Known::New => ServerState::New,
                Known::Up => ServerState::Up,
                Known::Suspect => ServerState::Suspect,
                Known::Down => ServerState::Down,
                Known::Refused => ServerState::Refused,
            },
            takes_writes: view.takes_writes,
            epoch: view.epoch,
            staleness: view.staleness_ms.map(|ms| Duration::from_millis(ms.into())),
            reason: Some(view.reason.clone()).filter(|reason| !reason.is_empty()),
            round_trip: view.round_trip.map(|ms| Duration::from_secs_f64(ms.max(0.0) / 1000.0)),
            last_failure: view.last_failure.map(failure),
        }
    }

    /// Its name in its server group, `None` for a server that told of none.
    #[must_use]
    pub fn id(&self) -> Option<&str> {
        self.id.as_deref()
    }

    /// The address the pool reaches it at.
    #[must_use]
    pub fn address(&self) -> &ServerAddress {
        &self.address
    }

    /// Whether it answers.
    #[must_use]
    pub fn state(&self) -> ServerState {
        self.state
    }

    /// Whether writes go to it now.
    #[must_use]
    pub fn takes_writes(&self) -> bool {
        self.takes_writes
    }

    /// The epoch it last told, a number that rises each time another server takes the writes.
    #[must_use]
    pub fn epoch(&self) -> Option<i64> {
        self.epoch
    }

    /// How old its data may be at most, as it last told; `None` when it did not say.
    #[must_use]
    pub fn staleness(&self) -> Option<Duration> {
        self.staleness
    }

    /// Why it takes no writes, as a stable code such as `MAINTENANCE`, when it gives a reason.
    #[must_use]
    pub fn reason(&self) -> Option<&str> {
        self.reason.as_deref()
    }

    /// The average time its answer to a Ping takes.
    #[must_use]
    pub fn round_trip(&self) -> Option<Duration> {
        self.round_trip
    }

    /// What failed last at this server, in words, and how long ago.
    #[must_use]
    pub fn last_failure(&self) -> Option<(&str, Duration)> {
        self.last_failure
    }
}

impl fmt::Display for KnownServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ", self.address)?;
        match (self.state, &self.last_failure) {
            (ServerState::Up, _) => {
                f.write_str(if self.takes_writes { "takes writes" } else { "reads only" })?;
                if let Some(reason) = &self.reason {
                    write!(f, " ({reason})")?;
                }
                Ok(())
            }
            (ServerState::New, None) => f.write_str("was not asked yet"),
            (ServerState::Refused, Some((what, _))) => write!(f, "cannot be used ({what})"),
            (_, Some((what, ago))) => write!(f, "did not answer ({what}, {} s ago)", ago.as_secs()),
            (_, None) => f.write_str("did not answer"),
        }
    }
}

/// Why a call found no server ([`Error::NoServer`](crate::Error::NoServer)).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum NoServerKind {
    /// Servers answer, and none takes writes.
    NoWritableServer,
    /// Servers answer, and none fits the read's options.
    NoReadableServer,
    /// None of the addresses answers.
    NoServerAnswered,
    /// The addresses are not those of one server group, or not of the one asked for.
    ServersNotOneGroup,
}

/// A call found no server to run on within its wait, or never can (`server-groups.md#errors`).
#[derive(Clone, Debug)]
pub struct NoServer {
    pub(crate) kind: NoServerKind,
    pub(crate) waited: Duration,
    pub(crate) servers: Vec<KnownServer>,
    /// Whether an attempt before sent something.
    pub(crate) sent: bool,
    /// What ended the attempt before, the source of the error.
    pub(crate) last: Option<Error>,
}

impl NoServer {
    pub(crate) fn kind_of(refusal: Refusal) -> Option<NoServerKind> {
        Some(match refusal {
            Refusal::NoWritableServer => NoServerKind::NoWritableServer,
            Refusal::NoReadableServer => NoServerKind::NoReadableServer,
            Refusal::NoServerAnswered => NoServerKind::NoServerAnswered,
            Refusal::ServersNotOneGroup => NoServerKind::ServersNotOneGroup,
            Refusal::Server(_) | Refusal::PositionOfAnother | Refusal::LastAttempt | Refusal::Closed => return None,
        })
    }

    /// Why there was none.
    #[must_use]
    pub fn kind(&self) -> NoServerKind {
        self.kind
    }

    /// The reason's stable code, such as `NO_WRITABLE_SERVER`.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self.kind {
            NoServerKind::NoWritableServer => "NO_WRITABLE_SERVER",
            NoServerKind::NoReadableServer => "NO_READABLE_SERVER",
            NoServerKind::NoServerAnswered => "NO_SERVER_ANSWERED",
            NoServerKind::ServersNotOneGroup => "SERVERS_NOT_ONE_GROUP",
        }
    }

    /// `Transient` when the same call may succeed later, and `User` for addresses that are not of one server group.
    #[must_use]
    pub fn class(&self) -> ErrorClass {
        if self.kind == NoServerKind::ServersNotOneGroup { ErrorClass::User } else { ErrorClass::Transient }
    }

    /// Whether the same call may succeed later.
    #[must_use]
    pub fn is_retryable(&self) -> bool {
        self.class() == ErrorClass::Transient
    }

    /// How long the call waited for a server.
    #[must_use]
    pub fn waited(&self) -> Duration {
        self.waited
    }

    /// The servers the client knew when the call failed.
    #[must_use]
    pub fn servers(&self) -> &[KnownServer] {
        &self.servers
    }
}

impl fmt::Display for NoServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.kind {
            NoServerKind::NoWritableServer => "No server takes writes: ",
            NoServerKind::NoReadableServer => "No server fits the read: ",
            NoServerKind::NoServerAnswered => "No server answered: ",
            NoServerKind::ServersNotOneGroup => "The servers are not of one server group: ",
        })?;
        for (i, server) in self.servers.iter().enumerate() {
            write!(f, "{}{server}", if i == 0 { "" } else { ", " })?;
        }
        write!(f, ". Waited {} s.", self.waited.as_secs())?;
        if !self.sent {
            f.write_str(" Nothing was sent.")?;
        }
        Ok(())
    }
}

/// What became of a transaction, as a server answered it
/// ([`Pool::transaction_outcome`](crate::Pool::transaction_outcome)).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TransactionOutcome {
    /// It committed; with the position of its writes, where the server told one.
    Committed(Option<Position>),
    /// It did not commit, and never will.
    NotCommitted,
    /// It runs still.
    Running,
    /// The server does not know, or answered a word this client does not know; with the server's reason.
    Unknown(Option<String>),
}
