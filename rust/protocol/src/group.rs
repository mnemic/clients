// SPDX-License-Identifier: Apache-2.0

//! What a server tells of the server group it belongs to (`server-groups.md`): the report and every rule that makes one
//! malformed, the bounds of a declared read, and a position as the text an application passes on.

use std::fmt;
use std::net::Ipv6Addr;
use std::str::FromStr;

use crate::error::{ProtocolError, ValueError};
use crate::reader::{Reader, Result};
use crate::text::is_white_space;
use crate::values::Uuid;

/// The most servers a report lists, and the most addresses a client is given.
pub const MAX_SERVERS: usize = 64;
/// The most milliseconds the data of a declared read may be behind.
pub const MAX_STALENESS_MS: u32 = 3_600_000;

/// What a server does, as its report flags it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct ServerFlags(u8);

impl ServerFlags {
    /// Nothing, as a server that starts or that left its group says.
    pub const NONE: Self = Self(0);
    /// It takes writes now.
    pub const TAKES_WRITES: Self = Self(0x01);
    /// It answers a declared read with current data.
    pub const SERVES_CURRENT_READS: Self = Self(0x02);
    /// It answers a declared read that allows data up to an age.
    pub const SERVES_STALE_READS: Self = Self(0x04);
    /// It answers `SHOW TRANSACTION OUTCOME`.
    pub const ANSWERS_OUTCOMES: Self = Self(0x08);

    const ALL: u8 = 0x0F;

    /// The flags of a byte, or `None` for a bit no release defines.
    #[must_use]
    pub const fn from_bits(bits: u8) -> Option<Self> {
        if bits & !Self::ALL == 0 { Some(Self(bits)) } else { None }
    }

    /// The byte.
    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Whether every flag of `other` is among these.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// These flags and those of `other`.
    #[must_use]
    pub const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// A server of a report's list.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ListedServer {
    /// Its name in the group, compared byte for byte.
    pub id: String,
    /// The host a client connects to, an IPv6 address without its brackets.
    pub host: String,
    /// The port.
    pub port: u16,
    /// The fingerprint of the certificate it presents, when the list tells one.
    pub fingerprint: Option<[u8; 32]>,
}

/// What a server tells of its group and of itself, in its Connect-Ok or a `ServerGroup` frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerReport {
    /// The group's identity, never all zero.
    pub group: Uuid,
    /// Eight bytes the server drew when it started, only ever compared for equality.
    pub instance: [u8; 8],
    /// The report's number within `instance`, 1 or more.
    pub number: i64,
    /// The number that rises each time another server takes the writes, never negative.
    pub epoch: i64,
    /// The version of the server list, compared byte for byte.
    pub revision: [u8; 16],
    /// What the server does.
    pub flags: ServerFlags,
    /// How many milliseconds its data is behind at most, or `None` when it does not know.
    pub staleness_ms: Option<u32>,
    /// Why it takes no writes, a stable code; empty when it takes writes or gives no reason.
    pub reason: String,
    /// The index of the server that wrote the report, `None` when it is not in the list.
    pub own: Option<usize>,
    /// The index of the server it believes takes writes, `None` when it knows none.
    pub writable: Option<usize>,
    /// The servers of the group.
    pub servers: Vec<ListedServer>,
}

/// Whether two hosts are the same: equal without regard to ASCII case, or IPv6 addresses that name the same address.
#[must_use]
pub fn same_host(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
        || (a.contains(':') && matches!((a.parse::<Ipv6Addr>(), b.parse::<Ipv6Addr>()), (Ok(a), Ok(b)) if a == b))
}

/// Whether a host is one a URL can hold, an IPv6 address without its brackets and without a zone.
#[must_use]
pub fn is_host(host: &str) -> bool {
    if host.contains(':') {
        return host.parse::<Ipv6Addr>().is_ok();
    }
    !host.is_empty()
        && !host
            .chars()
            .any(|c| c.is_control() || is_white_space(c) || matches!(c, ',' | '/' | '?' | '#' | '@' | '[' | ']' | '%'))
}

impl ServerReport {
    /// Parses the whole body of a `ServerGroup` frame.
    pub fn parse(body: &[u8]) -> Result<Self> {
        Self::read(&mut Reader::new(body, "a ServerGroup"))
    }

    /// Reads the report that takes the rest of a body.
    pub(crate) fn read(r: &mut Reader<'_>) -> Result<Self> {
        let group = r.nonzero_guid("the group")?;
        let instance = r.array("the instance")?;
        let number = r.i64("the report's number")?;
        if number < 1 {
            return Err(r.fail(format_args!("its number {number} is below 1")));
        }
        let epoch = r.i64("the epoch")?;
        if epoch < 0 {
            return Err(r.fail(format_args!("its epoch {epoch} is negative")));
        }
        let revision = r.array("the list's revision")?;
        let bits = r.u8("the flags")?;
        let flags = ServerFlags::from_bits(bits)
            .ok_or_else(|| r.fail(format_args!("its flags 0x{bits:02x} hold one no release defines")))?;
        let staleness = r.u32("the staleness")?;
        let reason = Self::reason(r, flags)?;
        let own = r.u8("the server's own index")?;
        let writable = r.u8("the index of the server that takes writes")?;
        let count = usize::from(r.u8("the number of servers")?);
        if count > MAX_SERVERS {
            return Err(r.fail(format_args!("its {count} servers are more than {MAX_SERVERS}")));
        }
        let index = |byte: u8| match usize::from(byte) {
            255 => Ok(None),
            at if at < count => Ok(Some(at)),
            at => Err(r.fail(format_args!("it names the server {at} of {count}"))),
        };
        let (own, writable) = (index(own)?, index(writable)?);
        if flags.contains(ServerFlags::TAKES_WRITES) != (own.is_some() && own == writable) {
            return Err(r.fail("its flags and its indexes disagree on whether the server takes writes"));
        }
        if own.is_none() && flags.bits() & !ServerFlags::ANSWERS_OUTCOMES.bits() != 0 {
            return Err(r.fail("a server that is not in its own list serves something"));
        }
        let mut servers: Vec<ListedServer> = Vec::with_capacity(count);
        for _ in 0..count {
            let server = ListedServer::read(r)?;
            if servers.iter().any(|known| known.id == server.id) {
                return Err(r.fail(format_args!("it lists the server {:?} twice", server.id)));
            }
            if servers.iter().any(|known| known.port == server.port && same_host(&known.host, &server.host)) {
                return Err(r.fail(format_args!("it lists the address of {:?} twice", server.id)));
            }
            servers.push(server);
        }
        r.finish()?;
        Ok(Self {
            group,
            instance,
            number,
            epoch,
            revision,
            flags,
            staleness_ms: (staleness != u32::MAX).then_some(staleness),
            reason,
            own,
            writable,
            servers,
        })
    }

    fn reason(r: &mut Reader<'_>, flags: ServerFlags) -> Result<String> {
        let n = usize::from(r.u8("the reason's length")?);
        let reason = r.text(n, "the reason")?.to_owned();
        if n > 64
            || reason.bytes().next().is_some_and(|b| !b.is_ascii_uppercase())
            || !reason.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        {
            return Err(r.fail("its reason is not up to 64 of the letters A to Z, digits and _ behind a letter"));
        }
        if n > 0 && flags.contains(ServerFlags::TAKES_WRITES) {
            return Err(r.fail("it gives a reason beside the flag that says the server takes writes"));
        }
        Ok(reason)
    }

    /// The listed server that wrote the report, when it is in its list.
    #[must_use]
    pub fn own_server(&self) -> Option<&ListedServer> {
        self.own.and_then(|at| self.servers.get(at))
    }

    /// The listed server it believes takes writes.
    #[must_use]
    pub fn writable_server(&self) -> Option<&ListedServer> {
        self.writable.and_then(|at| self.servers.get(at))
    }

    /// Whether this report is newer than one read before it on the same connection: another start of the server's, or a
    /// higher number.
    pub(crate) fn follows(&self, before: &Self) -> bool {
        self.instance != before.instance || self.number > before.number
    }
}

impl ListedServer {
    fn read(r: &mut Reader<'_>) -> Result<Self> {
        let mut text = |what: &str, most: usize| -> Result<String> {
            let n = usize::from(r.u8(what)?);
            if n == 0 || n > most {
                return Err(r.fail(format_args!("{what} is {n}, outside 1 to {most}")));
            }
            Ok(r.text(n, what)?.to_owned())
        };
        let id = text("the length of a server's name", 64)?;
        let host = text("the length of a server's host", 255)?;
        if !is_host(&host) {
            return Err(r.fail(format_args!("the host {host:?} is none a URL can hold")));
        }
        let port = r.u16("a server's port")?;
        if port == 0 {
            return Err(r.fail("a server's port is 0"));
        }
        let fingerprint = if r.marker("the trust")? { Some(r.array("a server's fingerprint")?) } else { None };
        Ok(Self { id, host, port, fingerprint })
    }
}

/// How old the data of a declared read may be, and what it must have reached (`server-groups.md#declared-reads`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct DeclaredRead {
    /// The milliseconds the data may be behind, 0 for current data, at most [`MAX_STALENESS_MS`].
    pub max_staleness_ms: u32,
    /// The position the data must have reached, 0 or more, or `None`.
    pub min_position: Option<i64>,
}

impl DeclaredRead {
    /// Appends the two fields, refusing bounds the protocol cannot carry.
    pub(crate) fn encode(self, out: &mut Vec<u8>) -> std::result::Result<(), ValueError> {
        if self.max_staleness_ms > MAX_STALENESS_MS {
            return Err(ValueError::new(format!(
                "the data of a read may be up to {MAX_STALENESS_MS} ms behind, not {} ms",
                self.max_staleness_ms
            )));
        }
        if self.min_position.is_some_and(|p| p < 0) {
            return Err(ValueError::new("a position is 0 or more"));
        }
        out.extend_from_slice(&self.max_staleness_ms.to_le_bytes());
        out.extend_from_slice(&self.min_position.unwrap_or(-1).to_le_bytes());
        Ok(())
    }
}

/// A position of one database of one server group, which rises with its writes: a server whose data has reached it shows
/// every write up to it. An application passes its text on, such as to another process, and reads nothing from it:
///
/// ```text
/// 00000000-0000-4000-8000-000000000001:4711:shop
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Position {
    /// The group.
    pub group: Uuid,
    /// The number, 0 or more.
    pub value: i64,
    /// The database's name.
    pub database: String,
}

impl fmt::Display for Position {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}:{}", self.group, self.value, self.database)
    }
}

impl FromStr for Position {
    type Err = ValueError;

    /// Reads the text of a position, only as [`Display`](fmt::Display) writes it: the group in lower case with its
    /// hyphens, the digits without a leading zero, and the database's name, which may hold colons.
    fn from_str(text: &str) -> std::result::Result<Self, ValueError> {
        let read = || {
            let (group, rest) = text.split_once(':')?;
            let (value, database) = rest.split_once(':')?;
            let position = Self {
                group: group.parse::<Uuid>().ok().filter(|g| !g.is_nil())?,
                value: value.parse::<i64>().ok().filter(|v| *v >= 0)?,
                database: database.to_owned(),
            };
            (!database.is_empty() && position.to_string() == text).then_some(position)
        };
        read().ok_or_else(|| ValueError::new("the text is no position, which is a group, a number and a database"))
    }
}

/// The fault of a report where none was asked for.
pub(crate) fn unasked(what: &str) -> ProtocolError {
    ProtocolError::body(format!("{what} arrived on a session that did not ask for it"))
}
