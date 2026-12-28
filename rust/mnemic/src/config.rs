// SPDX-License-Identifier: Apache-2.0

//! How to reach a server, or several that hold the same data, as one user: what a connection URL names, and the options no URL carries.

use std::fmt;
use std::net::Ipv6Addr;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use mnemic_protocol::{
    Connect, Connection as Core, Features, MAX_SERVERS, SessionParameter, Uuid, order_session_parameters, same_name,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};

use crate::address::{Reads, ServerAddress, group_of, staleness_ms, staleness_of};
use crate::error::{Error, Result};
use crate::outcome::{AnswerHandler, StatementAnswer};
use crate::telemetry::Telemetry;

/// The port a server listens on unless its operator chose another.
pub const DEFAULT_PORT: u16 = 5150;
/// How long resolving the host and opening the TCP connection may take, by default (`conventions.md#defaults`).
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the TLS handshake may take, by default.
pub const DEFAULT_TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the `Connect`'s answer may take, by default: the server's own authentication deadline, after which it
/// closes a connection that has not authenticated.
pub const DEFAULT_CONNECT_ANSWER_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a connection may send nothing before it sends a Ping, by default.
pub const DEFAULT_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(20);
/// How long a cancelled request's answer may take before the connection is closed, by default.
pub const DEFAULT_CANCEL_GRACE: Duration = Duration::from_secs(5);
/// The bytes of rows a cancelled request may hold until its terminal frame says what they are, by default; past
/// them the connection closes and the request's outcome is unknown.
pub const DEFAULT_CANCELLED_ROWS_BYTES: usize = 1 << 20;
/// The bytes of rows a result holds unread before the connection stops reading the socket, by default.
pub const DEFAULT_ROW_BUFFER_BYTES: usize = 4 << 20;
/// How long a call may take to find a server that fits and to open a connection to it, by default
/// (`server-groups.md#timers`).
pub const DEFAULT_SELECT_TIMEOUT: Duration = Duration::from_secs(15);
/// The notifications a subscription holds unread before the connection stops reading the socket, by default.
pub const DEFAULT_SUBSCRIPTION_BUFFER: usize = 1024;

/// A server certificate's fingerprint, the one way a client names the key a server presents: the SHA-256 of the DER
/// bytes of the certificate's `tbsCertificate.subjectPublicKeyInfo`, as the certificate encodes them (RFC 7469, section
/// 2.4), which the server's startup log prints. It names the server's key rather than one certificate, so it holds
/// through every renewal over the same key, as an SSH host key does, and changes only when the server's operator
/// rotates to a new key. A fingerprint replaces the chain and host-name checks; the certificate must still lie within
/// its validity period (`conventions.md#certificate-fingerprints`).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct CertificateFingerprint([u8; 32]);

impl CertificateFingerprint {
    /// The fingerprint of these 32 bytes.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// The 32 bytes.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// The fingerprint of a certificate, as the client takes it from the certificate a server presents: the SHA-256 of
    /// the `subjectPublicKeyInfo` bytes its DER holds, found by walking the DER, never by re-encoding the key, which
    /// another library may write otherwise (`conformance.md#fingerprintsjson`).
    ///
    /// # Errors
    ///
    /// [`Error::Refused`] for DER that is no X.509 certificate whose `subjectPublicKeyInfo` can be found, and in a build
    /// without a TLS crypto provider, which has no SHA-256 to take it with.
    pub fn of_certificate(certificate: &CertificateDer<'_>) -> Result<Self> {
        crate::tls::fingerprint_of(certificate.as_ref())
    }
}

/// What a fingerprint is, which every refusal of text that is none says.
const FINGERPRINT_GRAMMAR: &str =
    "a certificate fingerprint is 64 hexadecimal digits, in either case, with an optional : between two pairs";

/// The bytes `text` names by the fingerprint grammar every client shares (`conventions.md#certificate-fingerprints`):
/// 64 hexadecimal digits in either case, with an optional `:` after a pair that another pair follows, and nothing
/// else, so a space, a leading or trailing `:`, two `:` in a row and a `:` inside a pair name none.
fn fingerprint_bytes(text: &str) -> Option<[u8; 32]> {
    let text = text.as_bytes();
    let mut out = [0u8; 32];
    let mut written = 0;
    let mut i = 0;
    while i < text.len() {
        let high = text.get(i).copied().and_then(hex)?;
        let low = text.get(i + 1).copied().and_then(hex)?;
        *out.get_mut(written)? = high << 4 | low;
        written += 1;
        i += 2;
        if text.get(i) == Some(&b':') {
            i += 1;
            if i == text.len() {
                return None;
            }
        }
    }
    (written == out.len()).then_some(out)
}

impl FromStr for CertificateFingerprint {
    type Err = Error;

    /// Reads a fingerprint by the grammar every client shares, in its options, a URL's `fingerprint` and a tool's
    /// `MNEMIC_TLS_FINGERPRINT` alike: 64 hexadecimal digits in either case, with an optional `:` between two pairs
    /// (`conventions.md#certificate-fingerprints`).
    fn from_str(text: &str) -> Result<Self> {
        fingerprint_bytes(text).map(Self).ok_or_else(|| Error::refused(FINGERPRINT_GRAMMAR))
    }
}

impl fmt::Display for CertificateFingerprint {
    /// The 64 uppercase hexadecimal digits, as the server's log prints them.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|b| write!(f, "{b:02X}"))
    }
}

impl fmt::Debug for CertificateFingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CertificateFingerprint({self})")
    }
}

fn hex(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

/// A client certificate chain and its private key, presented for mutual TLS.
#[derive(Debug)]
pub struct ClientCertificate {
    pub(crate) chain: Vec<CertificateDer<'static>>,
    pub(crate) key: PrivateKeyDer<'static>,
}

impl ClientCertificate {
    /// The chain, leaf first, and the leaf's private key.
    #[must_use]
    pub fn new(chain: Vec<CertificateDer<'static>>, key: PrivateKeyDer<'static>) -> Self {
        Self { chain, key }
    }

    /// Reads a PEM certificate chain, leaf first, and a PEM private key (PKCS#8, PKCS#1 or SEC1).
    pub fn from_pem(chain: &[u8], key: &[u8]) -> Result<Self> {
        use rustls::pki_types::pem::PemObject;
        let chain = CertificateDer::pem_slice_iter(chain)
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| Error::refused(format!("the client certificate chain is no PEM certificate list: {e}")))?;
        if chain.is_empty() {
            return Err(Error::refused("the client certificate chain holds no certificate"));
        }
        let key = PrivateKeyDer::from_pem_slice(key)
            .map_err(|e| Error::refused(format!("the client certificate's key is no PEM private key: {e}")))?;
        Ok(Self { chain, key })
    }
}

impl Clone for ClientCertificate {
    fn clone(&self) -> Self {
        Self { chain: self.chain.clone(), key: self.key.clone_key() }
    }
}

/// Which authorities a `tcps://` connection trusts its server's chain to: the operating system's trust store, or
/// authorities the application names. A certificate fingerprint replaces them all: a connection given one beside
/// authorities of the application's is refused ([`Config::check`]), and its verifier asks none.
#[derive(Clone, Debug, Default)]
pub(crate) enum Trust {
    /// The platform's verifier and trust store, through `rustls-platform-verifier`.
    #[default]
    Platform,
    /// These authorities, in place of the platform's.
    Roots(Arc<[CertificateDer<'static>]>),
    /// The platform's verifier and trust store, with these authorities besides.
    PlatformAnd(Arc<[CertificateDer<'static>]>),
}

/// What a URL, or the options, say of several servers that hold the same data; each `None` where it says nothing.
#[derive(Clone, Debug, Default)]
pub(crate) struct Servers {
    pub(crate) addresses: Vec<ServerAddress>,
    pub(crate) reads: Option<Reads>,
    pub(crate) staleness: Option<Duration>,
    pub(crate) direct: Option<bool>,
    pub(crate) group: Option<Uuid>,
}

/// What whoever chose the server of a connection sets for it, beside what the application configured.
#[derive(Clone, Debug)]
pub(crate) struct Opening {
    /// What its `Connect` asks for.
    pub(crate) features: Features,
    /// Whether it tells a [`Witness`](crate::session::Witness) what it reads.
    pub(crate) witnessed: bool,
    /// Whether its statements ask what became of their commits once its server told of a group.
    pub(crate) asks_outcomes: bool,
    /// While its server told of a group: how long a request awaits its answer before the client asks with a Ping whether
    /// the server is there, and how long nothing may arrive then.
    pub(crate) liveness: Option<(Duration, Duration)>,
    /// Whether the connect timeout bounds the TLS handshake too.
    pub(crate) together: bool,
    /// The fingerprint the server list names for this server, trusted beside the application's.
    pub(crate) told_fingerprint: Option<CertificateFingerprint>,
    /// Where the queries of a single connection go, which are declared reads unless it is the server that takes writes.
    pub(crate) reads: Reads,
    pub(crate) staleness: Option<Duration>,
}

impl Default for Opening {
    fn default() -> Self {
        Self {
            features: Features::READ,
            witnessed: false,
            asks_outcomes: false,
            liveness: None,
            together: false,
            told_fingerprint: None,
            reads: Reads::Writable,
            staleness: None,
        }
    }
}

/// How to reach a server, or several that hold the same data, as one user: what a connection URL names
/// (`connection.md#urls`), and the options no URL carries. [`Config::parse`] makes one from a URL; a connection copies what it needs and never changes it.
#[derive(Clone)]
pub struct Config {
    /// The address a connection opens: the first one given, or the one of the server a pool chose.
    pub(crate) host: String,
    pub(crate) port: u16,
    /// What the URL says of several servers, and what the options say of them.
    pub(crate) url_servers: Servers,
    pub(crate) servers: Servers,
    pub(crate) select_timeout: Duration,
    pub(crate) database: String,
    pub(crate) user: Option<String>,
    pub(crate) password: Option<String>,
    pub(crate) tls: bool,
    /// The session parameters a session starts with, the URL's `set.` parameters among them until the application gives
    /// another of the same name.
    pub(crate) session_parameters: Vec<SessionParameter>,
    /// The fingerprints the URL's `fingerprint` parameter names.
    pub(crate) url_fingerprints: Vec<CertificateFingerprint>,
    /// The fingerprints [`Config::with_certificate_fingerprints`] gave, which must name the URL's when it names any.
    pub(crate) fingerprints: Vec<CertificateFingerprint>,
    pub(crate) trust: Trust,
    pub(crate) client_certificate: Option<ClientCertificate>,
    pub(crate) connect_timeout: Duration,
    pub(crate) tls_handshake_timeout: Duration,
    pub(crate) connect_answer_timeout: Duration,
    pub(crate) heartbeat_interval: Option<Duration>,
    pub(crate) cancel_grace: Duration,
    pub(crate) cancelled_rows_bytes: usize,
    pub(crate) row_buffer_bytes: usize,
    pub(crate) subscription_buffer: usize,
    pub(crate) telemetry: Option<Arc<dyn Telemetry>>,
    pub(crate) statement_answered: Option<AnswerHandler>,
    pub(crate) unknown_commit_outcomes: bool,
    pub(crate) opening: Opening,
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("addresses", &self.addresses())
            .field("reads", &self.reads())
            .field("staleness", &self.staleness())
            .field("direct", &self.is_direct())
            .field("group", &self.group())
            .field("select_timeout", &self.select_timeout)
            .field("database", &self.database)
            .field("user", &self.user)
            .field("password", &"<redacted>")
            .field("tls", &self.tls)
            .field("session_parameters", &self.session_parameters.iter().map(|p| &p.name).collect::<Vec<_>>())
            .field("certificate_fingerprints", &self.certificate_fingerprints())
            .field("trust", &self.trust)
            .field("client_certificate", &self.client_certificate.as_ref().map(|_| "<set>"))
            .field("connect_timeout", &self.connect_timeout)
            .field("tls_handshake_timeout", &self.tls_handshake_timeout)
            .field("connect_answer_timeout", &self.connect_answer_timeout)
            .field("heartbeat_interval", &self.heartbeat_interval)
            .field("cancel_grace", &self.cancel_grace)
            .field("cancelled_rows_bytes", &self.cancelled_rows_bytes)
            .field("row_buffer_bytes", &self.row_buffer_bytes)
            .field("subscription_buffer", &self.subscription_buffer)
            .field("telemetry", &self.telemetry.as_ref().map(|_| "<set>"))
            .field("statement_answered", &self.statement_answered.as_ref().map(|_| "<set>"))
            .field("unknown_commit_outcomes", &self.unknown_commit_outcomes)
            .finish_non_exhaustive()
    }
}

/// The refusal of a URL that breaks `rule`, named as the conformance kit's `urls.json` names it. The reason quotes
/// nothing of the URL: a `/` or a `?` in a password that was not percent-encoded puts the rest of the password where a
/// host, a port or a parameter is read.
fn refuse<T>(rule: &'static str, reason: impl fmt::Display) -> Result<T> {
    Err(Error::Refused(crate::error::Refusal {
        message: format!("the connection URL is refused: {reason}"),
        rule: Some(rule),
    }))
}

/// Reads `%` and two hexadecimal digits as one byte and every other character as its own UTF-8, refusing a `%`
/// that two digits do not follow and bytes that are not strict UTF-8.
fn percent_decode(text: &str, what: &str) -> Result<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'%' {
            out.push(bytes[i]);
            i += 1;
            continue;
        }
        match (bytes.get(i + 1).copied().and_then(hex), bytes.get(i + 2).copied().and_then(hex)) {
            (Some(high), Some(low)) => out.push(high << 4 | low),
            _ => {
                return refuse(
                    "percent",
                    format!("its {what} holds a % that two hexadecimal digits do not follow; write a % as %25"),
                );
            }
        }
        i += 3;
    }
    String::from_utf8(out).or_else(|_| refuse("utf8", format!("its {what} does not decode to strict UTF-8")))
}

/// The host and the port of a URL's authority after its user information: a host name, an IPv4 address or a
/// bracketed IPv6 address, and an optional `:port`, 5150 without one.
fn host_and_port(host_port: &str) -> Result<(&str, u16)> {
    let (host, port_text) = if let Some(bracketed) = host_port.strip_prefix('[') {
        let Some((host, after)) = bracketed.split_once(']') else {
            return refuse("ipv6", "its bracketed host has no closing ]");
        };
        if host.contains('%') || host.parse::<Ipv6Addr>().is_err() {
            return refuse("ipv6", "its bracketed host is no IPv6 address without a zone");
        }
        let port = match after {
            "" => None,
            _ => match after.strip_prefix(':') {
                Some(port) => Some(port),
                None => return refuse("host", "its bracketed host is followed by something other than a port"),
            },
        };
        (host, port)
    } else {
        let (host, port) = match host_port.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (host_port, None),
        };
        if host.contains(['[', ']', '%']) {
            return refuse("host", "a host of it holds a character no host does; an IPv6 address goes in brackets");
        }
        (host, port)
    };
    if host.is_empty() {
        return refuse("host", "it names no host");
    }
    let port = match port_text {
        None => DEFAULT_PORT,
        Some(text) => {
            let valid = (1..=5).contains(&text.len()) && text.bytes().all(|c| c.is_ascii_digit());
            match text.parse::<u16>() {
                Ok(port) if valid && port >= 1 => port,
                _ => return refuse("port", "a port of it is not 1 to 5 digits naming 1 to 65535"),
            }
        }
    };
    Ok((host, port))
}

/// The addresses of a URL's authority after its user information, separated by commas: 1 to 64, none given twice.
fn addresses_of(text: &str) -> Result<Vec<ServerAddress>> {
    let mut addresses: Vec<ServerAddress> = Vec::new();
    for part in text.split(',') {
        let (host, port) = host_and_port(part)?;
        let address = ServerAddress::new(host, port);
        if addresses.len() == MAX_SERVERS {
            return refuse("address", format!("it names more than {MAX_SERVERS} addresses"));
        }
        if addresses.iter().any(|known| known.same(&address)) {
            return refuse("address", "it names an address twice");
        }
        addresses.push(address);
    }
    Ok(addresses)
}

/// What a URL's query names.
#[derive(Default)]
struct Query {
    fingerprints: Vec<CertificateFingerprint>,
    session_parameters: Vec<SessionParameter>,
    reads: Option<Reads>,
    staleness: Option<Duration>,
    direct: Option<bool>,
    group: Option<Uuid>,
}

/// The parameters a query names at most once, as written, beside those that begin with `set.`.
const PARAMETERS: [&str; 5] = ["fingerprint", "reads", "staleness", "direct", "group"];

/// What a URL's query names, the text after its `?`: the session parameters whose names follow `set.`, and each of the
/// [`PARAMETERS`] at most once, `fingerprint` on a `tcps://` URL alone; every name as written in lower case, and only
/// session parameters and fingerprints percent-decoded. A query of anything else is refused by its rule.
fn read_query(query: &str, tls: bool, addresses: usize) -> Result<Query> {
    let mut read = Query::default();
    let mut given_parameters = Vec::new();
    let mut seen: Vec<&str> = Vec::new();
    for parameter in query.split('&') {
        let (name, given) = parameter.split_once('=').unwrap_or((parameter, ""));
        if let Some(name) = name.strip_prefix("set.") {
            if !parameter.contains('=') {
                return refuse(
                    "set",
                    "its query holds a set. parameter without a value; write it as set.<name>=<value>",
                );
            }
            given_parameters.push(SessionParameter::new(
                percent_decode(name, "session parameter's name")?,
                percent_decode(given, "session parameter's value")?,
            ));
            continue;
        }
        if !PARAMETERS.contains(&name) {
            return refuse(
                "query",
                "its query holds a parameter that is none of fingerprint, reads, staleness, direct, group and those that \
                 begin with set.; percent-encode a ? in a name as %3F",
            );
        }
        if seen.contains(&name) {
            return refuse("duplicate", "its query names a parameter other than a set. one more than once");
        }
        seen.push(name);
        match name {
            "fingerprint" if !tls => {
                return refuse(
                    "tls",
                    "it names a certificate fingerprint on a tcp:// URL, which has no TLS to check it",
                );
            }
            "fingerprint" => read.fingerprints = read_fingerprints(given, addresses)?,
            "reads" => match given.parse() {
                Ok(reads) => read.reads = Some(reads),
                Err(_) => {
                    return refuse(
                        "reads",
                        "its reads is none of writable, prefer-writable, read-only, prefer-read-only and nearest",
                    );
                }
            },
            "staleness" => match staleness_of(given) {
                Some(age) => read.staleness = Some(age),
                None => {
                    return refuse("staleness", "its staleness is not 1 to 9 digits and ms, s, m or h, from 1ms to 1h");
                }
            },
            "direct" => match given {
                "true" if addresses > 1 => {
                    return refuse("direct", "its direct=true stays on one address, and it names several");
                }
                "true" => read.direct = Some(true),
                "false" => read.direct = Some(false),
                _ => return refuse("direct", "its direct is neither true nor false"),
            },
            _ => match group_of(given) {
                Some(group) => read.group = Some(group),
                None => return refuse("group", "its group is no GUID written 8-4-4-4-12, or one of zeros alone"),
            },
        }
    }
    read.session_parameters = match order_session_parameters(&given_parameters) {
        Ok(ordered) => ordered,
        Err(_) => {
            return refuse(
                "set",
                "its session parameters are more than 64, name one twice, or hold a name or a value no server takes",
            );
        }
    };
    Ok(read)
}

/// The fingerprints a URL's `fingerprint` names, separated by commas once decoded: one, and up to 64 different ones
/// beside several addresses.
fn read_fingerprints(value: &str, addresses: usize) -> Result<Vec<CertificateFingerprint>> {
    let decoded = percent_decode(value, "fingerprint")?;
    let mut fingerprints = Vec::new();
    for text in decoded.split(',') {
        let Some(bytes) = fingerprint_bytes(text) else {
            return refuse("fingerprint", format!("its fingerprint is no fingerprint: {FINGERPRINT_GRAMMAR}"));
        };
        fingerprints.push(CertificateFingerprint(bytes));
    }
    if let Err(reason) = check_fingerprints(&fingerprints, addresses) {
        return refuse("fingerprint", reason);
    }
    Ok(fingerprints)
}

/// Refuses fingerprints no client takes together: several for one address, more than 64, or one twice.
fn check_fingerprints(fingerprints: &[CertificateFingerprint], addresses: usize) -> std::result::Result<(), String> {
    if fingerprints.len() > 1 && addresses < 2 {
        return Err("several certificate fingerprints stand beside one address, whose server has one".to_owned());
    }
    if fingerprints.len() > MAX_SERVERS {
        return Err(format!("more than {MAX_SERVERS} certificate fingerprints are given"));
    }
    if fingerprints.iter().enumerate().any(|(i, one)| fingerprints[..i].contains(one)) {
        return Err("a certificate fingerprint is given twice".to_owned());
    }
    Ok(())
}

/// Refuses a setting the URL and an option give otherwise, as a fingerprint given twice is refused.
fn agree<T: PartialEq>(url: Option<&T>, option: Option<&T>, what: &str) -> Result<()> {
    match (url, option) {
        (Some(url), Some(option)) if url != option => Err(Error::refused(format!(
            "the URL and the options give different values of {what}: give one of them, or the same in both"
        ))),
        _ => Ok(()),
    }
}

/// Whether two lists hold the same things, in any order.
fn same_items<T>(a: &[T], b: &[T], same: impl Fn(&T, &T) -> bool) -> bool {
    a.len() == b.len() && a.iter().all(|x| b.iter().any(|y| same(x, y)))
}

impl Config {
    /// Reads a connection URL by the grammar every client shares (`connection.md#urls`):
    ///
    /// ```text
    /// tcps://user:password@host:port/database?fingerprint=<fingerprint>&set.<name>=<value>
    /// tcps://user:password@host1:port,host2:port/database?reads=<reads>&staleness=<age>&direct=<bool>&group=<guid>
    /// ```
    ///
    /// The scheme is `tcps`, for TLS, or `tcp`, in any case; the port is 5150 when the URL names none; the host may
    /// be an IPv6 address in brackets, in any text form of RFC 4291 and without a zone; the user name, never empty,
    /// the password and the database are percent-decoded to strict UTF-8; an empty path or a lone `/` opens a
    /// server-level connection. On either scheme, each query parameter `set.<name>` gives a
    /// [session parameter](Self::with_session_parameter), both percent-decoded, and refused as the kit's rule `set` where
    /// no server takes it. On a `tcps://` URL, the one query parameter `fingerprint` names the server
    /// certificate's [fingerprint](CertificateFingerprint), percent-decoded, which the connection trusts the server by
    /// ([`certificate_fingerprint`](Self::certificate_fingerprint)).
    ///
    /// A URL may name up to 64 addresses of servers that hold the same data, separated by commas, and then as many
    /// fingerprints, one of which each server's certificate must have. The parameters `reads`, `staleness`, `direct` and
    /// `group` are those of [`with_reads`](Self::with_reads), [`with_staleness`](Self::with_staleness),
    /// [`with_direct`](Self::with_direct) and [`with_group`](Self::with_group), read as written.
    ///
    /// A fragment, any other parameter, one given twice or whose value its grammar refuses, a fingerprint on a `tcp://`
    /// URL, an address given twice, a second path segment, a second `@`, an empty user name, a malformed
    /// percent-encoding, decoded text that is not UTF-8, an empty host, a bracketed host that is no IPv6 address or
    /// names a zone, an empty `:port` and a port outside 1 to 65535 are refused, each refusal naming its rule as the
    /// kit's `urls.json` does ([`Refusal::rule`](crate::Refusal::rule)), and none quoting the URL.
    pub fn parse(url: &str) -> Result<Self> {
        let Some((scheme, rest)) = url.split_once("://") else {
            return refuse(
                "scheme",
                "it is no URL such as tcps://user:password@host:5150/database, whose scheme is tcps or tcp",
            );
        };
        let tls = if scheme.eq_ignore_ascii_case("tcps") {
            true
        } else if scheme.eq_ignore_ascii_case("tcp") {
            false
        } else {
            return refuse("scheme", "its scheme is neither tcps nor tcp");
        };
        if rest.contains('#') {
            return refuse("fragment", "it has a fragment, which names nothing; percent-encode a # in a name as %23");
        }
        let (rest, query) = match rest.split_once('?') {
            Some((rest, query)) => (rest, Some(query)),
            None => (rest, None),
        };
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        if path.contains('/') {
            return refuse("path", "it has more than one path segment; percent-encode a / in a database name as %2F");
        }
        if authority.matches('@').count() > 1 {
            return refuse("at", "it has a second @; percent-encode an @ in the user information as %40");
        }
        let (userinfo, host_port) = match authority.split_once('@') {
            Some((userinfo, host_port)) => (Some(userinfo), host_port),
            None => (None, authority),
        };
        let addresses = addresses_of(host_port)?;
        let (user, password) = match userinfo {
            Some(userinfo) => {
                let (user, password) = match userinfo.split_once(':') {
                    Some((user, password)) => (user, Some(password)),
                    None => (userinfo, None),
                };
                if user.is_empty() {
                    return refuse("user", "its user information names no user; leave it out, or name the user");
                }
                let password = password.map(|p| percent_decode(p, "password")).transpose()?;
                (Some(percent_decode(user, "user name")?), password)
            }
            None => (None, None),
        };
        let database = percent_decode(path, "database")?;
        let query = query.map_or_else(|| Ok(Query::default()), |query| read_query(query, tls, addresses.len()))?;
        let Some(ServerAddress { host, port }) = addresses.first().cloned() else {
            return refuse("host", "it names no host");
        };
        Ok(Self {
            host,
            port,
            url_servers: Servers {
                addresses,
                reads: query.reads,
                staleness: query.staleness,
                direct: query.direct,
                group: query.group,
            },
            servers: Servers::default(),
            select_timeout: DEFAULT_SELECT_TIMEOUT,
            database,
            user,
            password,
            tls,
            session_parameters: query.session_parameters,
            url_fingerprints: query.fingerprints,
            fingerprints: Vec::new(),
            trust: Trust::Platform,
            client_certificate: None,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            tls_handshake_timeout: DEFAULT_TLS_HANDSHAKE_TIMEOUT,
            connect_answer_timeout: DEFAULT_CONNECT_ANSWER_TIMEOUT,
            heartbeat_interval: Some(DEFAULT_HEARTBEAT_INTERVAL),
            cancel_grace: DEFAULT_CANCEL_GRACE,
            cancelled_rows_bytes: DEFAULT_CANCELLED_ROWS_BYTES,
            row_buffer_bytes: DEFAULT_ROW_BUFFER_BYTES,
            subscription_buffer: DEFAULT_SUBSCRIPTION_BUFFER,
            telemetry: None,
            statement_answered: None,
            unknown_commit_outcomes: false,
            opening: Opening::default(),
        })
    }

    /// The scheme, `tcp` or `tcps`, in lower case.
    #[must_use]
    pub fn scheme(&self) -> &'static str {
        if self.tls { "tcps" } else { "tcp" }
    }

    /// The host name, IPv4 address or IPv6 address (without brackets) of the first address.
    #[must_use]
    pub fn host(&self) -> &str {
        &self.host
    }

    /// The port of the first address.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The addresses a client begins at: those [`with_addresses`](Self::with_addresses) gave, or else the URL's.
    #[must_use]
    pub fn addresses(&self) -> &[ServerAddress] {
        if self.servers.addresses.is_empty() { &self.url_servers.addresses } else { &self.servers.addresses }
    }

    /// Which server a declared read goes to ([`with_reads`](Self::with_reads)).
    #[must_use]
    pub fn reads(&self) -> Reads {
        self.servers.reads.or(self.url_servers.reads).unwrap_or_default()
    }

    /// How old the data of a declared read may be, `None` for current data ([`with_staleness`](Self::with_staleness)).
    #[must_use]
    pub fn staleness(&self) -> Option<Duration> {
        self.servers.staleness.or(self.url_servers.staleness)
    }

    /// Whether the client stays on the one address given ([`with_direct`](Self::with_direct)).
    #[must_use]
    pub fn is_direct(&self) -> bool {
        self.servers.direct.or(self.url_servers.direct).unwrap_or_default()
    }

    /// The only server group the client accepts ([`with_group`](Self::with_group)).
    #[must_use]
    pub fn group(&self) -> Option<Uuid> {
        self.servers.group.or(self.url_servers.group)
    }

    /// The database the URL names, as it decodes it, white space around a name included; empty or only white space for
    /// a server-level connection ([`is_server_level`](Self::is_server_level)).
    #[must_use]
    pub fn database(&self) -> &str {
        &self.database
    }

    /// Whether the connection is a server-level one: its database is blank, empty or only characters of Unicode's
    /// `White_Space` set (`framing.md#white-space`), a no-break space or an ideographic space alone included.
    #[must_use]
    pub fn is_server_level(&self) -> bool {
        mnemic_protocol::is_blank(&self.database)
    }

    /// The user name the `Connect` carries; `None` when the URL named none and none was given.
    #[must_use]
    pub fn user(&self) -> Option<&str> {
        self.user.as_deref()
    }

    /// The password the `Connect` carries; `None` when the URL's user information has no `:` and none was given.
    #[must_use]
    pub fn password(&self) -> Option<&str> {
        self.password.as_deref()
    }

    /// Whether the connection runs over TLS, as `tcps://` asks.
    #[must_use]
    pub fn is_tls(&self) -> bool {
        self.tls
    }

    /// The configuration of a connection to the server at `address` alone, which the application's was checked for.
    pub(crate) fn at(&self, address: &ServerAddress, opening: Opening) -> Self {
        Self { host: address.host.clone(), port: address.port, opening, ..self.clone() }
    }

    /// Every fingerprint the certificate of the server this connection opens may have.
    pub(crate) fn trusted_fingerprints(&self) -> Vec<CertificateFingerprint> {
        let mut trusted = self.certificate_fingerprints().to_vec();
        // Without one of the application's, authorities vouch for the certificates, and a told one says nothing.
        if let Some(told) = self.opening.told_fingerprint.filter(|told| !trusted.is_empty() && !trusted.contains(told))
        {
            trusted.push(told);
        }
        trusted
    }

    /// The `Connect` the configuration sends, which asks for every feature the client reads.
    pub(crate) fn connect(&self) -> Connect {
        Connect {
            parameters: self.session_parameters.clone(),
            features: self.opening.features,
            ..Connect::new(
                self.database.as_str(),
                self.user.as_deref().unwrap_or(""),
                self.password.as_deref().unwrap_or(""),
            )
        }
    }

    /// Begins at these addresses, 1 to 64 of servers that hold the same data, all reached with the same user, password,
    /// database and scheme. One that answers is enough, since a server tells the client of the others. The URL's address
    /// must be the first of them, and a URL that names several must name the same ones.
    #[must_use]
    pub fn with_addresses<I>(mut self, addresses: I) -> Self
    where
        I: IntoIterator,
        I::Item: Into<ServerAddress>,
    {
        self.servers.addresses = addresses.into_iter().map(Into::into).collect();
        self
    }

    /// Which server a pool sends its queries to; the one that takes writes by default. A query sent elsewhere is a
    /// *declared read*, which the server refuses when it writes ([`Reads`]). A
    /// [statement](crate::Statement::with_reads) may ask otherwise.
    #[must_use]
    pub fn with_reads(mut self, reads: Reads) -> Self {
        self.servers.reads = Some(reads);
        self
    }

    /// How old the data of a declared read may be, from 1 ms to 1 hour in whole milliseconds. Without it a declared read
    /// is current wherever it runs: the server waits until its data is.
    #[must_use]
    pub fn with_staleness(mut self, age: Duration) -> Self {
        self.servers.staleness = Some(age);
        self
    }

    /// Stays on the one address given, whatever group its server belongs to; off by default.
    #[must_use]
    pub fn with_direct(mut self, direct: bool) -> Self {
        self.servers.direct = Some(direct);
        self
    }

    /// Refuses the servers of any other server group than this one. Without it, a client keeps the first group it finds.
    #[must_use]
    pub fn with_group(mut self, group: Uuid) -> Self {
        self.servers.group = Some(group);
        self
    }

    /// Bounds how long a call may take to find a server that fits and to open a connection to it; 15 seconds by default.
    #[must_use]
    pub fn with_select_timeout(mut self, timeout: Duration) -> Self {
        self.select_timeout = timeout;
        self
    }

    /// The same server and user, bound to `database`; empty or white space opens a server-level connection.
    #[must_use]
    pub fn with_database(mut self, database: impl Into<String>) -> Self {
        self.database = database.into();
        self
    }

    /// The credentials the `Connect` carries, in place of the URL's.
    #[must_use]
    pub fn with_credentials(mut self, user: impl Into<String>, password: impl Into<String>) -> Self {
        self.user = Some(user.into());
        self.password = Some(password.into());
        self
    }

    /// Starts every session with this value of a session parameter, as a `SET` would give it, which `SET` overrides and a
    /// reset, a pool's included, returns to; in place of a parameter of the same name, whose case makes no difference, the
    /// URL's among them. A database that does not have the parameter, or refuses its value, fails the connect. It is never
    /// a credential: `SHOW` reports its value.
    #[must_use]
    pub fn with_session_parameter(self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.with(SessionParameter::new(name, value))
    }

    /// Starts every session with this value of a session parameter as
    /// [`with_session_parameter`](Self::with_session_parameter) does, and without it where the database does not have it
    /// or refuses its value, or the server predates session parameters at connect.
    #[must_use]
    pub fn with_optional_session_parameter(self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.with(SessionParameter::optional(name, value))
    }

    fn with(mut self, parameter: SessionParameter) -> Self {
        self.session_parameters.retain(|given| !same_name(&given.name, &parameter.name));
        self.session_parameters.push(parameter);
        self
    }

    /// The session parameters every session starts with, those of the URL's `set.` parameters among them.
    #[must_use]
    pub fn session_parameters(&self) -> &[SessionParameter] {
        &self.session_parameters
    }

    /// Trusts the server whose certificate has this fingerprint, in place of the chain and host-name checks
    /// (`conventions.md#certificate-fingerprints`): the client accepts the certificate whose fingerprint it is, and no
    /// other, while it lies within its validity period. A URL that names a fingerprint too must name the same bytes, in
    /// any spelling, and neither stands beside root certificates, which a fingerprint replaces: the connection is
    /// refused before a socket opens otherwise.
    #[must_use]
    pub fn with_certificate_fingerprint(mut self, fingerprint: CertificateFingerprint) -> Self {
        self.fingerprints = vec![fingerprint];
        self
    }

    /// Trusts the servers of several addresses, each of whose certificates must have one of these fingerprints, up to 64
    /// different ones, as [`with_certificate_fingerprint`](Self::with_certificate_fingerprint) trusts one. A client given
    /// one also trusts, for each server alone, the one a server it trusts names for it, so one is enough for a group.
    #[must_use]
    pub fn with_certificate_fingerprints(
        mut self,
        fingerprints: impl IntoIterator<Item = CertificateFingerprint>,
    ) -> Self {
        self.fingerprints = fingerprints.into_iter().collect();
        self
    }

    /// The fingerprint the connection trusts its server by: the one
    /// [`with_certificate_fingerprint`](Self::with_certificate_fingerprint) gave, or else the URL's `fingerprint`;
    /// `None` when it trusts authorities, and the first of several.
    #[must_use]
    pub fn certificate_fingerprint(&self) -> Option<&CertificateFingerprint> {
        self.certificate_fingerprints().first()
    }

    /// Every fingerprint a server's certificate may have; empty when the connection trusts authorities.
    #[must_use]
    pub fn certificate_fingerprints(&self) -> &[CertificateFingerprint] {
        if self.fingerprints.is_empty() { &self.url_fingerprints } else { &self.fingerprints }
    }

    /// Trusts these certificate authorities in place of the operating system's trust store; a certificate fingerprint
    /// replaces them, so a connection given both is refused before a socket opens.
    #[must_use]
    pub fn with_root_certificates(mut self, roots: impl IntoIterator<Item = CertificateDer<'static>>) -> Self {
        self.trust = Trust::Roots(roots.into_iter().collect());
        self
    }

    /// Trusts these certificate authorities besides the operating system's, through the platform's verifier; a
    /// certificate fingerprint replaces them, so a connection given both is refused before a socket opens.
    #[must_use]
    pub fn with_extra_root_certificates(mut self, roots: impl IntoIterator<Item = CertificateDer<'static>>) -> Self {
        self.trust = Trust::PlatformAnd(roots.into_iter().collect());
        self
    }

    /// Presents this certificate for mutual TLS.
    #[must_use]
    pub fn with_client_certificate(mut self, certificate: ClientCertificate) -> Self {
        self.client_certificate = Some(certificate);
        self
    }

    /// Bounds resolving the host and opening the TCP connection, every address tried within it; 5 seconds by
    /// default.
    #[must_use]
    pub fn with_connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = timeout;
        self
    }

    /// Bounds the TLS handshake; 10 seconds by default.
    #[must_use]
    pub fn with_tls_handshake_timeout(mut self, timeout: Duration) -> Self {
        self.tls_handshake_timeout = timeout;
        self
    }

    /// Bounds the wait for the `Connect`'s answer; 30 seconds by default, the server's own authentication deadline.
    #[must_use]
    pub fn with_connect_answer_timeout(mut self, timeout: Duration) -> Self {
        self.connect_answer_timeout = timeout;
        self
    }

    /// Bounds the bytes of rows a cancelled request holds until its terminal frame says whether they are its
    /// outcome; past them the connection closes and the request's outcome is unknown. 1 MiB by default.
    #[must_use]
    pub fn with_cancelled_rows_bytes(mut self, bytes: usize) -> Self {
        self.cancelled_rows_bytes = bytes;
        self
    }

    /// Sends a Ping after this long without sending anything, which keeps an idle connection inside the server's
    /// keep-alive timeout; 20 seconds by default, and `None` turns the heartbeat off.
    #[must_use]
    pub fn with_heartbeat_interval(mut self, interval: Option<Duration>) -> Self {
        self.heartbeat_interval = interval;
        self
    }

    /// Bounds how long a cancelled request's answer may take before the connection is closed, since then nothing
    /// tells what the statement did; 5 seconds by default.
    #[must_use]
    pub fn with_cancel_grace(mut self, grace: Duration) -> Self {
        self.cancel_grace = grace;
        self
    }

    /// Bounds the bytes of rows a result holds unread before the connection stops reading the socket, which makes
    /// the server wait for a slow reader; 4 MiB by default. One row always fits.
    #[must_use]
    pub fn with_row_buffer_bytes(mut self, bytes: usize) -> Self {
        self.row_buffer_bytes = bytes;
        self
    }

    /// Bounds the notifications a subscription holds unread before the connection stops reading the socket, its
    /// other answers with it, until the application reads; 1,024 by default.
    #[must_use]
    pub fn with_subscription_buffer(mut self, notifications: usize) -> Self {
        self.subscription_buffer = notifications;
        self
    }

    /// Reports every statement and batch of the connections made with this configuration, and the pools made from
    /// it, to `telemetry`, such as `mnemic_opentelemetry::OpenTelemetry`; without one, nothing is recorded.
    #[must_use]
    pub fn with_telemetry(mut self, telemetry: impl Telemetry) -> Self {
        self.telemetry = Some(Arc::new(telemetry));
        self
    }

    /// The telemetry the connections report to.
    #[must_use]
    pub fn telemetry(&self) -> Option<&Arc<dyn Telemetry>> {
        self.telemetry.as_ref()
    }

    /// Hands `handler` each statement's answer as the connection reads it, before its caller sees it end, with the values
    /// the server's plugins set on it. The statements a transaction, a batch and a subscription send are among them; one
    /// whose connection ended before its answer is not. The connections of a pool call it side by side, each where it
    /// reads, so it returns at once. What it panics with is dropped, and a statement it sends on the connection that calls
    /// it is refused. In the blocking API, a call whose timeout passes stops waiting for it.
    #[must_use]
    pub fn with_statement_answered(mut self, handler: impl Fn(&StatementAnswer) + Send + Sync + 'static) -> Self {
        self.statement_answered = Some(AnswerHandler(Arc::new(handler)));
        self
    }

    /// Reports a `COMMIT`, and a statement sent on its own, that was written and never answered as an
    /// [`Error::TransactionOutcomeUnknown`] naming the transaction that may have committed, in place of the connection's
    /// failure, which is its cause; not by default. Every request then asks for its commit's outcome, and a statement sent
    /// on its own names the transaction it commits in, which servers of the 1.0 releases refuse with `MALFORMED_REQUEST`.
    /// A read is reported so too, since the client never reads a statement's text.
    #[must_use]
    pub fn with_unknown_commit_outcomes(mut self, report: bool) -> Self {
        self.unknown_commit_outcomes = report;
        self
    }

    /// Refuses, before any socket opens, what the connection could not do as asked.
    pub(crate) fn check(&self) -> Result<()> {
        let authorities = !matches!(self.trust, Trust::Platform);
        let fingerprint = self.certificate_fingerprint();
        if !self.tls && (authorities || fingerprint.is_some() || self.client_certificate.is_some()) {
            return Err(Error::refused(
                "TLS options were given for a tcp:// connection, which sends no TLS; use tcps://",
            ));
        }
        let (url, option) = (&self.url_fingerprints, &self.fingerprints);
        if !url.is_empty() && !option.is_empty() && !same_items(url, option, PartialEq::eq) {
            let named =
                |given: &[CertificateFingerprint]| given.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ");
            return Err(Error::refused(format!(
                "the URL's certificate fingerprint {} and the one with_certificate_fingerprint gave, {}, name different \
                 keys: give one of them, or the same in both",
                named(url),
                named(option)
            )));
        }
        check_fingerprints(self.certificate_fingerprints(), self.addresses().len()).map_err(Error::refused)?;
        if fingerprint.is_some() && authorities {
            return Err(Error::refused(
                "a certificate fingerprint and root certificates would each decide alone which certificate to trust: \
                 give one of them",
            ));
        }
        if self.connect_timeout.is_zero()
            || self.tls_handshake_timeout.is_zero()
            || self.connect_answer_timeout.is_zero()
        {
            return Err(Error::refused("the connect, TLS handshake and connect answer timeouts are positive"));
        }
        if self.heartbeat_interval.is_some_and(|d| d.is_zero()) {
            return Err(Error::refused("the heartbeat interval is positive; None turns it off"));
        }
        if self.cancel_grace.is_zero() {
            return Err(Error::refused("the cancellation grace is positive"));
        }
        if self.subscription_buffer == 0 {
            return Err(Error::refused("a subscription holds at least one notification unread"));
        }
        self.check_servers()?;
        Core::check(&self.connect()).map_err(|e| Error::refused(e.to_string()))?;
        Ok(())
    }

    /// Refuses what the URL and the options say of several servers where they disagree, or where no client can do it.
    fn check_servers(&self) -> Result<()> {
        let (url, option) = (&self.url_servers, &self.servers);
        agree(url.reads.as_ref(), option.reads.as_ref(), "reads")?;
        agree(url.staleness.as_ref(), option.staleness.as_ref(), "the staleness")?;
        agree(url.direct.as_ref(), option.direct.as_ref(), "direct")?;
        agree(url.group.as_ref(), option.group.as_ref(), "the group")?;
        let addresses = self.addresses();
        addresses.iter().try_for_each(ServerAddress::check)?;
        if addresses.len() > MAX_SERVERS {
            return Err(Error::refused(format!("a client is given at most {MAX_SERVERS} addresses")));
        }
        if addresses.iter().enumerate().any(|(i, one)| addresses[..i].iter().any(|known| known.same(one))) {
            return Err(Error::refused("an address is given twice"));
        }
        let agrees = match (url.addresses.as_slice(), option.addresses.as_slice()) {
            (_, []) => true,
            ([one], [first, ..]) => one.same(first),
            (url, option) => same_items(url, option, ServerAddress::same),
        };
        if !agrees {
            return Err(Error::refused(
                "the URL and with_addresses give different addresses: the URL names the first of them, or the same ones",
            ));
        }
        if self.is_direct() && addresses.len() > 1 {
            return Err(Error::refused("direct stays on one address, and several are given"));
        }
        if self.staleness().is_some_and(|age| staleness_ms(age).is_none()) {
            return Err(Error::refused("the staleness lies from 1 ms to 1 hour"));
        }
        if self.group().is_some_and(|group| group.is_nil()) {
            return Err(Error::refused("the group is not the all-zero GUID"));
        }
        if self.select_timeout.is_zero() {
            return Err(Error::refused("the time to choose a server is positive"));
        }
        Ok(())
    }
}

/// Turns Nagle's algorithm off, as requests and answers are many small writes, and TCP keepalive on.
pub(crate) fn tune(socket: &socket2::SockRef<'_>) {
    let _ = socket.set_tcp_nodelay(true);
    let _ = socket.set_tcp_keepalive(&socket2::TcpKeepalive::new().with_time(Duration::from_secs(60)));
}

/// Has the system take only as many bytes as leave soon. It would take megabytes of a long statement otherwise, and the time
/// for a Pong would pass while they wait for a slow line. A connection asks for it once it counts its server's silence.
pub(crate) fn hold_little_unsent(socket: &socket2::SockRef<'_>) {
    #[cfg(any(target_os = "android", target_os = "linux"))]
    let _ = socket.set_tcp_notsent_lowat(128 * 1024);
    #[cfg(not(any(target_os = "android", target_os = "linux")))]
    bound_send_buffer(socket);
}

/// The bound of the other systems. macOS has `TCP_NOTSENT_LOWAT` too, but a write there does not heed it. The send buffer also
/// holds what is on its way, so no more than its size leaves in a round trip.
#[cfg(any(test, not(any(target_os = "android", target_os = "linux"))))]
fn bound_send_buffer(socket: &socket2::SockRef<'_>) {
    let _ = socket.set_send_buffer_size(128 * 1024);
}

impl FromStr for Config {
    type Err = Error;

    fn from_str(url: &str) -> Result<Self> {
        Self::parse(url)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Both ways to bound it, the one of this system and the one of those that have only the send buffer.
    #[test]
    fn the_system_takes_little_that_has_not_left() {
        use std::io::{ErrorKind, Write};
        let taken = |bound: &dyn Fn(&socket2::SockRef<'_>)| {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            socket2::SockRef::from(&listener).set_recv_buffer_size(64 * 1024).unwrap();
            let mut socket = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            // Its server accepts and reads nothing.
            let _accepted = listener.accept().unwrap();
            bound(&socket2::SockRef::from(&socket));
            socket.set_nonblocking(true).unwrap();
            let (piece, mut taken) = (vec![0; 64 * 1024], 0);
            let mut full = 0;
            while full < 20 {
                match socket.write(&piece) {
                    Ok(n) => (taken, full) = (taken + n, 0),
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        full += 1;
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => panic!("{e}"),
                }
            }
            taken
        };
        for (way, taken) in
            [("this system's", taken(&hold_little_unsent)), ("the send buffer", taken(&bound_send_buffer))]
        {
            assert!(taken < 1024 * 1024, "{way}: {taken} bytes");
        }
    }
}
