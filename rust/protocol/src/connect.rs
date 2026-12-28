// SPDX-License-Identifier: Apache-2.0

//! What a `Connect` asks its server for and gives its session beside the credentials: the features whose answers the
//! client reads (`connection.md#features`) and the session parameters the session starts with
//! (`connection.md#connectwithsessionparameters`).

use std::fmt;

use crate::error::{ErrorClass, ValueError};
use crate::text::fold_case;

/// The most session parameters a `Connect` gives.
pub const MAX_SESSION_PARAMETERS: usize = 64;
/// The most bytes a session parameter's name holds.
pub const MAX_SESSION_PARAMETER_NAME: usize = 127;
/// The most bytes a session parameter's value holds.
pub const MAX_SESSION_PARAMETER_VALUE: usize = 4_096;

/// The features a `Connect` asks for, a bit each: answers beyond those every client gets, which a server gives the
/// session for its whole life. A server ignores a bit it does not know.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct Features(u32);

impl Features {
    /// No feature, which a plain `Connect` leaves out.
    pub const NONE: Self = Self(0);
    /// `Transient / STATEMENT_DRAINED` for a statement the database stopped as it drained its statements.
    pub const STATEMENT_DRAINED: Self = Self(0x01);
    /// The `SessionEnded` frame, with a reason, when a server plugin ends the session.
    pub const SESSION_ENDED: Self = Self(0x02);
    /// The class and code the loss names, for each statement of a transaction the session lost, in place of
    /// `User / TX_ABORTED`.
    pub const LOST_TRANSACTION_REFUSAL: Self = Self(0x04);
    /// A `StatementAnnotations` frame before the end of each answer whose values a server plugin set.
    pub const STATEMENT_ANNOTATIONS: Self = Self(0x08);
    /// The server's report of its server group in the Connect-Ok, when it has one, and a `ServerGroup` frame whenever the
    /// report changes (`server-groups.md#what-a-client-asks-for`).
    pub const SERVER_GROUP: Self = Self(0x10);
    /// The server the client reached serves the session itself, asking no session router: a client that follows the group
    /// chose this server. It changes no answer, so [`READ`](Self::READ) leaves it out.
    pub const SERVED_HERE: Self = Self(0x20);
    /// Every feature this core reads the answers of.
    pub const READ: Self = Self(
        Self::STATEMENT_DRAINED.0
            | Self::SESSION_ENDED.0
            | Self::LOST_TRANSACTION_REFUSAL.0
            | Self::STATEMENT_ANNOTATIONS.0
            | Self::SERVER_GROUP.0,
    );

    /// The features of a bit mask.
    #[must_use]
    pub const fn from_bits(bits: u32) -> Self {
        Self(bits)
    }

    /// The bit mask.
    #[must_use]
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Whether no feature is asked for.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Whether every feature of `other` is among these.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// These features and those of `other`.
    #[must_use]
    pub const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// These features without those of `other`.
    #[must_use]
    pub const fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }
}

/// A session parameter a session starts with: the value a `SET` would give it, which `SET` overrides and a reset
/// returns to. It is never a credential: `SHOW` reports its value, and a server's refusal quotes it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SessionParameter {
    /// The parameter's name as `SET` writes it, such as `slow_query_threshold`, whose case makes no difference.
    pub name: String,
    /// Its value, the text between the quotes of a `SET`.
    pub value: String,
    /// Whether the session starts without the parameter where the database does not have it or refuses its value, and
    /// where the server predates session parameters at connect; one that is not optional fails the connect there.
    pub optional: bool,
}

impl SessionParameter {
    /// A parameter the connect fails without.
    #[must_use]
    pub fn new(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self { name: name.into(), value: value.into(), optional: false }
    }

    /// A parameter the session starts without where the server cannot give it.
    #[must_use]
    pub fn optional(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self { name: name.into(), value: value.into(), optional: true }
    }
}

/// Session parameters in the order a `Connect` gives them, their names ascending as names compare without regard to
/// case; refused where no server takes them: more than 64, a name twice, a name that is not 1 to 127 ASCII letters,
/// digits, `_` and `.`, or a value over 4,096 bytes. No refusal quotes a value.
pub fn order_session_parameters(parameters: &[SessionParameter]) -> Result<Vec<SessionParameter>, ValueError> {
    if parameters.len() > MAX_SESSION_PARAMETERS {
        return Err(ValueError::new(format!(
            "{} session parameters are more than the {MAX_SESSION_PARAMETERS} a connect takes",
            parameters.len()
        )));
    }
    let mut named = Vec::with_capacity(parameters.len());
    for parameter in parameters {
        let name = &parameter.name;
        if name.is_empty()
            || name.len() > MAX_SESSION_PARAMETER_NAME
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.')
        {
            return Err(ValueError::new(format!(
                "the session parameter name {name:?} is not 1 to {MAX_SESSION_PARAMETER_NAME} ASCII letters, digits, _ \
                 and ."
            )));
        }
        if parameter.value.len() > MAX_SESSION_PARAMETER_VALUE {
            return Err(ValueError::new(format!(
                "the value of the session parameter {name:?} is {} bytes, more than {MAX_SESSION_PARAMETER_VALUE}",
                parameter.value.len()
            )));
        }
        named.push((fold_case(name), parameter.clone()));
    }
    named.sort_by(|a, b| a.0.cmp(&b.0));
    if let Some(pair) = named.windows(2).find(|pair| pair[0].0 == pair[1].0) {
        return Err(ValueError::new(format!(
            "the session parameter {:?} is given twice; its case makes no difference",
            pair[1].1.name
        )));
    }
    Ok(named.into_iter().map(|(_, parameter)| parameter).collect())
}

/// What a `Connect` carries.
#[derive(Clone, PartialEq, Eq)]
pub struct Connect {
    /// The database to bind, empty or white space for a server-level connection.
    pub database: String,
    /// The user name.
    pub user: String,
    /// The password.
    pub password: String,
    /// The features asked for.
    pub features: Features,
    /// The session parameters the session starts with; any at all make the frame a `ConnectWithSessionParameters`.
    pub parameters: Vec<SessionParameter>,
}

impl Connect {
    /// A `Connect` that asks for every feature this core reads and gives no session parameter.
    #[must_use]
    pub fn new(database: impl Into<String>, user: impl Into<String>, password: impl Into<String>) -> Self {
        Self {
            database: database.into(),
            user: user.into(),
            password: password.into(),
            features: Features::READ,
            parameters: Vec::new(),
        }
    }

    /// What this `Connect` goes with once more when the server refused it for what the server does not know, or `None`
    /// when the refusal is the answer. A server that predates session parameters at connect refuses their opcode, and
    /// one of the 1.0 releases the features as malformed, each keeping the connection open: parameters that are all
    /// optional are left out first, and then the features.
    pub(crate) fn without_refused(&self, class: ErrorClass, code: &str) -> Option<Self> {
        if class != ErrorClass::User {
            return None;
        }
        if !self.parameters.is_empty() {
            return (code == "UNKNOWN_OPCODE" && self.parameters.iter().all(|p| p.optional))
                .then(|| Self { parameters: Vec::new(), ..self.clone() });
        }
        (!self.features.is_empty() && code == "MALFORMED_REQUEST")
            .then(|| Self { features: Features::NONE, ..self.clone() })
    }
}

/// The database, the user, the features and the parameters' names, never the password.
impl fmt::Debug for Connect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Connect")
            .field("database", &self.database)
            .field("user", &self.user)
            .field("features", &self.features)
            .field("parameters", &self.parameters.iter().map(|p| &p.name).collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}
