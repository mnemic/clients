// SPDX-License-Identifier: Apache-2.0

//! `mnemic-codegen` writes Rust types of a Mnemic database's collections from its catalog, which it reads only
//! through MQL (`conventions.md#code-generation`): a struct per row shape with the client's exact types, enums with
//! their members' values, polymorphic rows and values as an enum of their subtypes, and a descriptor per collection.
//! The generated types read rows through `mnemic::FromRow`, refusing a row of another shape.
//!
//! The command `mnemic-codegen` runs it; [`generate`] is the same for a program of its own.

#![forbid(unsafe_code)]

pub mod catalog;
pub mod cli;
mod format;
mod generate;
mod names;

use std::fmt;

pub use crate::catalog::Catalog;
pub use crate::format::rustfmt;
pub use crate::generate::{Options, generate, generate_unformatted};

/// A catalog generation cannot read or generate from, a selection that names nothing in it, or a failure of the
/// server or of rustfmt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    message: String,
}

impl Error {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }

    /// What went wrong.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "mnemic-codegen: {}", self.message)
    }
}

impl std::error::Error for Error {}

impl From<mnemic::Error> for Error {
    fn from(e: mnemic::Error) -> Self {
        let text = e.to_string();
        Self::new(text.strip_prefix("mnemic: ").unwrap_or(&text))
    }
}
