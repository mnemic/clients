# SPDX-License-Identifier: Apache-2.0
"""The rules a client follows with several servers, without I/O, clock, timer or randomness of its own.

An event goes in with its time, in milliseconds of a clock that never goes back, and `take` hands out the decisions, in
order. An event only changes facts; `_settle` then works out everything that follows from the facts as a whole, so no
rule depends on which event came last. After `close` no event changes anything.
"""

from __future__ import annotations

import uuid
from collections.abc import Callable, Iterable, Sequence
from dataclasses import dataclass, replace
from typing import Final, Literal, TypeAlias

from mnemic._groups.position import OwnWrites, Position, parse_position, same_database
from mnemic._groups.repeats import Next
from mnemic._groups.servers import (
    NO_ATTEMPTS,
    TIMERS,
    Ask,
    Attempts,
    Failed,
    FailureCode,
    Given,
    GroupCall,
    GroupServer,
    KnownAddress,
    ServerFailure,
    ServerState,
    Timers,
)
from mnemic._url import HostPort
from mnemic.protocol.frames import DeclaredRead
from mnemic.protocol.group import GroupFlags, ListedServer, ServerGroup

__all__ = [
    "Answered",
    "Changed",
    "Check",
    "CloseCarrying",
    "CloseIdle",
    "Decision",
    "Forget",
    "GroupRules",
    "GroupState",
    "Probe",
    "ProbeShort",
    "Route",
    "SendPing",
    "ServerFacts",
]

GroupState = Literal["Finding", "Single", "Following", "Split"]
MOST_REPLACED_STARTS: Final = 4


@dataclass(frozen=True, slots=True)
class Route:
    """Where a connection was opened."""

    server: GroupServer
    address: KnownAddress
    check: int | None = None
    """The number of the check that opened it, `None` for a connection of the pool."""
    through: bool = False
    """Whether its `Connect` did not ask for `ServedHere`, so that another server may serve its session."""


@dataclass(frozen=True, slots=True)
class Check:
    """Open the server's watch at the address, in place of any it has."""

    server: GroupServer
    address: KnownAddress
    number: int

    @property
    def route(self) -> Route:
        return Route(self.server, self.address, self.number)


@dataclass(frozen=True, slots=True)
class SendPing:
    """Send a Ping on the server's watch."""

    server: GroupServer


@dataclass(frozen=True, slots=True)
class Probe:
    """Send a Ping on every connection to the server that awaits an answer."""

    server: GroupServer


@dataclass(frozen=True, slots=True)
class ProbeShort:
    """Ask the server, from which another took over, whether it still answers: a Ping on its watch and on every
    connection to it that awaits an answer, with the short time for a sign of life."""

    server: GroupServer


@dataclass(frozen=True, slots=True)
class CloseIdle:
    """Close the idle connections to the server."""

    server: GroupServer


@dataclass(frozen=True, slots=True)
class CloseCarrying:
    """Close the connections the server carries on to another, the leased ones once they are given back."""

    server: GroupServer


@dataclass(frozen=True, slots=True)
class Forget:
    """Close the server's watch and idle connections: the client knows it no more."""

    server: GroupServer


@dataclass(frozen=True, slots=True)
class Answered:
    """The call was told something: its `answer`, or `None` to wait. A later one takes its place."""

    call: GroupCall
    answer: Given | Failed | None


@dataclass(frozen=True, slots=True)
class Changed:
    """What the application can see of the servers changed."""


Decision: TypeAlias = Check | SendPing | Probe | ProbeShort | CloseIdle | CloseCarrying | Forget | Answered | Changed


@dataclass(frozen=True, slots=True)
class ServerFacts:
    """What the application can see of one server."""

    id: str | None
    """The server's name in its group, `None` while nobody named it."""
    address: HostPort
    state: ServerState
    takes_writes: bool
    """Whether writes go to it now."""
    epoch: int | None
    staleness_ms: int | None
    reason: str
    round_trip_ms: float | None
    failure: ServerFailure | None


class GroupRules:
    """What a client knows of the servers it was given or told of."""

    def __init__(
        self,
        given: Sequence[HostPort],
        *,
        random: Callable[[], float],
        direct: bool = False,
        group: uuid.UUID | None = None,
        own_writes: bool = True,
        trusts_fingerprints: bool = False,
        timers: Timers = TIMERS,
    ) -> None:
        self.timers = timers
        self._random = random
        self._direct = direct
        self._only_group = group
        self._reads_own_writes = own_writes
        self._trusts_fingerprints = trusts_fingerprints
        self._servers: list[GroupServer] = []
        self._calls: dict[GroupCall, None] = {}
        self._one_given = len(given) == 1
        self._ours: set[object] = set()
        """The given addresses where a server of the client's group answered once, by their keys."""
        self._others: set[object] = set()
        """The given addresses whose last answer told of another group or of none, and that split the group."""
        self._positions = OwnWrites()
        self._decisions: list[Decision] = []
        self._now = float("-inf")
        self._group: uuid.UUID | None = None
        self._single = False
        self._epoch = -1
        self._revision: bytes | None = None
        self._list: dict[str, ListedServer] = {}
        self._another_epoch_since: float | None = None
        self._list_unsaid_since: float | None = None
        self._writable: GroupServer | None = None
        self._took_writes: tuple[GroupServer, int] | None = None
        """The server that took writes last, and the epoch it did in, until another took over from it."""
        self._learned = 0
        self._reports = 0
        self._checks = 0
        self._closed = False
        for where in given:
            self._learn(KnownAddress(where, given=True))
        self._seen = self._visible()

    # What the client knows now

    @property
    def state(self) -> GroupState:
        if self._direct:
            return "Single"
        if self._others:
            return "Split"
        if self._group is not None:
            return "Following"
        return "Single" if self._single else "Finding"

    @property
    def now(self) -> float:
        """The time of the last event."""
        return self._now

    @property
    def group(self) -> uuid.UUID | None:
        """The client's group, once a server told of it."""
        return self._group

    @property
    def epoch(self) -> int:
        """The highest epoch of any report accepted, or the one the group started again from; -1 for none."""
        return self._epoch

    @property
    def revision(self) -> bytes | None:
        """The version of the server list the client goes by."""
        return self._revision

    @property
    def servers(self) -> tuple[GroupServer, ...]:
        return tuple(self._servers)

    @property
    def writable(self) -> GroupServer | None:
        """The server a write goes to now."""
        return self._writable

    @property
    def alone(self) -> bool:
        """Whether the client works as with any single server: each call opens the one address itself, and nothing runs
        between calls."""
        return self._direct or (self._one_given and self._group is None and not self._others)

    def lists(self, server: GroupServer) -> bool:
        """Whether the client's list names a server."""
        return server.id is not None and server.id in self._list

    def trusts(self, server: GroupServer) -> bytes | None:
        """The fingerprint of the list the client trusts for a server."""
        if not self._trusts_fingerprints or server.id is None or server.id not in self._list:
            return None
        return self._list[server.id].fingerprint

    def position(self, database: str) -> str | None:
        """The highest position known of a database, as text."""
        value = self._positions.highest(database)
        return None if self._group is None or value is None else str(Position(self._group, value, database))

    def bounds(self, ask: Ask) -> DeclaredRead | None:
        """What a statement would be sent with now: a server that told of no group is sent no declared read."""
        if ask.reads == "writable" or self._group is None:
            return None
        own = self._reads_own_writes
        if ask.staleness_ms is None or (own and self._positions.is_lost(ask.database)):
            return DeclaredRead()
        after = None if ask.after is None else parse_position(ask.after)
        positions = [self._positions.highest(ask.database) if own else None, None if after is None else after.value]
        return DeclaredRead(ask.staleness_ms, max((each for each in positions if each is not None), default=None))

    def answers_outcomes(self, server: GroupServer) -> bool:
        """Whether a server answers what became of a transaction."""
        report = server.now.report
        return report is not None and bool(report.flags & GroupFlags.TRANSACTION_OUTCOMES)

    def facts(self) -> tuple[ServerFacts, ...]:
        """The servers as the application sees them."""
        return tuple(
            ServerFacts(
                server.id,
                server.address.where,
                server.state,
                server is self._writable,
                None if server.report is None else server.report.epoch,
                None if server.report is None else server.report.staleness_ms,
                "" if server.report is None else server.report.reason,
                server.round_trip_ms,
                server.failure,
            )
            for server in self._servers
        )

    @property
    def due(self) -> float | None:
        """When the next timer is due, `None` while none runs. The caller then calls `advance`."""
        if self._closed:
            return None
        times = [self._epoch_due(), self._list_due()]
        for server in self._servers:
            times += (server.ping_due, server.check_due)
        if not self.alone:
            for call in self._calls:
                times += (call.deadline, *(until for until in call.paused_on.values() if until > self._now))
        return min((time for time in times if time is not None), default=None)

    def take(self) -> list[Decision]:
        """The decisions since the last call, in order."""
        decisions, self._decisions = self._decisions, []
        return decisions

    # Events

    def advance(self, now: float) -> None:
        """Act on every timer due by `now`, each at its own time."""
        while (due := self.due) is not None and due <= now:
            self._now = max(self._now, due)
            for server in self._servers:
                if server.ping_due is not None and server.ping_due <= self._now:
                    self._ping(server)
            self._settle()
        self._now = max(self._now, now)

    def start(self, now: float) -> None:
        """The application makes its first call: several given addresses are checked at once."""
        self.advance(now)
        self._settle()

    def choose(
        self,
        now: float,
        ask: Ask,
        draw: tuple[float, float],
        failed_on: Iterable[GroupServer] = (),
        goes_on_from: GroupCall | None = None,
        refused_user: BaseException | None = None,
    ) -> GroupCall:
        """A call asks for a server; it holds its answer, which later decisions may replace until `left`. An attempt
        after the first `goes_on_from` the one before, as `next_attempt` said."""
        self.advance(now)
        before = NO_ATTEMPTS if goes_on_from is None else goes_on_from.attempts
        deadline, started_again = now + self.timers.select_ms, False
        if before.until is not None:
            # The row has one time, which no move of the group starts again.
            deadline, started_again = before.until, True
        elif before.shared is not None:
            deadline, started_again = before.shared
        call = GroupCall(ask, draw, (*failed_on, *before.failed_on), deadline, refused_user, before)
        call.started_again = started_again
        if before.paused_until > now:
            call.paused_on = dict.fromkeys(call.failed_on, before.paused_until)
        if self._closed:
            self._end(call, FailureCode.CLOSED)
            return call
        self._calls[call] = None
        self._settle()
        return call

    def left(self, now: float, call: GroupCall) -> None:
        """A call has its connection, or its caller gave up. It is taken out first, so that its own time, just over,
        refuses it nothing it has already."""
        self._calls.pop(call, None)
        self.advance(now)
        self._settle()

    def report(self, now: float, route: Route, report: ServerGroup | None) -> GroupServer | None:
        """A server told a report, or none in its Connect-Ok. Returns the server the connection belongs to now, `None`
        when it is of no use: it is no server of the client's, or a watch in place of another."""
        self.advance(now)
        server = route.server.now
        if self._closed or server.gone:
            return None
        if route.through:
            # Another server may have written what comes back over a connection that is carried on.
            return server
        if route.check is not None:
            if server.check != route.check:
                return None
            server.check = None
        answered = self._answered(server, route.address, report, route.check is not None)
        self._settle()
        return answered

    def pong(self, now: float, of: GroupServer, round_trip_ms: float) -> None:
        """A watch measured a round trip."""
        self.advance(now)
        server = of.now
        known = server.round_trip_ms
        server.round_trip_ms = round_trip_ms if known is None else known * 0.8 + round_trip_ms * 0.2
        self._settle()

    def in_use(self, of: GroupServer, connections: int) -> None:
        """The number of connections to a server that are in use from now on."""
        of.now.in_use = connections

    def not_opened(self, now: float, route: Route, error: BaseException, call: GroupCall | None = None) -> None:
        """A connection could not be opened: a check's, or the one for `call`, which chooses again."""
        self.advance(now)
        server = route.server.now
        if call is not None:
            call.opening = error
            if self.alone:
                self._end(call, FailureCode.OPENING, error)
            elif not self._did_not_carry(call, route, server):
                call.failed_on.add(server)
                call.answer = None
                self._suspect(server, error)
        elif not server.gone and route.check is not None and server.check == route.check:
            self._not_reached(server, route.address, error)
        self._settle()

    def refused(
        self,
        now: float,
        route: Route,
        code: Literal[FailureCode.CREDENTIALS, FailureCode.CERTIFICATE],
        error: BaseException,
        call: GroupCall | None = None,
    ) -> None:
        """The server refused the user, or its certificate is not trusted, on a check's connection or the one for
        `call`, which chooses again or fails."""
        self.advance(now)
        server = route.server.now
        if call is not None:
            if self.alone:
                self._end(call, code, error)
                self._settle()
                return
            if self._did_not_carry(call, route, server):
                self._settle()
                return
            call.failed_on.add(server)
            if code is FailureCode.CREDENTIALS and (call.only_writable or server is self._writable):
                self._end(call, code, error)
            else:
                call.answer = None
                if code is FailureCode.CREDENTIALS:
                    call.refused_user = error
        if not self.alone and not server.gone and (route.check is None or server.check == route.check):
            self._cannot_use(server, route.address, code, error, by_check=route.check is not None)
        self._settle()

    def declined(self, now: float, route: Route, error: BaseException, call: GroupCall) -> None:
        """The server refused what the `Connect` for `call` asks, such as a database it does not have, and neither the
        user nor the certificate, which says nothing of its health. The one that takes writes decides, while one that
        only reads may not have yet what was made a moment ago."""
        self.advance(now)
        server = route.server.now
        if self.alone or (not route.through and (call.only_writable or server is self._writable)):
            self._end(call, FailureCode.CONNECT_REFUSED, error)
        elif not self._did_not_carry(call, route, server):
            call.declined = call.declined or error
            call.declined_by.add(server)
            call.failed_on.add(server)
            call.answer = None
        self._settle()

    def busy(self, now: float, route: Route, error: BaseException, call: GroupCall | None = None) -> None:
        """The server refused a `Connect` for now, as when its places are taken: a check's, or the one for `call`, which
        asks another server that fits, and this one again after a pause. That says nothing about the server."""
        self.advance(now)
        server = route.server.now
        if call is not None:
            if self.alone:
                self._end(call, FailureCode.CONNECT_BUSY, error)
            elif not self._did_not_carry(call, route, server):
                doubled = min(call.pause_step * 2, self.timers.pause_most_ms)
                call.pause_step = doubled or self.timers.pause_first_ms
                call.paused_on[server] = self._now + self._part(call.pause_step)
                call.busy = call.opening = error
                call.failed_on.add(server)
                call.answer = None
        elif not server.gone and route.check is not None and server.check == route.check:
            if server.state is ServerState.UP:
                # It works as before, and has its watch later.
                server.check = None
                server.step = min(server.step * 2, self.timers.down_most_ms) or self.timers.down_first_ms
                server.check_due = self._with_gap(server, self._now + self._part(server.step))
            else:
                self._not_reached(server, route.address, error)
        self._settle()

    def ended(self, now: float, of: GroupServer, error: BaseException) -> None:
        """A connection ended in use, or read that its session ended."""
        self.advance(now)
        if not self.alone:
            self._suspect(of.now, error)
        self._settle()

    def watch_ended(self, now: float, of: GroupServer, error: BaseException | None = None) -> None:
        """The server's watch is gone: with an `error` when it answered no Ping in time or read that its session ended,
        and without one when it ended while idle, which is no failure."""
        self.advance(now)
        server = of.now
        server.ping_due = None
        if error is not None:
            self._suspect(server, error)
        self._settle()

    def positioned(self, now: float, database: str, value: int, current: bool, sent_at: float) -> None:
        """An answer from the database carried its position, to a statement sent at `sent_at`."""
        self.advance(now)
        self._positions.answered(database, value, current, sent_at)

    def position_lost(self, now: float, database: str) -> None:
        """The client learned that it does not know the position of a write."""
        self.advance(now)
        self._positions.lost(database, now)

    def next_attempt(self, now: float, call: GroupCall, ran_on: GroupServer, follows: Next, most: int) -> float | None:
        """The attempt `call` stands for, which `ran_on` a server, ended, after which what `follows` is to be done.
        Returns the pause before the next one, or `None` when nothing is sent again: after `most` attempts that met a
        conflict, when the time a change of the servers has is over, or since the application asked for a single
        attempt.

        The caller waits out a pause after `AGAIN`. After any other it asks for a server at once, since the pause then
        holds for the servers the call failed on, and the moment another one fits is not to be slept through."""
        self.advance(now)
        before = call.attempts
        failed_on = before.failed_on if follows is Next.AGAIN else before.failed_on | {ran_on}
        if follows is Next.UNCOUNTED:
            # The first may only have met a connection that had been idle for too long. A server that ends each session
            # as it begins is not asked without a pause.
            unwritten = before.unwritten + 1
            pause = 0 if unwritten == 1 else self.pause_ms(unwritten - 1)
            shared = (call.deadline, call.started_again)
            until = self._now + pause
            call.attempts = replace(before, unwritten=unwritten, shared=shared, failed_on=failed_on, paused_until=until)
            return pause
        if follows is Next.ON_WRITABLE:
            call.attempts = Attempts(before.conflicts, before.changes, before.until, failed_on=failed_on)
            return 0
        if most == 1:
            return None
        if follows is Next.AGAIN:
            conflicts = before.conflicts + 1
            if conflicts >= most:
                return None
            call.attempts = Attempts(conflicts, failed_on=failed_on)
            return self.pause_ms(conflicts)
        assert follows is Next.CHANGED
        until = self._now + self.timers.select_ms if before.until is None else before.until
        if until <= self._now:
            return None
        changes = before.changes + 1
        pause = self.pause_ms(changes)
        paused_until = self._now + pause
        call.attempts = Attempts(before.conflicts, changes, until, failed_on=failed_on, paused_until=paused_until)
        return pause

    def pause_ms(self, attempt: int) -> float:
        """The pause after so many attempts, drawn from zero up to a step that doubles."""
        # The power is bounded, since only a time bounds some attempts.
        grown = self.timers.pause_first_ms * 2.0 ** min(attempt - 1, 30)
        return self._random() * min(self.timers.pause_most_ms, grown)

    def close(self, now: float) -> None:
        """The application closes the pool."""
        self.advance(now)
        if self._closed:
            return
        for call in list(self._calls):
            self._end(call, FailureCode.CLOSED)
        for server in self._servers:
            self._close_idle(server)
            server.gone = True
            server.check = server.check_due = server.ping_due = None
            self._decisions.append(Forget(server))
        self._closed = True

    # What an event changes

    def _learn(self, address: KnownAddress, server_id: str | None = None) -> GroupServer:
        server = GroupServer(self._learned, address, server_id)
        self._learned += 1
        self._servers.append(server)
        return server

    def _named(self, server_id: str | None) -> GroupServer | None:
        return None if server_id is None else next((each for each in self._servers if each.id == server_id), None)

    def _answered(
        self, expected: GroupServer, address: KnownAddress, report: ServerGroup | None, by_check: bool
    ) -> GroupServer | None:
        """A server told a report, or none, where `expected` was asked. Returns the one the connection belongs to."""
        accepted = self._group or self._only_group
        if report is None and accepted is None and self._one_given:
            self._single = True
            expected.state = ServerState.UP
            return expected
        if report is None or (accepted is not None and report.group_id != accepted):
            if not by_check and report is not None and not expected.is_newer(report):
                return expected
            return self._answered_for_another_group(expected, address, by_check)
        self._group = report.group_id
        if self._direct:
            if expected.is_newer(report):
                self._keep(expected, report)
                expected.id = report.own.id if report.own is not None else expected.id
            expected.state = ServerState.UP
            return expected
        server = self._identify(expected, address, report)
        if server is None:
            error = ConnectionError(f"Another server than {expected.name} answered at {address.where}.")
            if by_check:
                self._not_reached(expected, address, error)
            elif expected.at(address) is not None:
                # An address it left says nothing about it.
                self._suspect(expected, error)
            return None
        # A given address belongs to the server that answered there last, though this connection was opened for another.
        holder = next((each for each in self._servers if (at := each.at(address)) is not None and at.given), None)
        if holder is not None:
            if holder is not server:
                self._move_address(holder, KnownAddress(address.where, given=True), server)
            self._ours.add(address.key)
            self._others.discard(address.key)
        server.answered = True
        self._answers_for_the_group(server)
        server.address = server.at(address) or server.address
        newer = server.is_newer(report)
        if newer:
            self._keep(server, report)
        if by_check or (newer and server.state is not ServerState.REFUSED):
            server.state = ServerState.UP
            server.step = 0
            server.pooled = True
        if by_check or newer:
            self._go_by(report if newer else server.report or report, server, newer)
        if by_check:
            # Another check of it that runs, at another address, is of no use now.
            server.check = server.check_due = None
            if server.ping_due is not None:
                return None
            self._ping(server)
        return server

    def _answered_for_another_group(
        self, expected: GroupServer, address: KnownAddress, by_check: bool
    ) -> GroupServer | None:
        if self._direct:
            if self._only_group is None:
                expected.state = ServerState.UP
                return expected
            for call in list(self._calls):
                self._end(call, FailureCode.SERVERS_NOT_ONE_GROUP)
            return None
        # Though the list names the address too: which group the client follows depends on who answered first, and the
        # outcome must not.
        if address.given and address.key not in self._ours and not expected.answered:
            self._others.add(address.key)
        self._cannot_use(expected, address, FailureCode.SERVERS_NOT_ONE_GROUP, None, by_check=by_check)
        return None

    def _answers_for_the_group(self, server: GroupServer) -> None:
        """The client reaches a server, so none of its addresses splits the group, whichever answered first."""
        self._others.difference_update(address.key for address in server.addresses)

    def _identify(self, expected: GroupServer, address: KnownAddress, report: ServerGroup) -> GroupServer | None:
        """The server that wrote a report where `expected` was asked, `None` for another than an address told names."""
        own = None if report.own is None else report.own.id
        if own == expected.id:
            return expected
        if own is None:
            would_name_itself = self.lists(expected) or any(each.id == expected.id for each in report.servers)
            # By the last start that named it: one that named nobody and was taken for it may be another server's.
            if not would_name_itself or expected.start == report.instance:
                return expected
        known = self._named(own)
        if expected.id is None and known is None:
            expected.id = own
            return expected
        if not address.given:
            return None
        return known or self._learn(address, own)

    def _move_address(self, before: GroupServer, address: KnownAddress, to: GroupServer) -> None:
        """Another server than before answered at a given address."""
        before.addresses = [each for each in before.addresses if each.key != address.key]
        self._give(to, address)
        if before.addresses:
            before.address = before.at(before.address) or before.addresses[0]
        elif not self.lists(before):
            self._forget(before, to)
        else:
            # The list may name the same address for it: whoever answers there now, it is not this one, which nobody
            # reaches until it does.
            assert before.id is not None
            told = self._list[before.id]
            before.addresses = [KnownAddress(HostPort(told.host, told.port), given=False)]
            before.address = before.addresses[0]
            self._suspect(before, ConnectionError(f"Another server than {before.name} answered at {address.where}."))

    def _give(self, server: GroupServer, address: KnownAddress) -> None:
        """Add a given address to those that led to a server, ahead of the one the list names."""
        others = [each for each in server.addresses if each.key != address.key]
        server.addresses = [*(each for each in others if each.given), address, *(e for e in others if not e.given)]
        server.address = server.at(server.address) or address

    def _forget(self, server: GroupServer, became: GroupServer | None) -> None:
        server.gone = True
        server.became = became
        server.check = server.check_due = server.ping_due = None
        self._servers.remove(server)
        self._decisions.append(Forget(server))

    def _keep(self, server: GroupServer, report: ServerGroup) -> None:
        """Take a newer report for the server's own."""
        last = server.report
        self._reports += 1
        claimed = last is not None and last.flags & GroupFlags.TAKES_WRITES and last.epoch == report.epoch
        if report.flags & GroupFlags.TAKES_WRITES and not claimed:
            server.claimed_as = self._reports
        starts = server.starts if report.instance in server.starts else (*server.starts, report.instance)
        if report.own is not None:
            # It replaces the starts heard of before its own, those that named nobody among them. One heard of after it
            # may run already, and one that names nobody may be another server's, so that one replaces none.
            place = starts.index(report.instance)
            server.replaced_starts = (*server.replaced_starts, *starts[:place])[-MOST_REPLACED_STARTS:]
            server.start, starts = report.instance, starts[place:]
        # The first is the one that named the server, when one did.
        server.starts = (starts[0], *starts[1:][-MOST_REPLACED_STARTS:])
        server.report = report
        server.reported_as = self._reports

    def _go_by(self, report: ServerGroup, server: GroupServer, newer: bool) -> None:
        """Take a server's report into what the client knows of the group."""
        self._epoch = max(self._epoch, report.epoch)
        if self._revision is None or report.revision > self._revision:
            self._follow(report)
        writable = self._named(None if report.writable is None else report.writable.id)
        if newer and report.epoch == self._epoch and writable is not None and writable.state is ServerState.DOWN:
            self._check_anew(writable)
        self._ask_the_one_before(server)

    def _ask_the_one_before(self, teller: GroupServer) -> None:
        """When another server is named that takes writes in a higher epoch, ask the one that did before whether it
        still answers: it may have frozen or been cut off, and what runs there would wait for its next Ping. One that
        told it itself has just answered."""
        if self._took_writes is None:
            return
        before, epoch = self._took_writes[0].now, self._took_writes[1]
        after = self._named_writable()
        if self._epoch <= epoch or after is None or after is before:
            return
        self._took_writes = None
        if teller is not before and before.state in (ServerState.UP, ServerState.SUSPECT):
            self._decisions.append(ProbeShort(before))

    def _follow(self, report: ServerGroup) -> None:
        """Take a report's list for the group's."""
        listed = [server for server in self._servers if self.lists(server)]
        self._revision = report.revision
        self._list = {each.id: each for each in report.servers}
        for each in report.servers:
            told = KnownAddress(HostPort(each.host, each.port), given=False)
            server = self._named(each.id)
            unnamed = next((s for s in self._servers if s.id is None and s.at(told) is not None), None)
            if unnamed is not None and server is None:
                unnamed.id = each.id
                server = unnamed
            elif unnamed is not None and server is not None:
                for address in unnamed.addresses:
                    self._give(server, address)
                self._forget(unnamed, server)
                if server.state is ServerState.UP:
                    self._answers_for_the_group(server)
                else:
                    server.address = server.addresses[0]
                    self._check_anew(server)
            if server is None:
                self._learn(told, each.id)
            else:
                self._tell(server, told)
                if server.report is not None and server.report.own is None:
                    # What answered before the list named it may have been another server.
                    self._check_anew(server)
        for server in listed:
            if self.lists(server) or server.gone:
                continue
            given = [address for address in server.addresses if address.given]
            if not given:
                self._forget(server, None)
                continue
            server.addresses = given
            server.address = server.at(server.address) or given[0]
            self._close_idle(server)

    def _tell(self, server: GroupServer, told: KnownAddress) -> None:
        """The list names an address for a server."""
        known = server.at(told)
        moved = known is None and any(not each.given for each in server.addresses)
        server.addresses = [each for each in server.addresses if each.given or each.key == told.key]
        if known is None:
            server.addresses.append(told)
        if moved and server.state is not ServerState.UP:
            server.address = server.addresses[0]
            self._check_anew(server)
        else:
            server.address = server.at(server.address) or server.addresses[0]

    def _suspect(self, server: GroupServer, error: BaseException) -> None:
        if self._closed or server.gone or server.state is not ServerState.UP:
            return
        server.failure = ServerFailure(None, error, self._now)
        server.state = ServerState.SUSPECT
        server.ping_due = None
        self._decisions.append(Probe(server))
        self._check_soon(server)

    def _not_reached(self, server: GroupServer, address: KnownAddress, error: BaseException) -> None:
        """A check failed at the address."""
        server.check = None
        self._others.discard(address.key)
        self._turn_from(server, address)
        if server.state is ServerState.UP:
            self._suspect(server, error)
            return
        grows = server.state is ServerState.DOWN and server.step > 0
        server.step = min(server.step * 2, self.timers.down_most_ms) if grows else self.timers.down_first_ms
        self._leave(server, ServerState.DOWN, ServerFailure(None, error, self._now))
        server.check_due = self._with_gap(server, self._now + self._part(server.step))

    def _cannot_use(
        self, server: GroupServer, address: KnownAddress, code: FailureCode, error: BaseException | None, by_check: bool
    ) -> None:
        """The server refused the client, or is none of its group."""
        if code is not FailureCode.SERVERS_NOT_ONE_GROUP:
            self._others.discard(address.key)
        self._turn_from(server, address)
        repeats = server.state is ServerState.REFUSED and not by_check
        self._leave(server, ServerState.REFUSED, ServerFailure(code, error, self._now))
        server.step = 0
        if repeats and (server.check is not None or server.check_due is not None):
            # A connection left from before says again what a check found, which puts off no check to come.
            return
        server.check = None
        server.check_due = self._now + self.timers.refused_ms

    def _leave(self, server: GroupServer, state: ServerState, failure: ServerFailure) -> None:
        server.state = state
        server.failure = failure
        server.ping_due = None
        server.round_trip_ms = None
        self._close_idle(server)
        server.pooled = False

    def _close_idle(self, server: GroupServer) -> None:
        if server.pooled:
            self._decisions.append(CloseIdle(server))

    @staticmethod
    def _turn_from(server: GroupServer, failed: KnownAddress) -> None:
        """Turn to the next address after a failure at the one in use."""
        if server.address.key == failed.key:
            place = next((i for i, each in enumerate(server.addresses) if each.key == failed.key), -1)
            server.address = server.addresses[(place + 1) % len(server.addresses)]

    # Checks

    def _part(self, step: float) -> float:
        """What is waited of a step, drawn from half of it to the whole."""
        return step * (0.5 + self._random() / 2)

    def _with_gap(self, server: GroupServer, at: float) -> float:
        return max(at, server.check_began + self.timers.check_gap_ms)

    def _check_soon(self, server: GroupServer) -> None:
        """Check a server at once, but for the gap between two checks, unless one runs."""
        if server.check is None:
            soon = self._with_gap(server, self._now)
            server.check_due = soon if server.check_due is None else min(server.check_due, soon)

    def _check_anew(self, server: GroupServer) -> None:
        server.step = 0
        self._check_soon(server)

    def _ping(self, server: GroupServer) -> None:
        self._decisions.append(SendPing(server))
        server.ping_due = self._now + self.timers.heartbeat_ms

    # What follows from the facts

    def _settle(self) -> None:
        if self._closed:
            return
        if not self.alone:
            self._start_again()
            self._believe()
            for server in self._servers:
                # One that has neither a watch nor a check to come is checked too, whatever took its watch away.
                if server.ping_due is None and server.check is None and server.check_due is None:
                    self._check_soon(server)
        elif not self._direct:
            # Nothing runs between calls, also when a group was split until its one address stopped answering.
            for server in self._servers:
                server.state = ServerState.UP if server.state is ServerState.UP else ServerState.NEW
                server.check_due = None
        for call in list(self._calls):
            self._answer(call)
        if not self.alone:
            for server in self._servers:
                if server.check_due is not None and server.check_due <= self._now:
                    self._check(server)
        visible = self._visible()
        if visible != self._seen:
            self._seen = visible
            self._decisions.append(Changed())

    def _check(self, server: GroupServer) -> None:
        self._checks += 1
        server.check = self._checks
        server.check_began = self._now
        server.check_due = server.ping_due = None
        self._decisions.append(Check(server, server.address, server.check))

    def _visible(self) -> object:
        """What the application can see of the servers, but for their round trips and failures."""
        return self.state, tuple(
            (
                server.id,
                server.address.key,
                server.state,
                server is self._writable,
                None
                if server.report is None
                else (server.report.epoch, server.report.staleness_ms, server.report.reason),
            )
            for server in self._servers
        )

    def _speaking(self) -> list[tuple[GroupServer, ServerGroup]]:
        """The servers that are up, each with its report."""
        return [
            (server, server.report)
            for server in self._servers
            if server.state is ServerState.UP and server.report is not None
        ]

    def _another_epoch(self) -> int | None:
        """The epoch the servers that are up say, when it is below the highest one known and one takes writes in it."""
        said = max((report.epoch for _, report in self._speaking()), default=-1)
        return said if said < self._epoch and any(server.claims(said) for server in self._servers) else None

    def _epoch_due(self) -> float | None:
        return None if self._another_epoch_since is None else self._another_epoch_since + 2 * self.timers.heartbeat_ms

    def _list_due(self) -> float | None:
        return None if self._list_unsaid_since is None else self._list_unsaid_since + 2 * self.timers.heartbeat_ms

    def _start_again(self) -> None:
        """Go on from an epoch below the one known, or from another list, once that is all anybody up has said for two
        heartbeats without a break."""
        while True:
            speaking = self._speaking()
            epoch = self._another_epoch()
            has_list = not speaking or any(report.revision == self._revision for _, report in speaking)
            self._another_epoch_since = None if epoch is None else self._since(self._another_epoch_since)
            self._list_unsaid_since = None if has_list else self._since(self._list_unsaid_since)
            epoch_due, list_due = self._epoch_due(), self._list_due()
            if epoch is not None and epoch_due is not None and epoch_due <= self._now:
                self._epoch = epoch
                self._positions.forget(self._now)
                saying = [report for _, report in speaking if report.epoch == epoch]
            elif list_due is not None and list_due <= self._now:
                saying = [report for _, report in speaking]
            else:
                return
            self._another_epoch_since = self._list_unsaid_since = None
            self._follow(max(saying, key=lambda report: report.revision))

    def _since(self, since: float | None) -> float:
        return self._now if since is None else since

    def _believe(self) -> None:
        """Work out which server takes writes: of two that claim one epoch the first believed, and after it the one
        whose claim came first."""
        claiming = [server for server in self._servers if server.claims(self._epoch)]
        if self._writable not in claiming:
            self._writable = min(claiming, key=lambda server: server.claimed_as, default=None)
        if self._writable is not None:
            self._took_writes = self._writable, self._epoch
            for server in self._servers:
                if server.carries:
                    server.carries = False
                    self._decisions.append(CloseCarrying(server))

    def _named_writable(self) -> GroupServer | None:
        """The server the newest report of the highest epoch names as taking writes."""
        saying = [
            server for server in self._servers if server.report is not None and server.report.epoch == self._epoch
        ]
        newest = max(saying, key=lambda server: server.reported_as, default=None)
        if newest is None or newest.report is None or newest.report.writable is None:
            return None
        return self._named(newest.report.writable.id)

    # Calls

    def _tell_call(self, call: GroupCall, answer: Given | Failed | None) -> None:
        call.answer = answer
        call.waits = answer is None
        self._decisions.append(Answered(call, answer))

    def _end(self, call: GroupCall, code: FailureCode, error: BaseException | None = None) -> None:
        self._calls.pop(call, None)
        self._tell_call(call, Failed(code, error))

    @staticmethod
    def _did_not_carry(call: GroupCall, route: Route, server: GroupServer) -> bool:
        """Whether the connection was to be carried on, which this server did not do and is not asked again."""
        if route.through:
            call.did_not_carry.add(server)
            call.answer = None
        return route.through

    def _refuses_after(self, ask: Ask) -> bool:
        """Whether the position a call asks for is no position of its database. Its group is known only once a server
        told of it."""
        if ask.after is None:
            return False
        position = parse_position(ask.after)
        group = self._group or self._only_group
        known = group is not None or self._single
        return (
            position is None
            or not same_database(position.database, ask.database)
            or (known and position.group != group)
        )

    def _answer(self, call: GroupCall) -> None:
        """Tell a call what follows for it, when that is something new."""
        if self._refuses_after(call.ask):
            self._end(call, FailureCode.AFTER)
        elif self.alone:
            if call.answer is None:
                self._tell_call(call, Given(self._servers[0], self._servers[0].address, through=False))
        elif self._others:
            # Only a call that has its connection already runs on while the group is split.
            self._end(call, FailureCode.SERVERS_NOT_ONE_GROUP)
        elif all(server.state is ServerState.REFUSED for server in self._servers):
            if call.refused_user is not None:
                self._end(call, FailureCode.CREDENTIALS, call.refused_user)
            else:
                refusal = self._latest_refusal()
                code = FailureCode.SERVERS_NOT_ONE_GROUP if refusal is None or refusal.code is None else refusal.code
                self._end(call, code, None if refusal is None else refusal.error)
        elif not self._goes_on(call):
            self._give_server(call)

    def _goes_on(self, call: GroupCall) -> bool:
        """Whether a call that opens a connection still wants the server it was given."""
        given = call.answer
        if not isinstance(given, Given):
            return False
        server = given.server.now
        address = server.at(given.address)
        if not server.gone and address is not None and self._still_fits(call, server, given.through):
            call.answer = Given(server, address, given.through)
            if self._now >= call.deadline:
                self._end(call, FailureCode.OPENING, call.opening)
            return True
        lost_writes = server.report is None or not (
            server.report.flags & GroupFlags.TAKES_WRITES and server.report.epoch == self._epoch
        )
        if call.given_as_writable and lost_writes and not call.started_again:
            call.started_again = True
            call.deadline = self._now + self.timers.select_ms
        call.answer = None
        call.waits = False
        return False

    def _give_server(self, call: GroupCall) -> None:
        if self._now >= call.deadline:
            self._end_in_time(call)
            return
        fitting = self._fitting(call)
        through = not fitting
        servers = fitting
        if through:
            # Of those that may carry it, the ones it failed on count only when no other may.
            carriers = self._carrying(call)
            servers = [server for server in carriers if server not in call.failed_on] or carriers
        if servers:
            server = self._draw(servers, call.draw)
            server.carries = server.carries or through
            call.given_as_writable = server is self._writable
            call.paused_on.pop(server, None)
            self._tell_call(call, Given(server, server.address, through))
        elif not call.waits:
            first = not any(other.waits for other in self._calls)
            self._tell_call(call, None)
            if first:
                for server in self._servers:
                    if server.state is ServerState.DOWN:
                        self._check_anew(server)

    def _end_in_time(self, call: GroupCall) -> None:
        """The time to choose a server is over."""
        refusal = self._latest_refusal()
        if call.busy is not None and any(until >= self._now for until in call.paused_on.values()):
            self._end(call, FailureCode.CONNECT_BUSY, call.busy)
        elif call.attempts is not NO_ATTEMPTS and self._fitting(call, after_pauses=True):
            self._end(call, FailureCode.LAST)
        elif call.refused_user is not None:
            self._end(call, FailureCode.CREDENTIALS, call.refused_user)
        elif call.declined is not None:
            self._end(call, FailureCode.CONNECT_REFUSED, call.declined)
        elif any(server.state is ServerState.UP for server in self._servers):
            reads = call.ask.reads != "writable"
            self._end(call, FailureCode.NO_READABLE_SERVER if reads else FailureCode.NO_WRITABLE_SERVER)
        elif refusal is not None and refusal.code is not None:
            self._end(call, refusal.code, refusal.error)
        else:
            self._end(call, FailureCode.NO_SERVER_ANSWERED)

    def _latest_refusal(self) -> ServerFailure | None:
        """The latest refusal of the user or of a certificate by a server that is refused now."""
        refusals = [
            server.failure
            for server in self._servers
            if server.state is ServerState.REFUSED
            and server.failure is not None
            and server.failure.code in (FailureCode.CREDENTIALS, FailureCode.CERTIFICATE)
        ]
        return max(reversed(refusals), key=lambda failure: failure.at, default=None)

    def _serves(self, server: GroupServer, ask: Ask) -> bool:
        """Whether a server that only reads serves a declared read."""
        report = server.report
        if (
            server.state is not ServerState.UP
            or report is None
            or report.flags & GroupFlags.TAKES_WRITES
            or report.epoch != self._epoch
            or not self.lists(server)
        ):
            return False
        if ask.staleness_ms is None:
            return bool(report.flags & GroupFlags.CURRENT_READS)
        allowed = max(ask.staleness_ms, self.timers.stale_floor_ms)
        age = report.staleness_ms
        return bool(report.flags & GroupFlags.STALE_READS) and age is not None and age <= allowed

    def _still_fits(self, call: GroupCall, server: GroupServer, through: bool) -> bool:
        if through:
            return server in self._carrying(call)
        if server is self._writable:
            return call.may_write
        if call.only_writable:
            return server in self._fitting(call)
        return self._serves(server, call.ask)

    def _paused(self, call: GroupCall) -> set[GroupServer]:
        """The servers a call asks again only after a pause that still runs, also to have it carried on."""
        return {server for server, until in call.paused_on.items() if until > self._now}

    def _fitting(self, call: GroupCall, after_pauses: bool = False) -> list[GroupServer]:
        """The servers a call may be given now, or `after_pauses`, of which it draws one: none of them one it is to ask
        again only after a pause."""
        paused = set() if after_pauses else self._paused(call)
        writable = self._writable
        failed_on = call.failed_on
        if call.only_writable:
            if writable is None:
                return []
            # Two that claim one epoch break the protocol: a call the one believed refused goes to the other.
            claiming = [server for server in self._servers if server.claims(self._epoch) and server not in failed_on]
            server = claiming[0] if writable in failed_on and claiming else writable
            return [] if server in paused else [server]
        reads = call.ask.reads
        writer = [writable] if writable is not None and call.may_write and writable not in paused else []
        left = [each for each in self._servers if self._serves(each, call.ask) and each not in call.declined_by]
        readers = [server for server in left if server not in paused]
        fresh_writer = [server for server in writer if server not in failed_on]
        fresh = [server for server in readers if server not in failed_on]
        order: list[list[GroupServer]]
        if reads == "read-only":
            # The one that takes writes has the last word on what every other refused.
            order = [fresh, readers, [] if left else writer]
        elif reads == "prefer-writable" or failed_on:
            # A read that failed on one server goes on to the one that takes writes, and to another that only reads
            # after it.
            order = [fresh_writer, fresh, writer, readers]
        elif reads == "nearest":
            order = [[*fresh, *fresh_writer]]
        else:
            order = [fresh, fresh_writer]
        return next((servers for servers in order if servers), [])

    def _carrying(self, call: GroupCall) -> list[GroupServer]:
        """The servers that may carry a call on to the one that takes writes, which the client cannot reach itself."""
        named = self._named_writable() if self._writable is None and call.may_write else None
        if named is None or named.state not in (ServerState.DOWN, ServerState.REFUSED):
            return []
        out = call.did_not_carry | self._paused(call)
        return [
            server
            for server, report in self._speaking()
            if report.epoch == self._epoch and self.lists(server) and server not in out
        ]

    def _draw(self, servers: Sequence[GroupServer], draw: tuple[float, float]) -> GroupServer:
        """Of two drawn at random among the fastest, the one with fewer connections in use."""
        measured = [server.round_trip_ms for server in servers if server.round_trip_ms is not None]
        slowest = min(measured, default=0) + self.timers.latency_window_ms
        near = sorted(
            (server for server in servers if server.round_trip_ms is None or server.round_trip_ms <= slowest),
            key=lambda server: server.name,
        )
        first = int(draw[0] * len(near))
        second = int(draw[1] * (len(near) - 1))
        one = near[first]
        if len(near) == 1:
            return one
        other = near[second + 1 if second >= first else second]
        return other if other.in_use < one.in_use else one
