# SPDX-License-Identifier: Apache-2.0
"""Connection URLs: `tcps://user:password@host:port/database?fingerprint=<fingerprint>` for TLS and `tcp://` for plain
TCP, port 5150 if none, with several addresses separated by commas for servers that hold the same data."""

from __future__ import annotations

import ipaddress
import re
import string
import urllib.parse
import uuid
from collections.abc import Sequence
from dataclasses import dataclass, field
from typing import Final, Literal, NamedTuple, cast, get_args

from mnemic._certificate import read_fingerprint
from mnemic._secret import Secret
from mnemic.protocol.connect import SessionParameter, order_session_parameters
from mnemic.protocol.group import MAX_SERVERS, address_key

__all__ = ["DEFAULT_PORT", "Address", "HostPort", "Reads", "UrlError", "parse_url", "read_address", "with_database"]

Reads = Literal["writable", "prefer-writable", "read-only", "prefer-read-only", "nearest"]
"""Which server of a server group a read goes to: the one that takes writes, that one or a server that only reads while
there is none, one that only reads, such a one or the one that takes writes while there is none, or the fastest."""

UrlRule = Literal[
    "scheme",
    "query",
    "fragment",
    "path",
    "at",
    "user",
    "percent",
    "utf8",
    "host",
    "ipv6",
    "port",
    "fingerprint",
    "duplicate",
    "tls",
    "set",
    "address",
    "reads",
    "staleness",
    "direct",
    "group",
]
"""The rules of the connection page's URL grammar a refused URL breaks, as the kit's `urls.json` names them."""


class UrlError(ValueError):
    """A connection URL the grammar refuses, before any connection opens; `rule` names the rule it breaks."""

    def __init__(self, rule: UrlRule, message: str) -> None:
        super().__init__(message)
        self.rule: UrlRule = rule


class HostPort(NamedTuple):
    """The address of one server."""

    host: str
    """The host name or address, an IPv6 address without its brackets."""
    port: int

    def __str__(self) -> str:
        return f"[{self.host}]:{self.port}" if ":" in self.host else f"{self.host}:{self.port}"


@dataclass(frozen=True, slots=True)
class Address:
    """Where a connection goes and as whom, decoded from its URL."""

    tls: bool
    host: str
    """The host name or address as the URL writes it, without the brackets of an IPv6 literal."""
    port: int
    user: str | None
    """The user name, or `None` when the URL has no user information."""
    password: Secret | None = field(repr=False)
    """The password, `""` when the user information ends with its `:`, or `None` when it has no `:`."""
    db_name: str
    """The database the connection binds; empty, or only white space, for a server-level connection."""
    fingerprint: bytes | None = None
    """The certificate fingerprint the URL's `?fingerprint=` names, as its 32 bytes, or `None` when it names none."""
    session_parameters: tuple[SessionParameter, ...] = ()
    """The session parameters the URL's `set.` parameters give, each required, in the order a client writes them."""
    others: tuple[HostPort, ...] = ()
    """The addresses behind the first one, which `host` and `port` name, of servers that hold the same data."""
    other_fingerprints: tuple[bytes, ...] = ()
    """The fingerprints behind the first one, which `fingerprint` names."""
    reads: Reads | None = None
    """Which server a declared read goes to, or `None` when the URL does not say."""
    staleness_ms: int | None = None
    """The milliseconds the data of a declared read may be behind, or `None` when the URL does not say."""
    direct: bool | None = None
    """Whether the client stays on the one address, or `None` when the URL does not say."""
    group: uuid.UUID | None = None
    """The only server group the client accepts, or `None` when the URL names none."""

    @property
    def addresses(self) -> tuple[HostPort, ...]:
        """Every address, in the URL's order."""
        return (HostPort(self.host, self.port), *self.others)

    @property
    def fingerprints(self) -> tuple[bytes, ...]:
        """Every fingerprint, in the URL's order."""
        return () if self.fingerprint is None else (self.fingerprint, *self.other_fingerprints)


DEFAULT_PORT: Final = 5150
"""The port a URL without one names."""

_SCHEME: Final = re.compile(r"([A-Za-z][A-Za-z0-9+.\-]*)://")
_PORT: Final = re.compile(r"[0-9]{1,5}")
_HEX: Final = frozenset(string.hexdigits)
_AGE: Final = re.compile(r"([0-9]{1,9})(ms|s|m|h)")
_AGE_UNITS: Final = {"ms": 1, "s": 1000, "m": 60_000, "h": 3_600_000}
_GUID: Final = re.compile(r"[0-9A-Fa-f]{8}(?:-[0-9A-Fa-f]{4}){3}-[0-9A-Fa-f]{12}")
_READS: Final[frozenset[str]] = frozenset(get_args(Reads))


def _is_text(text: str) -> bool:
    """Whether `text` is Unicode text, which a `str` holding a lone surrogate is not: undecodable bytes of a POSIX
    argument or environment variable read with `surrogateescape` become one."""
    try:
        text.encode("utf-8")
    except UnicodeEncodeError:
        return False
    return True


def _decode(text: str, what: str) -> str:
    """Percent-decode: `%` and two hexadecimal digits are one byte, every other character its own UTF-8."""
    raw = bytearray()
    index = 0
    while index < len(text):
        character = text[index]
        if character == "%":
            digits = text[index + 1 : index + 3]
            if len(digits) != 2 or not all(digit in _HEX for digit in digits):
                raise UrlError("percent", f"The URL's {what} has a % that is not followed by two hexadecimal digits.")
            raw.append(int(digits, 16))
            index += 3
        else:
            raw += character.encode("utf-8", errors="surrogatepass")
            index += 1
    try:
        return raw.decode("utf-8", errors="strict")
    except UnicodeDecodeError as error:
        raise UrlError("utf8", f"The URL's {what} holds or percent-encodes bytes that are not UTF-8.") from error


def _port(text: str) -> int:
    if not _PORT.fullmatch(text) or not 1 <= int(text) <= 65535:
        # What stands there is not quoted: a / or a ? that a password holds as it is leaves its rest in this place.
        raise UrlError("port", "A connection URL's port is 1 to 5 ASCII digits naming 1 to 65535.")
    return int(text)


def _host_and_port(text: str) -> HostPort:
    if text.startswith("["):
        close = text.find("]")
        if close < 0:
            raise UrlError("ipv6", "A connection URL's bracketed host has no closing ].")
        host, rest = text[1:close], text[close + 1 :]
        if "%" in host:
            raise UrlError("ipv6", "A connection URL's bracketed host names a zone, which no host may.")
        try:
            ipaddress.IPv6Address(host)
        except ValueError:
            raise UrlError("ipv6", "A connection URL's bracketed host is no IPv6 address.") from None
        if not rest:
            return HostPort(host, DEFAULT_PORT)
        if not rest.startswith(":"):
            raise UrlError("host", "A connection URL's bracketed host is followed by something other than its port.")
        return HostPort(host, _port(rest[1:]))
    host, colon, port = text.partition(":")
    if not host:
        raise UrlError("host", "A connection URL names no host.")
    if any(character in "[]%@" for character in host):
        raise UrlError("host", "A connection URL's host holds a character a host cannot hold.")
    if not _is_text(host):
        raise UrlError("utf8", "A connection URL's host holds a lone surrogate, which no UTF-8 holds.")
    return HostPort(host, _port(port) if colon else DEFAULT_PORT)


def _host_ports(text: str) -> tuple[HostPort, ...]:
    """The addresses a URL gives, separated by commas."""
    addresses = tuple(_host_and_port(address) for address in text.split(","))
    check_addresses(addresses)
    return addresses


def check_addresses(addresses: Sequence[HostPort]) -> None:
    """Refuse more addresses than a group has servers, and an address given twice."""
    if len(addresses) > MAX_SERVERS:
        raise UrlError("address", f"A client is given at most {MAX_SERVERS} addresses, not {len(addresses)}.")
    if len({address_key(host, port) for host, port in addresses}) != len(addresses):
        raise UrlError("address", "One address is given twice.")


def read_address(text: str) -> HostPort:
    """The address `host`, `host:port`, `[ipv6]` or `[ipv6]:port` names, by the grammar of a URL's address."""
    if not isinstance(text, str):
        raise TypeError(f"An address is a str, not {type(text).__name__}.")
    if any(character in ",/?#@" for character in text):
        raise UrlError("host", "An address holds a character a host cannot hold.")
    return _host_and_port(text)


class _Query(NamedTuple):
    """What a URL's query names."""

    fingerprints: tuple[bytes, ...] = ()
    parameters: tuple[SessionParameter, ...] = ()
    reads: Reads | None = None
    staleness_ms: int | None = None
    direct: bool | None = None
    group: uuid.UUID | None = None


def _reads(text: str) -> Reads:
    if text not in _READS:
        raise UrlError("reads", f"A connection URL's reads is one of {', '.join(get_args(Reads))}.")
    return cast(Reads, text)


def _staleness_ms(text: str) -> int:
    age = _AGE.fullmatch(text)
    milliseconds = 0 if age is None else int(age[1]) * _AGE_UNITS[age[2]]
    if not 1 <= milliseconds <= 3_600_000:
        raise UrlError("staleness", "A connection URL's staleness is a number and ms, s, m or h, from 1ms to 1h.")
    return milliseconds


def _direct(text: str, several: bool) -> bool:
    if text not in ("true", "false"):
        raise UrlError("direct", "A connection URL's direct is true or false.")
    if text == "true" and several:
        raise UrlError("direct", "A connection URL of several addresses cannot stay on one: leave direct=true out.")
    return text == "true"


def _group(text: str) -> uuid.UUID:
    if not _GUID.fullmatch(text) or not uuid.UUID(text).int:
        raise UrlError("group", "A connection URL's group is a GUID written 8-4-4-4-12 that is not all zero.")
    return uuid.UUID(text)


def _fingerprints(text: str, tls: bool, several: bool) -> tuple[bytes, ...]:
    if not tls:
        raise UrlError("tls", "A tcp:// URL has no TLS to check a certificate fingerprint against; use tcps://.")
    decoded = _decode(text, "fingerprint").split(",")
    if len(decoded) > (MAX_SERVERS if several else 1):
        raise UrlError(
            "fingerprint", f"A connection URL gives one fingerprint, or up to {MAX_SERVERS} beside several addresses."
        )
    fingerprints: list[bytes] = []
    for one in decoded:
        fingerprint = read_fingerprint(one)
        if fingerprint is None:
            raise UrlError(
                "fingerprint",
                "A connection URL's fingerprint is 64 hexadecimal digits, with an optional ':' between two pairs.",
            )
        if fingerprint in fingerprints:
            raise UrlError("fingerprint", "A connection URL gives one fingerprint twice.")
        fingerprints.append(fingerprint)
    return tuple(fingerprints)


def _query(query: str, tls: bool, several: bool) -> _Query:
    """What a URL's query, its text after the `?`, names: at most one `fingerprint` parameter, on a `tcps://` URL, whose
    percent-decoded value is 64 hexadecimal digits with an optional `:` between two pairs, or several of them separated
    by commas beside `several` addresses; at most one `reads`, `staleness`, `direct` and `group` each, read as written;
    and session parameters whose names follow `set.`, on either scheme; every name as written in lower case."""
    values: dict[str, str] = {}
    given: list[SessionParameter] = []
    for parameter in query.split("&"):
        name, equals, text = parameter.partition("=")
        if name.startswith("set."):
            if not equals:
                raise UrlError("set", "A connection URL's set. parameter is written set.<name>=<value>.")
            given.append(
                SessionParameter(
                    _decode(name[len("set.") :], "session parameter's name"),
                    _decode(text, "session parameter's value"),
                )
            )
        elif name not in ("fingerprint", "reads", "staleness", "direct", "group"):
            raise UrlError(
                "query",
                "A connection URL's query holds a fingerprint, reads, staleness, direct, group, set. parameters and "
                "nothing else.",
            )
        elif name in values:
            raise UrlError("duplicate", f"A connection URL names its {name} once.")
        else:
            values[name] = text
    try:
        parameters = order_session_parameters(given)
    except ValueError as error:
        raise UrlError("set", f"A connection URL's session parameters are refused: {error}") from None
    return _Query(
        _fingerprints(values["fingerprint"], tls, several) if "fingerprint" in values else (),
        parameters,
        _reads(values["reads"]) if "reads" in values else None,
        _staleness_ms(values["staleness"]) if "staleness" in values else None,
        _direct(values["direct"], several) if "direct" in values else None,
        _group(values["group"]) if "group" in values else None,
    )


def parse_url(url: str) -> Address:
    """Decode a connection URL by the grammar of the connection page's URLs section, refusing what it does not define.

    `scheme://[userinfo@]host[:port][,host[:port]...][/[database]][?<parameters>]`: the scheme is `tcp` or `tcps` in
    any case; the user name, never empty, and after its first `:` the password are percent-decoded, as is
    the one database segment, into strict UTF-8; the host is a name, an IPv4 address or an IPv6 address in brackets, in
    any RFC 4291 text form, without a zone, and like every part is text, which a lone surrogate is not; the port is 5150
    when left out; and the query holds, on a `tcps` URL alone, one `fingerprint` parameter, the server certificate's
    fingerprint, percent-decoded, by the grammar every fingerprint the client is given is read by, or several beside
    several addresses, and on either scheme `reads`, `staleness`, `direct` and `group`, and `set.` parameters, each a
    session parameter the session starts with. Anything else raises `UrlError` naming the rule it breaks, before any
    connection opens. Its message holds no part of the URL, which may be of the password.
    """
    if not isinstance(url, str):
        raise TypeError(f"A connection URL is a str, not {type(url).__name__}.")
    match = _SCHEME.match(url)
    if match is None or match.group(1).lower() not in ("tcp", "tcps"):
        raise UrlError("scheme", "A connection URL's scheme is tcp or tcps, followed by ://.")
    tls = match.group(1).lower() == "tcps"
    if "#" in url[match.end() :]:
        raise UrlError("fragment", "A connection URL has no fragment; percent-encode a # in credentials as %23.")
    rest, question, query = url[match.end() :].partition("?")
    authority, slash, path = rest.partition("/")
    if slash and "/" in path:
        raise UrlError("path", "A connection URL has one database segment; percent-encode a / in its name as %2F.")
    if authority.count("@") > 1:
        raise UrlError("at", "A connection URL has one @; percent-encode an @ in credentials as %40.")
    userinfo, at, hostport = authority.rpartition("@")
    user_text, colon, password_text = userinfo.partition(":")
    if at and not user_text:
        raise UrlError("user", "A connection URL's user information names no user.")
    first, *others = _host_ports(hostport)
    user = _decode(user_text, "user name") if at else None
    password = _decode(password_text, "password") if colon else None
    database = _decode(path, "database")
    named = _query(query, tls, bool(others)) if question else _Query()
    return Address(
        tls,
        first.host,
        first.port,
        user,
        None if password is None else Secret(password),
        database,
        named.fingerprints[0] if named.fingerprints else None,
        named.parameters,
        tuple(others),
        named.fingerprints[1:],
        named.reads,
        named.staleness_ms,
        named.direct,
        named.group,
    )


def with_database(url: str, database: str) -> str:
    """`url` naming `database` in place of its own: the URL up to the end of its authority as it is written, then `/`
    and the database percent-encoded as UTF-8, then its query as it is written, so nothing else of it changes, white
    space around the name and the fingerprint included.

    The URL is read by `parse_url`'s grammar, which leaves `[`, `]` and control characters in user information as they
    are, and raises `UrlError` when it does not parse, or by its `utf8` rule when the database holds a lone surrogate,
    which no UTF-8 holds.
    """
    parse_url(url)
    if not _is_text(database):
        raise UrlError("utf8", f"The database {database!r} holds a lone surrogate, which no UTF-8 holds.")
    match = _SCHEME.match(url)
    assert match is not None
    rest, question, query = url[match.end() :].partition("?")
    authority = rest.partition("/")[0]
    return f"{url[: match.end()]}{authority}/{urllib.parse.quote(database, safe='')}{question}{query}"
