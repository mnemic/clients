# SPDX-License-Identifier: Apache-2.0
"""Connection URLs: `tcps://user:password@host:port/database?fingerprint=<fingerprint>` for TLS and `tcp://` for plain
TCP, port 5150 if none."""

from __future__ import annotations

import ipaddress
import re
import string
import urllib.parse
from dataclasses import dataclass, field
from typing import Final, Literal

from mnemic._certificate import read_fingerprint
from mnemic.protocol.connect import SessionParameter, order_session_parameters

__all__ = ["DEFAULT_PORT", "Address", "UrlError", "parse_url", "with_database"]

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
]
"""The rules of the connection page's URL grammar a refused URL breaks, as the kit's `urls.json` names them."""


class UrlError(ValueError):
    """A connection URL the grammar refuses, before any connection opens; `rule` names the rule it breaks."""

    def __init__(self, rule: UrlRule, message: str) -> None:
        super().__init__(message)
        self.rule: UrlRule = rule


@dataclass(frozen=True, slots=True)
class Address:
    """Where a connection goes and as whom, decoded from its URL."""

    tls: bool
    host: str
    """The host name or address as the URL writes it, without the brackets of an IPv6 literal."""
    port: int
    user: str | None
    """The user name, or `None` when the URL has no user information."""
    password: str | None = field(repr=False)
    """The password, `""` when the user information ends with its `:`, or `None` when it has no `:`."""
    db_name: str
    """The database the connection binds; empty, or only white space, for a server-level connection."""
    fingerprint: bytes | None = None
    """The certificate fingerprint the URL's `?fingerprint=` names, as its 32 bytes, or `None` when it names none."""
    session_parameters: tuple[SessionParameter, ...] = ()
    """The session parameters the URL's `set.` parameters give, each required, in the order a client writes them."""


DEFAULT_PORT: Final = 5150
"""The port a URL without one names."""

_SCHEME: Final = re.compile(r"([A-Za-z][A-Za-z0-9+.\-]*)://")
_PORT: Final = re.compile(r"[0-9]{1,5}")
_HEX: Final = frozenset(string.hexdigits)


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
        raise UrlError("port", f"A connection URL's port is 1 to 5 ASCII digits naming 1 to 65535, not {text!r}.")
    return int(text)


def _host_and_port(text: str) -> tuple[str, int]:
    if text.startswith("["):
        close = text.find("]")
        if close < 0:
            raise UrlError("ipv6", "A connection URL's bracketed host has no closing ].")
        host, rest = text[1:close], text[close + 1 :]
        if "%" in host:
            raise UrlError("ipv6", f"A connection URL's bracketed host {host!r} names a zone, which no host may.")
        try:
            ipaddress.IPv6Address(host)
        except ValueError:
            raise UrlError("ipv6", f"A connection URL's bracketed host {host!r} is no IPv6 address.") from None
        if not rest:
            return host, DEFAULT_PORT
        if not rest.startswith(":"):
            raise UrlError("host", "A connection URL's bracketed host is followed by something other than its port.")
        return host, _port(rest[1:])
    host, colon, port = text.partition(":")
    if not host:
        raise UrlError("host", "A connection URL names no host.")
    if any(character in "[]%@" for character in host):
        raise UrlError("host", f"A connection URL's host {host!r} holds a character a host cannot hold.")
    if not _is_text(host):
        raise UrlError("utf8", f"A connection URL's host {host!r} holds a lone surrogate, which no UTF-8 holds.")
    return host, _port(port) if colon else DEFAULT_PORT


def _query(query: str, tls: bool) -> tuple[bytes | None, tuple[SessionParameter, ...]]:
    """What a URL's query, its text after the `?`, names: at most one `fingerprint` parameter, on a `tcps://` URL, whose
    percent-decoded value is 64 hexadecimal digits with an optional `:` between two pairs, and session parameters whose
    names follow `set.`, on either scheme; every name as written in lower case."""
    value: str | None = None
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
        elif name != "fingerprint":
            raise UrlError("query", "A connection URL's query holds a fingerprint, set. parameters and nothing else.")
        elif value is not None:
            raise UrlError("duplicate", "A connection URL names its fingerprint once.")
        else:
            value = text
    try:
        parameters = order_session_parameters(given)
    except ValueError as error:
        raise UrlError("set", f"A connection URL's session parameters are refused: {error}") from None
    if value is None:
        return None, parameters
    if not tls:
        raise UrlError("tls", "A tcp:// URL has no TLS to check a certificate fingerprint against; use tcps://.")
    fingerprint = read_fingerprint(_decode(value, "fingerprint"))
    if fingerprint is None:
        raise UrlError(
            "fingerprint",
            "A connection URL's fingerprint is 64 hexadecimal digits, with an optional ':' between two pairs.",
        )
    return fingerprint, parameters


def parse_url(url: str) -> Address:
    """Decode a connection URL by the grammar of the connection page's URLs section, refusing what it does not define.

    `scheme://[userinfo@]host[:port][/[database]][?fingerprint=<fingerprint>&set.<name>=<value>]`: the scheme is `tcp`
    or `tcps` in any case; the user name, never empty, and after its first `:` the password are percent-decoded, as is
    the one database segment, into strict UTF-8; the host is a name, an IPv4 address or an IPv6 address in brackets, in
    any RFC 4291 text form, without a zone, and like every part is text, which a lone surrogate is not; the port is 5150
    when left out; and the query holds, on a `tcps` URL alone, one `fingerprint` parameter, the server certificate's
    fingerprint, percent-decoded, by the grammar every fingerprint the client is given is read by, and on either scheme
    `set.` parameters, each a session parameter the session starts with. Anything else raises `UrlError` naming the rule
    it breaks, before any connection opens.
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
    host, port = _host_and_port(hostport)
    user = _decode(user_text, "user name") if at else None
    password = _decode(password_text, "password") if colon else None
    database = _decode(path, "database")
    fingerprint, parameters = _query(query, tls) if question else (None, ())
    return Address(tls, host, port, user, password, database, fingerprint, parameters)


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
