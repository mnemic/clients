# SPDX-License-Identifier: Apache-2.0
"""The facts the rules decide by: the servers, the calls that ask for one, and the timers."""

from __future__ import annotations

import enum
from collections.abc import Iterable
from dataclasses import dataclass, field
from typing import Final

from mnemic._url import HostPort, Reads
from mnemic.protocol.group import GroupFlags, ServerGroup, address_key

__all__ = [
    "TIMERS",
    "Ask",
    "Attempts",
    "Failed",
    "FailureCode",
    "Given",
    "GroupCall",
    "GroupServer",
    "KnownAddress",
    "ServerFailure",
    "ServerState",
    "Timers",
]


@dataclass(frozen=True, slots=True)
class Timers:
    """The timers and limits of the server group page, in milliseconds."""

    heartbeat_ms: float = 10_000
    pong_ms: float = 5_000
    short_pong_ms: float = 2_000
    check_ms: float = 5_000
    sign_in_ms: float = 30_000
    check_gap_ms: float = 500
    down_first_ms: float = 500
    down_most_ms: float = 10_000
    refused_ms: float = 10_000
    select_ms: float = 15_000
    settle_ms: float = 30_000
    latency_window_ms: float = 15
    stale_floor_ms: float = 2_000
    pause_first_ms: float = 20
    pause_most_ms: float = 1_000
    attempts: int = 5


TIMERS: Final = Timers()


class ServerState(enum.StrEnum):
    """What the client may do with a server."""

    NEW = "New"
    UP = "Up"
    SUSPECT = "Suspect"
    DOWN = "Down"
    REFUSED = "Refused"


class FailureCode(enum.StrEnum):
    """Why a call ended without a server."""

    NO_WRITABLE_SERVER = "NO_WRITABLE_SERVER"
    NO_READABLE_SERVER = "NO_READABLE_SERVER"
    NO_SERVER_ANSWERED = "NO_SERVER_ANSWERED"
    SERVERS_NOT_ONE_GROUP = "SERVERS_NOT_ONE_GROUP"
    OPENING = "opening"
    """Its connection did not open, with the error it failed with."""
    CONNECT_REFUSED = "connectRefused"
    """The server refused what its `Connect` asks, for good, with the server's error."""
    CONNECT_BUSY = "connectBusy"
    """The server refused its `Connect` for now, with the server's error."""
    CREDENTIALS = "credentials"
    """The user was refused, with the server's error."""
    CERTIFICATE = "certificate"
    """The server's certificate is not trusted, with the error that says so."""
    AFTER = "after"
    """The position it asks for is of no form the client knows, or of another group or database."""
    LAST = "last"
    """It waits out a pause on every server that fits, so what ended its last attempt is what it fails with."""
    CLOSED = "closed"


@dataclass(frozen=True, slots=True)
class KnownAddress:
    """An address that leads to a server."""

    where: HostPort
    given: bool
    """Whether the application gave it, rather than a server's list."""
    key: tuple[str | bytes, int] = field(init=False, repr=False, compare=False)

    def __post_init__(self) -> None:
        object.__setattr__(self, "key", address_key(*self.where))


@dataclass(frozen=True, slots=True)
class ServerFailure:
    """What a server last failed with."""

    code: FailureCode | None
    """`CREDENTIALS`, `CERTIFICATE` or `SERVERS_NOT_ONE_GROUP` for a refusal, `None` for a failure."""
    error: BaseException | None
    at: float


class GroupServer:
    """One server the client knows, by its id or, while nobody named it, by an address that leads to it."""

    __slots__ = (
        "address",
        "addresses",
        "answered",
        "became",
        "carries",
        "check",
        "check_began",
        "check_due",
        "claimed_as",
        "failure",
        "gone",
        "id",
        "in_use",
        "order",
        "ping_due",
        "pooled",
        "replaced_starts",
        "report",
        "reported_as",
        "round_trip_ms",
        "start",
        "starts",
        "state",
        "step",
    )

    def __init__(self, order: int, address: KnownAddress, server_id: str | None = None) -> None:
        self.order = order
        self.id = server_id
        self.addresses = [address]
        """The given addresses that led to it, in the order found, and after them the one the list names; never none."""
        self.address = address
        """The address in use, the one that answered last."""
        self.state = ServerState.NEW
        self.report: ServerGroup | None = None
        """Its newest report."""
        self.reported_as = 0
        """The place of that report among all the client accepted."""
        self.claimed_as = 0
        """The place of the report that began the claim to take writes it makes now."""
        self.start: bytes | None = None
        """The start its last report that named it was of."""
        self.starts: tuple[bytes, ...] = ()
        """That start and the others the client heard of, in the order it first did, none of them replaced."""
        self.replaced_starts: tuple[bytes, ...] = ()
        """The last four starts another one replaced, which never come back."""
        self.answered = False
        """Whether a server of the client's group ever answered as this one."""
        self.check: int | None = None
        """The number of the check that runs."""
        self.check_began = float("-inf")
        self.check_due: float | None = None
        self.step = 0.0
        """The wait before the next check of a server that is down, before the draw."""
        self.ping_due: float | None = None
        """When its watch sends its next Ping, `None` while it has no watch."""
        self.round_trip_ms: float | None = None
        self.in_use = 0
        self.failure: ServerFailure | None = None
        self.pooled = False
        """Whether the pool may hold idle connections to it."""
        self.carries = False
        """Whether calls were given it to be carried on to another."""
        self.became: GroupServer | None = None
        """The server this one turned out to be, once the client forgot it for that."""
        self.gone = False

    def __repr__(self) -> str:
        return f"<GroupServer {self.name} {self.state}>"

    @property
    def name(self) -> str:
        """Its id, or its address while nobody named it."""
        return self.id if self.id is not None else str(self.address.where)

    @property
    def now(self) -> GroupServer:
        """The server this one is by now."""
        server = self
        while server.became is not None:
            server = server.became
        return server

    def at(self, address: KnownAddress) -> KnownAddress | None:
        """Its own entry of an address, or `None` when the address does not lead to it."""
        return next((known for known in self.addresses if known.key == address.key), None)

    def claims(self, epoch: int) -> bool:
        """Whether it is up and says itself that it takes writes in `epoch`."""
        report = self.report
        return (
            self.state is ServerState.UP
            and report is not None
            and bool(report.flags & GroupFlags.TAKES_WRITES)
            and report.epoch == epoch
        )

    def is_newer(self, report: ServerGroup) -> bool:
        """Whether a report of it is newer than the last."""
        last = self.report
        if last is None:
            return True
        if report.instance == last.instance:
            return report.number > last.number
        return report.instance not in self.replaced_starts


@dataclass(frozen=True, slots=True)
class Ask:
    """What a call asks of a server."""

    reads: Reads = "writable"
    """Where it may go; `writable` for everything that is no declared read."""
    staleness_ms: int | None = None
    """How old the data of a declared read may be, `None` for current data."""
    after: str | None = None
    """The position a declared read must have reached, as text."""
    database: str = ""


@dataclass(frozen=True, slots=True)
class Given:
    """A call's answer: the server and the address to open there."""

    server: GroupServer
    address: KnownAddress
    through: bool
    """Whether that server is asked to carry the call on, so its `Connect` does not ask for `ServedHere`."""


@dataclass(frozen=True, slots=True)
class Failed:
    """A call's answer: it ended without a server."""

    code: FailureCode
    error: BaseException | None = None


@dataclass(frozen=True, slots=True)
class Attempts:
    """What the next attempt of a call goes on from."""

    conflicts: int = 0
    """The attempts that ended in a conflict or for a lack of resources."""
    changes: int = 0
    """The attempts in a row whose server changed or went away."""
    until: float | None = None
    """When the time of that row is over, `None` while there is none."""
    unwritten: int = 0
    """The last attempts in a row of which nothing was written."""
    shared: tuple[float, bool] | None = None
    """The deadline of the last of those, and whether its time was started again."""
    failed_on: frozenset[GroupServer] = frozenset()
    """The servers whose attempts ended in anything but a conflict, which go last."""
    paused_until: float = float("-inf")
    """Until when none of them is asked."""


NO_ATTEMPTS: Final = Attempts()


class GroupCall:
    """One attempt of a call, from its question for a server until it has a connection."""

    __slots__ = (
        "answer",
        "ask",
        "attempts",
        "busy",
        "deadline",
        "declined",
        "declined_by",
        "did_not_carry",
        "draw",
        "failed_on",
        "given_as_writable",
        "opening",
        "pause_step",
        "paused_on",
        "refused_user",
        "started_again",
        "waits",
    )

    def __init__(
        self,
        ask: Ask,
        draw: tuple[float, float],
        failed_on: Iterable[GroupServer],
        deadline: float,
        refused_user: BaseException | None = None,
        attempts: Attempts = NO_ATTEMPTS,
    ) -> None:
        self.ask = ask
        self.draw = draw
        """Two numbers from 0 up to 1, not included, by which it is given one of several servers that fit."""
        self.failed_on = {server.now for server in failed_on}
        """The servers its work already failed on, which count only when no other fits."""
        self.deadline = deadline
        self.attempts = attempts
        """The attempts before it, and once it ended, with it, which the next one goes on from."""
        self.answer: Given | Failed | None = None
        """What it holds now; `None` while it waits, or is about to be told."""
        self.waits = False
        """Whether it was told to wait."""
        self.given_as_writable = False
        self.started_again = False
        """Whether its server lost the right to take writes, which starts its time once more, but once."""
        self.refused_user = refused_user
        """The refusal of its user by a server that only reads, after which only the one that takes writes will do."""
        self.did_not_carry: set[GroupServer] = set()
        self.declined_by: set[GroupServer] = set()
        """The servers that only read and refused what its `Connect` asks, each asked once."""
        self.declined: BaseException | None = None
        """What the first of them said."""
        self.paused_on: dict[GroupServer, float] = {}
        """Until when it does not ask the servers again that refused its `Connect` for now, or that the call failed on
        in an attempt before."""
        self.pause_step = 0.0
        """The step of the last pause after a refusal, before the draw."""
        self.busy: BaseException | None = None
        """What the last of them said."""
        self.opening: BaseException | None = None
        """What its last opening failed with."""

    @property
    def only_writable(self) -> bool:
        """Whether only the server that takes writes will do."""
        return self.ask.reads == "writable" or self.refused_user is not None

    @property
    def may_write(self) -> bool:
        """Whether the server that takes writes will do."""
        return self.only_writable or self.declined is not None or self.ask.reads != "read-only"
