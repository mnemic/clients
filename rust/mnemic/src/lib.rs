// SPDX-License-Identifier: Apache-2.0

//! The Mnemic client for Rust.
//!
//! It sends MQL to a Mnemic server over the wire protocol the Mnemic manual specifies, through an async API on tokio
//! ([`Connection`]) or a blocking one ([`blocking::Connection`]), both over one sans-I/O protocol core,
//! [`mnemic_protocol`]. Values are exact: every MQL type reads into a type that holds each of its values, and every
//! value of a statement travels as a parameter, never as text.
//!
//! ```no_run
//! # async fn run() -> mnemic::Result<()> {
//! use mnemic::{Connection, mql};
//!
//! let conn = Connection::connect("tcps://app:secret@db.example.com/shop").await?;
//! let minimum = mnemic::Decimal::from(100);
//! let mut rows = conn.query(mql!("FROM [Shop].[Orders] WHERE [Total] > {minimum} ORDER BY [Id]")).await?;
//! while let Some(row) = rows.next().await {
//!     let row = row?;
//!     let id: i32 = row.get("Id")?;
//!     println!("{id}");
//! }
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]
// A build with neither API, such as one a library makes that only names the client's types, leaves the session's
// machinery unused.
#![cfg_attr(not(any(feature = "tokio", feature = "blocking")), allow(dead_code))]

// The derives expand to `::mnemic::…` paths, which this names inside the crate too.
extern crate self as mnemic;

mod address;
#[cfg(feature = "tokio")]
mod async_conn;
#[cfg(feature = "tokio")]
mod async_pool;
#[cfg(feature = "tokio")]
mod async_tx;
mod bind;
#[cfg(feature = "blocking")]
pub mod blocking;
mod config;
mod decode;
mod error;
mod groups;
mod integrations;
mod known;
mod notification;
mod outcome;
mod pool_state;
mod race;
#[cfg(feature = "serde")]
pub mod serde;
mod session;
mod statement;
pub mod telemetry;
pub mod tls;
mod transaction;
mod typed;

pub use crate::address::{Reads, ServerAddress};
#[cfg(feature = "tokio")]
pub use crate::async_conn::{Connection, Rows, Subscription};
#[cfg(feature = "tokio")]
pub use crate::async_pool::{Lease, Pool};
#[cfg(feature = "tokio")]
pub use crate::async_tx::{Transaction, TransactionRows};
pub use crate::bind::{Null, ToParameter};
pub use crate::config::{
    CertificateFingerprint, ClientCertificate, Config, DEFAULT_CANCEL_GRACE, DEFAULT_CANCELLED_ROWS_BYTES,
    DEFAULT_CONNECT_ANSWER_TIMEOUT, DEFAULT_CONNECT_TIMEOUT, DEFAULT_HEARTBEAT_INTERVAL, DEFAULT_PORT,
    DEFAULT_ROW_BUFFER_BYTES, DEFAULT_SELECT_TIMEOUT, DEFAULT_SUBSCRIPTION_BUFFER, DEFAULT_TLS_HANDSHAKE_TIMEOUT,
};
pub use crate::decode::{ColumnIndex, Elements, FromValue, Row};
pub use crate::error::{
    BatchError, BatchStep, CancelReason, Cancelled, ConnectionError, Error, PoolExhausted, ProtocolFault, Refusal,
    RequestOutcome, Result, RollbackFailed, TransactionOutcomeUnknown,
};
pub use crate::known::{KnownServer, NoServer, NoServerKind, ServerState, TransactionOutcome};
pub use crate::notification::{Change, Notification, PluginEvent};
pub use crate::outcome::{Outcome, OutcomeKind, StatementAnswer};
pub use crate::pool_state::{
    DEFAULT_ACQUIRE_TIMEOUT, DEFAULT_EVICTION_INTERVAL, DEFAULT_HEALTH_CHECK_BYPASS, DEFAULT_HEALTH_CHECK_TIMEOUT,
    DEFAULT_IDLE_TIMEOUT, DEFAULT_POOL_SIZE, DEFAULT_RESET_TIMEOUT, DEFAULT_SETTLE_TIMEOUT, PoolConfig,
};
pub use crate::statement::{Interpolate, Name, Statement, StatementBuilder, quote_name};
pub use crate::transaction::{
    DEFAULT_INITIAL_DELAY, DEFAULT_MAX_ATTEMPTS, DEFAULT_MAX_DELAY, Isolation, RetryPolicy, TransactionOptions,
};
pub use crate::typed::{__derive, Collection, FromObject, FromRow, Meta};
pub use mnemic_macros::{FromObject, FromRow, mql};
pub use mnemic_protocol as protocol;
pub use mnemic_protocol::{
    AnnotationValue, ChangeType, DateOnly, DateTime, Decimal, ErrorClass, FaultCategory, Field, Key, Object, Param,
    PinnedReference, Position, ResultSchema, ServerError, SessionParameter, SessionState, SubscriptionKind,
    SubscriptionRef, TimeOnly, Type, Uuid, Value,
};

/// The client's release, the version of its instrumentation scope.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
