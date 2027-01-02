# SPDX-License-Identifier: Apache-2.0
"""How a client works with several servers: what its URL and its options say, joined before a socket opens."""

from __future__ import annotations

import math
import uuid
from collections.abc import Callable, Sequence
from dataclasses import dataclass, field, replace
from typing import Any, Final, get_args

from mnemic._groups import servers
from mnemic._groups.servers import Ask, Timers
from mnemic._groups.view import ServerInfo
from mnemic._url import Address, HostPort, Reads, check_addresses, read_address

__all__ = [
    "DEFAULT_SELECT_TIMEOUT",
    "DEFAULT_SETTLE_TIMEOUT",
    "GroupOptions",
    "GroupSettings",
    "join",
    "read_ask",
    "staleness_ms",
]

DEFAULT_SELECT_TIMEOUT: Final = 15.0
"""Seconds a call waits for a server that fits, every opening and pause of one attempt together."""
DEFAULT_SETTLE_TIMEOUT: Final = 30.0
"""Seconds the client asks what became of a transaction whose `COMMIT` was never answered."""


@dataclass(frozen=True, slots=True)
class GroupOptions:
    """What the application's options say of several servers; `None` for what they leave to the URL."""

    addresses: Sequence[str] | None = None
    reads: Reads | None = None
    staleness: float | None = None
    direct: bool | None = None
    group: uuid.UUID | str | None = None
    own_writes: bool = True
    select_timeout: float = DEFAULT_SELECT_TIMEOUT
    settle_timeout: float = DEFAULT_SETTLE_TIMEOUT
    on_servers_changed: Callable[[tuple[ServerInfo, ...]], Any] | None = None


@dataclass(frozen=True, slots=True)
class GroupSettings:
    """What the URL and the options say together."""

    addresses: tuple[HostPort, ...]
    reads: Reads = "writable"
    staleness_ms: int | None = None
    direct: bool = False
    group: uuid.UUID | None = None
    own_writes: bool = True
    on_servers_changed: Callable[[tuple[ServerInfo, ...]], Any] | None = None
    timers: Timers = field(default_factory=lambda: servers.TIMERS)


def join(address: Address, options: GroupOptions) -> GroupSettings:
    """What the URL and the options say of several servers; what both say, they say the same, or it is refused with
    `ValueError`."""
    for name in ("select_timeout", "settle_timeout"):
        if not getattr(options, name) > 0:
            raise ValueError(f"The {name} is a positive number of seconds.")
    group = options.group
    if isinstance(group, str):
        group = uuid.UUID(group)
    if group is not None and not group.int:
        raise ValueError("The group is a GUID that is not all zero.")
    addresses = _addresses(address, options.addresses)
    direct = bool(_same("direct", address.direct, options.direct))
    if direct and len(addresses) > 1:
        raise ValueError("With direct the client stays on one address, so give one.")
    return GroupSettings(
        addresses,
        _same("reads", address.reads, _reads(options.reads)) or "writable",
        _same("staleness", address.staleness_ms, staleness_ms(options.staleness)),
        direct,
        _same("group", address.group, group),
        options.own_writes,
        options.on_servers_changed,
        replace(servers.TIMERS, select_ms=options.select_timeout * 1000, settle_ms=options.settle_timeout * 1000),
    )


def _same(name: str, url: Any, given: Any) -> Any:
    if url is not None and given is not None and url != given:
        raise ValueError(f"The URL and the options give a different {name}; give it once.")
    return url if given is None else given


def _addresses(address: Address, given: Sequence[str] | None) -> tuple[HostPort, ...]:
    """The addresses of the options, the URL's among them: a URL always names one, which may be one of several."""
    known = address.addresses
    if given is None:
        return known
    if isinstance(given, (str, bytes)):
        raise TypeError("The addresses are a sequence of texts, not one text.")
    addresses = tuple(read_address(text) for text in given)
    check_addresses(addresses)
    if addresses != known and (len(known) > 1 or known[0] not in addresses):
        raise ValueError("The URL and the options give different addresses; name the URL's one among the options'.")
    return addresses


def _reads(reads: Reads | None) -> Reads | None:
    if reads is not None and reads not in get_args(Reads):
        raise ValueError(f"The value of reads is one of {', '.join(get_args(Reads))}.")
    return reads


def staleness_ms(staleness: float | None) -> int | None:
    """The milliseconds of an age in seconds, rounded down, so that no read is older than was asked."""
    if staleness is None:
        return None
    if not 0 <= staleness <= 3600:
        raise ValueError("The staleness is a number of seconds from 0, for current data, to 3600.")
    return math.floor(staleness * 1000)


def read_ask(
    settings: GroupSettings, database: str, reads: Reads | None, staleness: float | None, after: str | None
) -> Ask:
    """What one call asks of a server: what it says itself, and for the rest what the pool's options say. An age of zero
    asks for current data."""
    if after is not None and not isinstance(after, str):
        raise TypeError(f"A position is a str, not {type(after).__name__}.")
    age = settings.staleness_ms if staleness is None else staleness_ms(staleness)
    return Ask(_reads(reads) or settings.reads, age or None, after, database)
