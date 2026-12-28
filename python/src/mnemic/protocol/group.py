# SPDX-License-Identifier: Apache-2.0
"""The report a server of a server group writes of itself, in a Connect-Ok and as the body of a ServerGroup frame, and
how two addresses are compared."""

from __future__ import annotations

import enum
import ipaddress
import re
import unicodedata
import uuid
from dataclasses import dataclass
from typing import Final

from mnemic.protocol._wire import Reader, malformed
from mnemic.protocol.schema import WHITE_SPACE

__all__ = [
    "MAX_SERVERS",
    "GroupFlags",
    "ListedServer",
    "ServerGroup",
    "address_key",
    "ascii_lower",
    "parse_server_group",
    "read_server_group",
]

MAX_SERVERS: Final = 64
"""The servers a report lists, and the addresses a client is given, at most."""
MAX_REPORT_BODY: Final = 24_576
MAX_ID_BYTES: Final = 64
_NONE: Final = 0xFF
_UNKNOWN_AGE: Final = 0xFFFFFFFF
_REASON: Final = re.compile(r"[A-Z][A-Z0-9_]{0,63}")
_NO_HOST: Final = frozenset(",/?#@[]%:") | frozenset(WHITE_SPACE)


class GroupFlags(enum.IntFlag):
    """What the server that wrote a report does."""

    TAKES_WRITES = 1
    """Takes writes now."""
    CURRENT_READS = 2
    """Answers a declared read with current data."""
    STALE_READS = 4
    """Answers a declared read that allows data up to an age."""
    TRANSACTION_OUTCOMES = 8
    """Answers `SHOW TRANSACTION OUTCOME`."""


@dataclass(frozen=True, slots=True)
class ListedServer:
    """One server of a report's list."""

    id: str
    """The server's name in the group, compared byte for byte."""
    host: str
    """The host a client connects to, an IPv6 address without its brackets."""
    port: int
    fingerprint: bytes | None = None
    """The fingerprint of the certificate the server presents, when the report gives one."""


@dataclass(frozen=True, slots=True)
class ServerGroup:
    """A server's report: its group, what it does itself, which server it believes takes writes, and the servers there
    are."""

    group_id: uuid.UUID
    instance: bytes
    """Eight bytes the server drew when it started, only ever compared for equality."""
    number: int
    """The report's number within `instance`, which rises with each report."""
    epoch: int
    """Rises each time another server takes the writes."""
    revision: bytes
    """The version of the server list: the higher one, byte for byte, is the newer."""
    flags: GroupFlags
    staleness_ms: int | None
    """The milliseconds the server's data is behind at most, or `None` when it does not know."""
    reason: str
    """Why the server takes no writes, empty when it does or gives no reason."""
    self_index: int | None
    """The place in `servers` of the server that wrote the report, or `None` when it is not in the list."""
    writable_index: int | None
    """The place in `servers` of the one it believes takes writes, or `None` when it knows none."""
    servers: tuple[ListedServer, ...]

    @property
    def own(self) -> ListedServer | None:
        """The server that wrote the report, or `None` when its list does not name it."""
        return None if self.self_index is None else self.servers[self.self_index]

    @property
    def writable(self) -> ListedServer | None:
        """The server the report believes takes writes, or `None` when it knows none."""
        return None if self.writable_index is None else self.servers[self.writable_index]


def _ipv6(host: str) -> bytes | None:
    """The address an IPv6 text without a zone names, or `None` when it names none."""
    if ":" not in host or "%" in host:
        return None
    try:
        return ipaddress.IPv6Address(host).packed
    except ValueError:
        return None


_ASCII_LOWER: Final = {code: code + 32 for code in range(ord("A"), ord("Z") + 1)}


def ascii_lower(text: str) -> str:
    """`text` with its ASCII capital letters in lower case, and every other character as it is."""
    return text.translate(_ASCII_LOWER)


def address_key(host: str, port: int) -> tuple[str | bytes, int]:
    """What two addresses have in common exactly when they are the same: one port, and hosts that are equal without
    regard to ASCII case or that are one IPv6 address."""
    packed = _ipv6(host)
    return (ascii_lower(host) if packed is None else packed), port


def _listed(reader: Reader) -> ListedServer:
    length = reader.u8("a server id's length")
    if not 1 <= length <= MAX_ID_BYTES:
        malformed(f"A server's id is {length} bytes, outside 1 to {MAX_ID_BYTES}.")
    server_id = reader.text(length, "a server's id")
    host = reader.text_u8("a server's host")
    if ":" in host:
        if _ipv6(host) is None:
            malformed("A server's host holds a : and is no IPv6 address.")
    elif not host or any(character in _NO_HOST or unicodedata.category(character) == "Cc" for character in host):
        malformed("A server's host is empty or holds a character no URL's host holds.")
    port = reader.u16("a server's port")
    if port == 0:
        malformed("A server has the port 0.")
    fingerprint = reader.take(32, "a server's fingerprint") if reader.marker("a server's trust") else None
    return ListedServer(server_id, host, port, fingerprint)


def read_server_group(reader: Reader) -> ServerGroup:
    """The report at the reader's place, which takes all that is left of the body."""
    if reader.remaining > MAX_REPORT_BODY:
        malformed(f"A report is {reader.remaining} bytes, more than {MAX_REPORT_BODY}.")
    group_id = reader.guid("the group")
    if not group_id.int:
        malformed("A report names the all-zero group.")
    instance = reader.take(8, "the instance")
    number = reader.i64("the report's number")
    epoch = reader.i64("the epoch")
    if number < 1 or epoch < 0:
        malformed(f"A report has the number {number} and the epoch {epoch}.")
    revision = reader.take(16, "the revision")
    flags = reader.u8("the flags")
    if flags & ~0x0F:
        malformed(f"A report has the undefined flags {flags:#04x}.")
    staleness = reader.u32("the age of the data")
    reason = reader.text_u8("the reason")
    if reason and not _REASON.fullmatch(reason):
        malformed("A report's reason is not 1 to 64 of A to Z, 0 to 9 and _, starting with a letter.")
    own = reader.u8("the server's own place")
    writable = reader.u8("the place of the server that takes writes")
    count = reader.u8("the number of servers")
    if count > MAX_SERVERS:
        malformed(f"A report lists {count} servers, more than {MAX_SERVERS}.")
    for index in (own, writable):
        if index != _NONE and index >= count:
            malformed(f"A report names the server {index} of {count}.")
    takes_writes = bool(flags & GroupFlags.TAKES_WRITES)
    if takes_writes != (own == writable != _NONE):
        malformed("A report's flag for taking writes and the server it names do not agree.")
    if takes_writes and reason:
        malformed("A report gives a reason for taking no writes beside the flag for taking them.")
    if own == _NONE and flags & ~GroupFlags.TRANSACTION_OUTCOMES:
        malformed("A report says that a server outside its list serves data.")
    servers = tuple(_listed(reader) for _ in range(count))
    reader.finish()
    if len({server.id for server in servers}) != count:
        malformed("A report names a server's id twice.")
    if len({address_key(server.host, server.port) for server in servers}) != count:
        malformed("A report names an address twice.")
    return ServerGroup(
        group_id,
        instance,
        number,
        epoch,
        revision,
        GroupFlags(flags),
        None if staleness == _UNKNOWN_AGE else staleness,
        reason,
        None if own == _NONE else own,
        None if writable == _NONE else writable,
        servers,
    )


def parse_server_group(body: bytes) -> ServerGroup:
    """A ServerGroup frame's body."""
    return read_server_group(Reader(body, "A ServerGroup"))
