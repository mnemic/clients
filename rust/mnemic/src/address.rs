// SPDX-License-Identifier: Apache-2.0

//! The addresses of servers that hold the same data, and which of them a declared read goes to
//! (`server-groups.md#choose-where-reads-go`).

use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use mnemic_protocol::{MAX_STALENESS_MS, Uuid, is_host, same_host};

use crate::error::{Error, Result};

/// The address of a server: its host and its port.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ServerAddress {
    pub(crate) host: String,
    pub(crate) port: u16,
}

impl ServerAddress {
    /// The host, a name, an IPv4 address or an IPv6 address without its brackets, and the port. A host no URL can hold is
    /// refused where the address is used.
    #[must_use]
    pub fn new(host: impl Into<String>, port: u16) -> Self {
        Self { host: host.into(), port }
    }

    /// The host, an IPv6 address without its brackets.
    #[must_use]
    pub fn host(&self) -> &str {
        &self.host
    }

    /// The port.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Whether both are one address: the same port of the same host, whose case makes no difference and whose IPv6
    /// address may be written in another form.
    pub(crate) fn same(&self, other: &Self) -> bool {
        self.port == other.port && same_host(&self.host, &other.host)
    }

    pub(crate) fn check(&self) -> Result<()> {
        if !is_host(&self.host) {
            return Err(Error::refused("an address names no host a connection URL can hold"));
        }
        if self.port == 0 {
            return Err(Error::refused("the port of an address lies from 1 to 65535, not 0"));
        }
        Ok(())
    }
}

/// `host:port`, an IPv6 address in brackets.
impl fmt::Display for ServerAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.host.contains(':') {
            write!(f, "[{}]:{}", self.host, self.port)
        } else {
            write!(f, "{}:{}", self.host, self.port)
        }
    }
}

impl<H: Into<String>> From<(H, u16)> for ServerAddress {
    fn from((host, port): (H, u16)) -> Self {
        Self::new(host, port)
    }
}

/// Which server a declared read goes to: a query a pool may send to another server than the one that takes writes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Reads {
    /// The server that takes writes: the query is no declared read, and is sent like a write.
    #[default]
    Writable,
    /// The server that takes writes, or one that only reads while there is none.
    PreferWritable,
    /// A server that only reads.
    ReadOnly,
    /// A server that only reads, or the one that takes writes while there is none.
    PreferReadOnly,
    /// Any of them, the fastest to answer.
    Nearest,
}

impl Reads {
    const ALL: [Self; 5] = [Self::Writable, Self::PreferWritable, Self::ReadOnly, Self::PreferReadOnly, Self::Nearest];

    /// The text a connection URL uses, such as `prefer-read-only`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Writable => "writable",
            Self::PreferWritable => "prefer-writable",
            Self::ReadOnly => "read-only",
            Self::PreferReadOnly => "prefer-read-only",
            Self::Nearest => "nearest",
        }
    }
}

impl fmt::Display for Reads {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Reads {
    type Err = Error;

    /// Reads the text a connection URL uses, in lower case.
    fn from_str(text: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|reads| reads.as_str() == text)
            .ok_or_else(|| Error::refused("reads is writable, prefer-writable, read-only, prefer-read-only or nearest"))
    }
}

/// The age a URL's `staleness` names: 1 to 9 ASCII digits and `ms`, `s`, `m` or `h`, from `1ms` to `1h`.
pub(crate) fn staleness_of(text: &str) -> Option<Duration> {
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    let (number, unit) = text.split_at(digits);
    let unit = match unit {
        "ms" => 1,
        "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        _ => return None,
    };
    if !(1..=9).contains(&digits) {
        return None;
    }
    let ms = number.parse::<u64>().ok()? * unit;
    (1..=u64::from(MAX_STALENESS_MS)).contains(&ms).then(|| Duration::from_millis(ms))
}

/// The milliseconds an age allows, whole ones, so a part of one counts as none; `None` outside 1 ms to 1 hour.
pub(crate) fn staleness_ms(age: Duration) -> Option<u32> {
    u32::try_from(age.as_millis()).ok().filter(|ms| (1..=MAX_STALENESS_MS).contains(ms))
}

/// The group a URL's `group` names: 32 hexadecimal digits written `8-4-4-4-12`, never all zero.
pub(crate) fn group_of(text: &str) -> Option<Uuid> {
    let written = text.len() == 36
        && text.bytes().enumerate().all(
            |(i, b)| {
                if matches!(i, 8 | 13 | 18 | 23) { b == b'-' } else { b.is_ascii_hexdigit() }
            },
        );
    if !written {
        return None;
    }
    text.parse::<Uuid>().ok().filter(|group| !group.is_nil())
}
