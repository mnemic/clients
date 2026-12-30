// SPDX-License-Identifier: Apache-2.0

//! What the server reports and what breaks the protocol: error classes, the session-state byte, server errors and
//! protocol faults with the kit's fault categories.

use std::fmt;

use crate::values::Uuid;

/// The rule a malformed server frame broke, in the conformance kit's terms (`conformance.md#outcomes`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FaultCategory {
    /// A length below 1 or above 16 777 216, or a stream that ended inside a frame.
    Framing,
    /// An opcode outside the server-to-client rows of the opcode table.
    Opcode,
    /// A request identifier no request awaits the answer of, or a Pong that answers no Ping or echoes other bytes.
    Correlation,
    /// An answer to a request sent behind one that still awaits its terminal frame.
    Order,
    /// A frame out of place in its request's answer grammar.
    Grammar,
    /// A body that breaks its layout or its rules.
    Body,
}

impl FaultCategory {
    /// The category's name in the kit, such as `grammar`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Framing => "framing",
            Self::Opcode => "opcode",
            Self::Correlation => "correlation",
            Self::Order => "order",
            Self::Grammar => "grammar",
            Self::Body => "body",
        }
    }
}

impl fmt::Display for FaultCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A server frame that broke the protocol, which faults its connection: the connection stops reading, fails every
/// request still awaiting its answer and is never reused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProtocolError {
    category: FaultCategory,
    message: String,
}

impl ProtocolError {
    /// A fault of `category`, `message` saying which frame and which field.
    #[must_use]
    pub fn new(category: FaultCategory, message: impl Into<String>) -> Self {
        Self { category, message: message.into() }
    }

    /// A body fault.
    pub(crate) fn body(message: impl Into<String>) -> Self {
        Self::new(FaultCategory::Body, message)
    }

    /// The rule the frame broke.
    #[must_use]
    pub fn category(&self) -> FaultCategory {
        self.category
    }

    /// Which frame and which field.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "protocol fault ({}): {}", self.category, self.message)
    }
}

impl std::error::Error for ProtocolError {}

/// The class of an error the server reports, the byte that tells a client what to do about it
/// (`requests.md#error-classes`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum ErrorClass {
    /// The request is wrong: not retryable unchanged.
    User = 0,
    /// Temporary contention or backpressure; back off and retry.
    Transient = 1,
    /// A write conflict between transactions; retry the whole transaction.
    Conflict = 2,
    /// The statement was cancelled, or the session was terminated.
    Cancellation = 3,
    /// A schema or constraint validation failure.
    Validation = 4,
    /// A memory, disk or connection budget was exceeded.
    ResourcePressure = 5,
    /// Proven corruption of stored data.
    StructuralCorruption = 6,
    /// An engine invariant broke.
    ContractViolation = 7,
    /// A plugin hook failed or timed out.
    PluginFault = 8,
    /// A failure no other class covers.
    Internal = 9,
}

impl ErrorClass {
    /// The class a byte names, or `None` for a byte no class has.
    #[must_use]
    pub const fn from_byte(byte: u8) -> Option<Self> {
        Some(match byte {
            0 => Self::User,
            1 => Self::Transient,
            2 => Self::Conflict,
            3 => Self::Cancellation,
            4 => Self::Validation,
            5 => Self::ResourcePressure,
            6 => Self::StructuralCorruption,
            7 => Self::ContractViolation,
            8 => Self::PluginFault,
            9 => Self::Internal,
            _ => return None,
        })
    }

    /// The class's byte on the wire.
    #[must_use]
    pub const fn as_byte(self) -> u8 {
        self as u8
    }

    /// The class's name as the errors page spells it, such as `Conflict`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "User",
            Self::Transient => "Transient",
            Self::Conflict => "Conflict",
            Self::Cancellation => "Cancellation",
            Self::Validation => "Validation",
            Self::ResourcePressure => "ResourcePressure",
            Self::StructuralCorruption => "StructuralCorruption",
            Self::ContractViolation => "ContractViolation",
            Self::PluginFault => "PluginFault",
            Self::Internal => "Internal",
        }
    }

    /// Whether a transaction that failed with an error of this class may run again: exactly `Transient`, `Conflict`
    /// and `ResourcePressure`, decided by the class alone (`conventions.md#retrying-transactions`).
    #[must_use]
    pub const fn is_retryable(self) -> bool {
        matches!(self, Self::Transient | Self::Conflict | Self::ResourcePressure)
    }
}

impl fmt::Display for ErrorClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The byte every terminal answer carries: what the session holds once its request settled
/// (`requests.md#session-state`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct SessionState(u8);

impl SessionState {
    /// A session that holds nothing.
    pub const NONE: Self = Self(0);
    /// A transaction the session began, abort-only or not, or one it lost.
    pub const TRANSACTION: Self = Self(0x01);
    /// Another session's transaction it joined.
    pub const JOINED_TRANSACTION: Self = Self(0x02);
    /// A migration.
    pub const MIGRATION: Self = Self(0x04);
    /// Settings `SET` changed.
    pub const SETTINGS: Self = Self(0x08);
    /// One or more subscriptions.
    pub const SUBSCRIPTIONS: Self = Self(0x10);

    /// The state a byte names, or `None` for a byte with an undefined bit or more than one of the transaction, joined
    /// transaction and migration bits.
    #[must_use]
    pub const fn from_byte(byte: u8) -> Option<Self> {
        if byte & !0x1F != 0 || (byte & 0x07).count_ones() > 1 { None } else { Some(Self(byte)) }
    }

    /// The byte.
    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Whether the session holds nothing.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Whether every bit of `other` is set.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

impl fmt::Display for SessionState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0 == 0 {
            return f.write_str("None");
        }
        let names = ["Transaction", "JoinedTransaction", "Migration", "Settings", "Subscriptions"];
        let mut first = true;
        for (bit, name) in names.iter().enumerate() {
            if self.0 & (1 << bit) != 0 {
                if !first {
                    f.write_str("|")?;
                }
                f.write_str(name)?;
                first = false;
            }
        }
        Ok(())
    }
}

/// A failure the server reported: an Error frame answering a request, or the `SessionTerminated` or
/// `SubscriptionEnded` notice. A client decides what to do from the class and the code, never from the message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerError {
    class: ErrorClass,
    code: String,
    message: String,
    session_state: Option<SessionState>,
    in_doubt: Option<Uuid>,
    nothing_committed: bool,
    batch_saved: bool,
}

/// The server's code for a commit whose outcome it cannot know.
pub const COMMIT_OUTCOME_UNKNOWN: &str = "COMMIT_OUTCOME_UNKNOWN";

impl ServerError {
    /// An error of `class` and `code`, with its message and, for an Error frame, the session state it carried.
    #[must_use]
    pub fn new(
        class: ErrorClass,
        code: impl Into<String>,
        message: impl Into<String>,
        session_state: Option<SessionState>,
    ) -> Self {
        Self {
            class,
            code: code.into(),
            message: message.into(),
            session_state,
            in_doubt: None,
            nothing_committed: false,
            batch_saved: false,
        }
    }

    /// The error naming the transaction whose commit it leaves in doubt.
    #[must_use]
    pub fn with_transaction_in_doubt(mut self, transaction: Uuid) -> Self {
        self.in_doubt = Some(transaction);
        self
    }

    /// The error with the server's word that nothing of the request committed, which answers a request that asked for it.
    #[must_use]
    pub fn with_nothing_committed(mut self) -> Self {
        self.nothing_committed = true;
        self
    }

    /// Whether the server said that nothing of the request committed; false also where nobody asked it.
    #[must_use]
    pub fn nothing_committed(&self) -> bool {
        self.nothing_committed
    }

    /// The error as the one that stopped a batch of which something was saved before it, by a `COMMIT` among its statements or
    /// by a statement that committed by itself: nothing runs the batch again, whatever the error's class.
    #[must_use]
    pub fn with_batch_saved(mut self) -> Self {
        self.batch_saved = true;
        self
    }

    /// The transaction that may have committed all the same, for an error that leaves a commit in doubt
    /// (`conventions.md#unknown-commit-outcomes`): running the work again could apply it twice.
    #[must_use]
    pub fn transaction_in_doubt(&self) -> Option<Uuid> {
        self.in_doubt
    }

    /// The error's class.
    #[must_use]
    pub fn class(&self) -> ErrorClass {
        self.class
    }

    /// The stable code, such as `UNIQUE_VIOLATION`.
    #[must_use]
    pub fn code(&self) -> &str {
        &self.code
    }

    /// The message, for people.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    /// What the session held once the request settled; `None` for a notice that carries no session state.
    #[must_use]
    pub fn session_state(&self) -> Option<SessionState> {
        self.session_state
    }

    /// Whether the error's class is one a retried transaction runs again on; never one that leaves a commit in doubt, nor
    /// one that stopped a batch of which something is saved, whatever its class.
    #[must_use]
    pub fn is_retryable(&self) -> bool {
        self.class.is_retryable() && self.in_doubt.is_none() && !self.batch_saved && self.code != COMMIT_OUTCOME_UNKNOWN
    }

    /// Whether the error, answering a request its caller cancelled, is that cancellation
    /// (`conventions.md#cancellation`): one of class `Cancellation`, and the retryable answer of a drain or of a
    /// catalog publication that stopped the statement as its caller cancelled it, or of the end of a session a server
    /// plugin ended, which left no outcome of its own either. One that leaves a commit in doubt never is, since a cancellation says that nothing took effect.
    #[must_use]
    pub fn answers_cancellation(&self) -> bool {
        self.in_doubt.is_none()
            && self.code != COMMIT_OUTCOME_UNKNOWN
            && (self.class == ErrorClass::Cancellation
                || self.code == "STATEMENT_DRAINED"
                || self.code == "CATALOG_PUBLICATION_RETRY"
                || self.code == "SESSION_ENDED")
    }
}

impl fmt::Display for ServerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}: {}", self.class, self.code, self.message)
    }
}

impl std::error::Error for ServerError {}

/// A value the protocol cannot carry, refused before anything is written: a parameter outside its type's domain,
/// text too long for its length prefix, or a value a constructor would not make.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValueError {
    message: String,
}

impl ValueError {
    /// A refusal saying why.
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }

    /// Why the value was refused.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for ValueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ValueError {}
