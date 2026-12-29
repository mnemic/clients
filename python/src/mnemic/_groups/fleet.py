# SPDX-License-Identifier: Apache-2.0
"""The connections of a pool to the servers it knows: which are idle, in use or being opened, who waits for one, and
which one watches each server.

No I/O and no clock of its own, as the rules it asks (`GroupRules`): the blocking pool calls it under one lock and the
`asyncio` one between two turns of its loop. Each call takes the time and carries out in memory what the rules decide;
what a socket has to do for it is left in `work`, for the pool to do afterwards.
"""

from __future__ import annotations

import collections
import copy
from collections.abc import Callable, Iterator
from dataclasses import dataclass
from typing import Final, Generic, Protocol, TypeAlias, TypeVar

from mnemic._client import HOLDS, PendingAnswer
from mnemic._groups.again import Ending, Repeats, attempt_of
from mnemic._groups.position import Position
from mnemic._groups.repeats import Next, Work
from mnemic._groups.rules import (
    Answered,
    Changed,
    Check,
    CloseCarrying,
    CloseIdle,
    Forget,
    GroupRules,
    Probe,
    ProbeShort,
    Route,
    SendPing,
)
from mnemic._groups.servers import Ask, Failed, FailureCode, Given, GroupCall, GroupServer, ServerState
from mnemic._groups.settings import GroupSettings
from mnemic._groups.view import ServerInfo, no_server, view
from mnemic._transaction import RetryPolicy
from mnemic.errors import (
    COMMIT_OUTCOME_UNKNOWN,
    ConnectionFailedError,
    ErrorClass,
    InterfaceError,
    MnemicError,
    NoServerError,
    PoolExhaustedError,
    ServerError,
    SessionEndedError,
    SessionTerminatedError,
)
from mnemic.protocol.events import RequestFailed
from mnemic.protocol.frames import DeclaredRead, ErrorFrame, MqlOk, ResultEnd
from mnemic.protocol.group import GroupFlags, ServerGroup

__all__ = ["Close", "Fleet", "Held", "Judge", "Ping", "Pooled", "Ticket", "Watch", "pool_closed"]

MOST_OPENING: Final = 2
"""The connections opened at once to one server of a group."""
_OUT_OF_TIME: Final = (
    FailureCode.OPENING,
    FailureCode.NO_WRITABLE_SERVER,
    FailureCode.NO_READABLE_SERVER,
    FailureCode.NO_SERVER_ANSWERED,
)
"""What a call fails with whose time to choose a server ended."""
_SILENCE_STEPS: Final = 10
"""The steps in which the shortest time a Ping may go unanswered is counted. A process that stood still, or whose event
loop did, finds that time over before it has read what arrived meanwhile, so no step counts for more than its length."""
UNANSWERED: Final = "The server did not answer a Ping in time; the connection is closed."


class Pooled(Protocol):
    """What the fleet asks of a connection, none of it with a wait or a lock."""

    @property
    def _reusable(self) -> bool: ...
    @property
    def _last_received(self) -> float: ...
    @property
    def busy(self) -> bool: ...
    @property
    def _group_report(self) -> ServerGroup | None: ...


C = TypeVar("C", bound=Pooled)


class Held(Generic[C]):
    """A connection of the pool, idle or in use."""

    __slots__ = (
        "alive_at",
        "asks",
        "connection",
        "failed",
        "leased_at",
        "pinged",
        "place",
        "pong",
        "probed_at",
        "retires",
        "silent_at",
        "since",
        "through",
        "way_out",
        "within",
    )

    def __init__(self, connection: C, place: Place[C], through: bool) -> None:
        self.connection = connection
        self.place = place
        self.through = through
        """Whether another server may serve its session, which its `Connect` left open."""
        self.since = 0.0
        """When it was given back, in seconds."""
        self.leased_at = 0.0
        self.alive_at = 0.0
        """When it was leased, or seen to be alive, in milliseconds."""
        self.silent_at = 0.0
        """The count of `Fleet` at which a Ping without an answer is silence."""
        self.probed_at: float | None = None
        """When it was sent a Ping, and has not moved since as far as is known."""
        self.pinged = False
        """Whether that Ping left, and did not have to wait behind what was still on its way out."""
        self.pong = PendingAnswer(0)
        """Holds the Pong once it arrived."""
        self.within = 0.0
        """The milliseconds after which it is silent when nothing moves, once it was sent a Ping."""
        self.way_out = 0.0
        """How far what was on its way out had come then, a mark that changes with it."""
        self.retires = False
        """Whether it is closed once it is given back."""
        self.failed = False
        """Whether the rules were told of its end."""
        self.asks = False
        """Whether it carries a question about a transaction, which ends with the pool."""


class Place(Generic[C]):
    """The pool of one server."""

    __slots__ = ("idle", "opening", "queue", "server", "used")

    def __init__(self, server: GroupServer) -> None:
        self.server = server
        self.idle: collections.deque[Held[C]] = collections.deque()
        self.used = 0
        self.opening = 0
        self.queue: collections.deque[Ticket[C]] = collections.deque()
        """The calls that wait for a connection to it, in the order they came."""

    @property
    def size(self) -> int:
        return len(self.idle) + self.used + self.opening

    def wake(self) -> None:
        """Let the first that waits look again."""
        if self.queue:
            self.queue[0].wake()


class Ticket(Generic[C]):
    """One attempt's wait for a connection."""

    __slots__ = (
        "abort",
        "after",
        "began",
        "call",
        "ended",
        "fits",
        "fitted_at",
        "full_until",
        "gave_up",
        "held",
        "opens",
        "place",
        "queued",
        "route",
        "unsent",
        "until",
        "wait",
        "wake",
    )

    def __init__(self, call: GroupCall, repeats: Repeats, wake: Callable[[], None], began: float, wait: float) -> None:
        self.call = call
        self.after = repeats.failure
        """What the attempt before it failed with."""
        self.unsent = not repeats.written
        """Whether nothing of the work was sent in any attempt before."""
        self.wake = wake
        self.began = began
        """When it began to wait, in milliseconds."""
        self.wait = wait
        """The milliseconds it waits for a pool that is full."""
        self.until = None if repeats.until is None else repeats.until * 1000
        """When the caller's own time is over."""
        self.gave_up = False
        """Whether the caller waits no longer."""
        self.fits: Given | None = None
        """The server it was given last, and when, in milliseconds."""
        self.fitted_at = began
        self.full_until: float | None = None
        self.queued: Place[C] | None = None
        """The pool in whose queue it stands."""
        self.place: Place[C] | None = None
        """The pool it opens a connection for, along `route`."""
        self.route: Route | None = None
        self.opens = False
        """Whether it began to open a connection, which is what fails when its time ends then."""
        self.abort: Callable[[], None] | None = None
        """Ends the opening, whose server the call gave up."""
        self.ended = False
        """Whether that was done, whatever server the call has by now."""
        self.held: Held[C] | None = None
        """The connection it was given."""

    def give_up(self) -> None:
        """The caller waits no longer: end the opening that runs, and have the call look."""
        self.gave_up = True
        self.end_opening()

    def end_opening(self) -> None:
        """End the opening that runs. It may have come to its end just now, with a connection that is of no more use."""
        abort, self.abort = self.abort, None
        if abort is not None:
            self.ended = True
            abort()

    def moved(self) -> bool:
        """Whether the call no longer wants the connection it opens. One whose opening was ended for a move may have
        the same server again before it notices."""
        if self.gave_up or self.ended:
            return True
        given, route = self.call.answer, self.route
        if route is None:
            return False
        return (
            not isinstance(given, Given)
            or given.server.now is not route.server.now
            or given.address.key != route.address.key
            or given.through != route.through
        )


class Watch(Generic[C]):
    """The connection that tells what becomes of one server."""

    __slots__ = ("connection", "pings", "server")

    def __init__(self, server: GroupServer, connection: C) -> None:
        self.server = server
        self.connection = connection
        self.pings: collections.deque[tuple[float, float, PendingAnswer]] = collections.deque()
        """The Pings sent and not answered, each with its time and the count at which it is silence."""


@dataclass(frozen=True, slots=True)
class Close(Generic[C]):
    """Close a connection; for a bound that passed, when there is one."""

    connection: C
    bound: TimeoutError | None = None


@dataclass(frozen=True, slots=True)
class Ping(Generic[C]):
    """Send a Ping on a watch, which is silent `within` so many milliseconds without a Pong."""

    watch: Watch[C]
    within: float


@dataclass(frozen=True, slots=True)
class Judge(Generic[C]):
    """Look at a connection in use: with `probe`, send it a Ping, and without one, close it unless something arrived
    since it was sent one. A connection whose caller takes nothing for a while is alive as far as anyone knows."""

    held: Held[C]
    probe: bool
    since: float


Job: TypeAlias = "Check | Ping[C] | Judge[C] | Close[C]"


def pool_closed() -> InterfaceError:
    return InterfaceError("The pool is closed.")


class Fleet(Generic[C]):
    """The servers of a pool and its connections to them."""

    def __init__(
        self,
        settings: GroupSettings,
        *,
        random: Callable[[], float],
        max_size: int,
        trusts_fingerprints: bool,
        exhausted: Callable[[Place[C], float], PoolExhaustedError],
    ) -> None:
        self.rules = GroupRules(
            settings.addresses,
            random=random,
            direct=settings.direct,
            group=settings.group,
            own_writes=settings.own_writes,
            trusts_fingerprints=trusts_fingerprints,
            timers=settings.timers,
        )
        self.timers = settings.timers
        self.random = random
        self.work: list[Job[C]] = []
        self.changed = False
        """Whether the application is to be told of the servers."""
        self.watches: dict[GroupServer, Watch[C]] = {}
        self.used: dict[int, Held[C]] = {}
        """The connections in use, by the identity of each."""
        self.closed = False
        self._max_size = max_size
        self._exhausted = exhausted
        self._places: dict[GroupServer, Place[C]] = {}
        self._tickets: dict[GroupCall, Ticket[C]] = {}
        self._step = min(self.timers.pong_ms, self.timers.short_pong_ms) / _SILENCE_STEPS
        self._counted = 0.0
        """The milliseconds in which an answer could be read, counted in steps."""
        self._looked_at = 0.0

    # What the pool holds

    @property
    def idle_count(self) -> int:
        return sum(len(place.idle) for place in self._places.values())

    @property
    def opening_count(self) -> int:
        return sum(place.opening for place in self._places.values())

    @property
    def waiting(self) -> int:
        """The calls that wait for a connection of a pool that has none to spare, or for a server."""
        return sum(1 for each in self._tickets.values() if each.route is None and each.held is None)

    def servers(self) -> tuple[ServerInfo, ...]:
        return view(self.rules.facts())

    def _place(self, server: GroupServer) -> Place[C]:
        place = self._places.get(server)
        if place is None:
            place = self._places[server] = Place(server)
        return place

    # Time

    @property
    def due(self) -> float | None:
        """When the next timer is due, in milliseconds, `None` while none runs."""
        if self.closed or self.rules.alone:
            return None
        times = [self.rules.due]
        times += [self._counts_to(watch.pings[0][1]) for watch in self.watches.values() if watch.pings]
        times += [
            held.alive_at + self.timers.heartbeat_ms if held.probed_at is None else self._counts_to(held.silent_at)
            for held in self.used.values()
        ]
        times += [each.until for each in self._tickets.values() if each.route is not None and not each.gave_up]
        return min((time for time in times if time is not None), default=None)

    def _count(self, now: float) -> None:
        """Count the time since the last look, up to one step."""
        self._counted += min(max(now - self._looked_at, 0), self._step)
        self._looked_at = max(now, self._looked_at)

    def _counts_to(self, count: float) -> float:
        """When to look next on the way to a count."""
        return self._looked_at + min(max(count - self._counted, 0), self._step)

    def _silent_at(self, now: float, within: float) -> float:
        """The count at which nothing has moved from now on `within` so many milliseconds."""
        self._count(now)
        return self._counted + within

    def pinged(self, watch: Watch[C], waiter: PendingAnswer, now: float, within: float) -> None:
        """A watch sends a Ping, whose Pong `waiter` holds."""
        watch.pings.append((now, self._silent_at(now, within), waiter))

    def advance(self, now: float) -> None:
        """Act on every timer due by `now`."""
        if self.closed:
            return
        self.rules.advance(now)
        self._count(now)
        if not self.rules.alone:
            for watch in list(self.watches.values()):
                if watch.pings and watch.pings[0][1] <= self._counted:
                    unanswered = TimeoutError(UNANSWERED)
                    self.work.append(Close(watch.connection, unanswered))
                    self.watch_ended(now, watch, unanswered)
            for held in self.used.values():
                self._look(held, now)
            for ticket in self._tickets.values():
                if ticket.until is not None and ticket.until <= now and ticket.route is not None:
                    ticket.give_up()
        self._carry_out()

    def _look(self, held: Held[C], now: float) -> None:
        if held.probed_at is not None:
            if held.pong.events:
                self.alive(held, now)
            elif held.connection._last_received * 1000 > held.probed_at:
                # The Pong waits behind what arrives, which begins the time anew.
                held.probed_at, held.silent_at = now, self._silent_at(now, held.within)
            elif held.silent_at <= self._counted:
                self.work.append(Judge(held, False, held.probed_at))
                # Looked at again a while later, should whoever judges it be late.
                held.probed_at, held.silent_at = now, self._silent_at(now, held.within)
        elif held.alive_at + self.timers.heartbeat_ms <= now:
            if held.connection.busy:
                self._probe(held, now, held.within)
            else:
                held.alive_at = now

    def _probe(self, held: Held[C], now: float, within: float) -> None:
        self.work.append(Judge(held, True, now))
        held.within = within
        held.pinged = False
        held.pong = PendingAnswer(0)
        held.probed_at, held.silent_at = now, self._silent_at(now, within)

    def _ask_soon(self, server: GroupServer) -> None:
        """Ask a server that another took over from whether it still answers. A Ping that waits for its Pong already is
        not sent twice, and waits no longer than the short time from now on."""
        now, short = self.rules.now, self.timers.short_pong_ms
        silent_at = self._silent_at(now, short)
        watch = self.watches.get(server)
        if watch is not None and watch.pings:
            sent_at, silent, waiter = watch.pings[0]
            watch.pings[0] = sent_at, min(silent, silent_at), waiter
        elif watch is not None:
            self.work.append(Ping(watch, short))
        for held in self.used.values():
            if held.place.server is not server or not held.connection.busy:
                continue
            if held.probed_at is None:
                self._probe(held, now, short)
            else:
                held.within, held.silent_at = short, min(held.silent_at, silent_at)

    def alive(self, held: Held[C], now: float) -> None:
        """A connection in use moved since it was sent a Ping. While its Pong is still to come, the time begins anew. A
        Ping that never left is sent again soon."""
        if held.pinged and not held.pong.events and held.connection.busy:
            held.probed_at, held.silent_at = now, self._silent_at(now, held.within)
            return
        heartbeat = self.timers.heartbeat_ms
        held.probed_at = None
        if held.pinged:
            held.alive_at = now
            held.within = self.timers.pong_ms
        else:
            held.alive_at = now - heartbeat + min(held.within, heartbeat / 2)

    def silent(self, held: Held[C], now: float, error: BaseException) -> bool:
        """Nothing arrived on a connection in use since it was sent a Ping. Returns whether it is to be closed, which it
        is not when its caller gave it back meanwhile."""
        if self.used.get(id(held.connection)) is not held or held.probed_at is None:
            return False
        self.ended(held.connection, error, now)
        return True

    # Calls

    def call(self, now: float, repeats: Repeats, wake: Callable[[], None], wait: float) -> Ticket[C]:
        """A call asks for a connection."""
        draw = (self.random(), self.random())
        call = self.rules.choose(now, repeats.ask, draw, goes_on_from=repeats.call, refused_user=repeats.refused_user)
        repeats.call = call
        ticket: Ticket[C] = Ticket(call, repeats, wake, now, wait)
        self._tickets[call] = ticket
        self._carry_out()
        return ticket

    def step(self, ticket: Ticket[C], now: float) -> C | Route | None:
        """What the call does now: take the connection, open one along the route, or wait until it is woken or
        `until` passed. Raises when it ended without a connection."""
        self.advance(now)
        answer = ticket.call.answer
        if isinstance(answer, Failed):
            stood = self._unqueue(ticket)
            self._tickets.pop(ticket.call, None)
            if stood is not None and stood.size >= self._max_size and answer.code in _OUT_OF_TIME:
                # Its time ended behind the application's own full pool, and no server failed it.
                raise self._exhausted(stood, (now - ticket.began) / 1000) from ticket.after
            raise self._failure(ticket, answer, now)
        if answer is None:
            self._unqueue(ticket)
            return None
        if answer != ticket.fits:
            ticket.fits, ticket.fitted_at = answer, now
        place = self._place(answer.server.now)
        if ticket.queued is not place:
            self._unqueue(ticket)
        if not place.queue or place.queue[0] is ticket:
            got = self._take(place, ticket, answer, now)
            if got is not None:
                self._unqueue(ticket)
                return got
        full = place.size >= self._max_size
        if ticket.queued is None:
            place.queue.append(ticket)
            ticket.queued = place
        if full and ticket.full_until is None:
            ticket.full_until = now + ticket.wait
        if ticket.full_until is not None and now >= ticket.full_until and (full or self.rules.alone):
            self.leave(ticket, now)
            raise self._exhausted(place, (now - ticket.began) / 1000) from ticket.after
        return None

    def until(self, ticket: Ticket[C]) -> float | None:
        """When a call that waits looks again though nothing woke it: the pool it waits for stayed full. The time to
        choose a server is the rules' own."""
        return ticket.full_until if ticket.queued is not None else None

    def _take(self, place: Place[C], ticket: Ticket[C], given: Given, now: float) -> C | Route | None:
        """An idle connection to a server, or the route to open one along when there is room for one more."""
        while (
            held := next((each for each in reversed(place.idle) if each.through is given.through), None)
        ) is not None:
            place.idle.remove(held)
            if not held.connection._reusable:
                self.work.append(Close(held.connection))
                continue
            ticket.held = held
            self._use(held, now)
            return held.connection
        if place.size >= self._max_size and place.idle:
            # What is idle is of the other kind, through this server or not.
            self.work.append(Close(place.idle.popleft().connection))
        if place.size >= self._max_size or (not self.rules.alone and place.opening >= MOST_OPENING):
            return None
        place.opening += 1
        ticket.place = place
        ticket.route = Route(given.server.now, given.address, through=given.through)
        ticket.opens = True
        return ticket.route

    def _use(self, held: Held[C], now: float) -> None:
        held.place.used += 1
        held.alive_at = now
        held.probed_at = None
        held.within = self.timers.pong_ms
        held.asks = False
        self.used[id(held.connection)] = held
        self.rules.in_use(held.place.server, held.place.used)

    def _unuse(self, held: Held[C]) -> None:
        self.used.pop(id(held.connection), None)
        held.place.used -= 1
        self.rules.in_use(held.place.server, held.place.used)
        held.place.wake()

    def _unqueue(self, ticket: Ticket[C]) -> Place[C] | None:
        """Take a call out of the queue it stands in, and let the next one look; returns the pool it waited for."""
        place, ticket.queued = ticket.queued, None
        if place is not None:
            place.queue.remove(ticket)
            place.wake()
        return place

    def opened(self, ticket: Ticket[C], connection: C, now: float) -> C | None:
        """The connection a call opened is ready. Returns it when the call takes it; otherwise it is in the pool of the
        server that answered, or closed, and the call goes on."""
        ended = ticket.ended
        route = self._not_opening(ticket)
        server = self.rules.report(now, route, connection._group_report)
        self._carry_out()
        if server is None or ended:
            self.work.append(Close(connection))
            return None
        held = Held(connection, self._place(server.now), route.through)
        # That very report may have moved the call, to another server or through this one.
        given = ticket.call.answer
        if isinstance(given, Given) and given.server.now is server.now and given.through is route.through:
            ticket.held = held
            self._use(held, now)
            return connection
        held.since = now / 1000
        held.place.idle.append(held)
        held.place.wake()
        return None

    def _not_opening(self, ticket: Ticket[C]) -> Route:
        place, route = ticket.place, ticket.route
        assert place is not None
        assert route is not None
        ticket.place = ticket.route = ticket.abort = None
        ticket.ended = False
        place.opening -= 1
        place.wake()
        return route

    def not_opened(self, ticket: Ticket[C], error: BaseException, now: float) -> bool:
        """The connection of a call did not open. Returns whether the call goes on: a failure of the client's own ends
        it. That says nothing of the server, and neither does the end of an opening the call gave up."""
        gave_up = ticket.moved()
        route = self._not_opening(ticket)
        if gave_up or self.closed:
            return True
        if not isinstance(error, (MnemicError, TimeoutError)):
            return False
        self._refusal(now, route, error, ticket.call)
        self._carry_out()
        return True

    def _refusal(self, now: float, route: Route, error: BaseException, call: GroupCall | None) -> None:
        """Sort what a `Connect` failed with."""
        if isinstance(error, ConnectionFailedError) and error.untrusted_certificate:
            self.rules.refused(now, route, FailureCode.CERTIFICATE, error, call)
        elif isinstance(error, ServerError) and error.code == "AUTHENTICATION_FAILED":
            self.rules.refused(now, route, FailureCode.CREDENTIALS, error, call)
        elif (
            isinstance(error, ServerError)
            and not isinstance(error, (SessionEndedError, SessionTerminatedError))
            and error.error_class in (ErrorClass.TRANSIENT, ErrorClass.RESOURCE_PRESSURE)
        ):
            self.rules.busy(now, route, error, call)
        elif (
            call is None
            or not isinstance(error, ServerError)
            or isinstance(error, (SessionEndedError, SessionTerminatedError))
        ):
            self.rules.not_opened(now, route, error, call)
        else:
            self.rules.declined(now, route, error, call)

    def ready(self, ticket: Ticket[C], now: float) -> GroupServer:
        """The call has its connection and leaves; returns the server it runs on."""
        assert ticket.held is not None
        self._tickets.pop(ticket.call, None)
        self.rules.left(now, ticket.call)
        self._carry_out()
        return ticket.held.place.server.now

    def not_ready(self, ticket: Ticket[C]) -> None:
        """The idle connection a call took turned out to be of no use, and the call goes on."""
        held, ticket.held = ticket.held, None
        assert held is not None
        if id(held.connection) in self.used:
            self._unuse(held)
        self.work.append(Close(held.connection))

    def leave(self, ticket: Ticket[C], now: float) -> None:
        """The caller gave up."""
        if ticket.route is not None:
            self._not_opening(ticket)
        if ticket.held is not None:
            self.not_ready(ticket)
        self._unqueue(ticket)
        self._tickets.pop(ticket.call, None)
        self.rules.left(now, ticket.call)
        self._carry_out()

    def _failure(self, ticket: Ticket[C], answer: Failed, now: float) -> BaseException:
        """The error of a call that ended without a server."""
        waited = (now - ticket.began) / 1000
        match answer.code:
            case FailureCode.CLOSED:
                return pool_closed()
            case FailureCode.AFTER:
                return ValueError(
                    "The position to read after is none of this client's group and database: give the text a pool of "
                    "the same database returned as its position."
                )
            case (
                FailureCode.OPENING
                | FailureCode.CONNECT_REFUSED
                | FailureCode.CONNECT_BUSY
                | FailureCode.CREDENTIALS
                | FailureCode.CERTIFICATE
            ) if answer.error is not None:
                if self.rules.alone or answer.error is ticket.call.opening:
                    return answer.error
                # Several calls may fail with what one check met, each with an error of its own.
                error = copy.copy(answer.error)
                error.__cause__ = answer.error.__cause__
                return error
            case FailureCode.OPENING if ticket.after is not None and not ticket.opens:
                # Its pause was over just before its time was, so nothing failed after its last attempt.
                return ticket.after
            case FailureCode.OPENING:
                return ConnectionFailedError(f"No connection to a server opened within {waited:.3g} s.")
            case FailureCode.LAST if ticket.after is not None:
                return ticket.after
            case code:
                return self._no_server(code, ticket, now)

    def _no_server(self, code: FailureCode, ticket: Ticket[C], now: float) -> NoServerError:
        error = no_server(code, self.rules.facts(), now, (now - ticket.began) / 1000, ticket.unsent)
        error.__cause__ = ticket.after
        return error

    def full(self, ticket: Ticket[C], now: float) -> PoolExhaustedError | None:
        """The error of a caller whose own time ended behind the application's own full pool, `None` elsewhere."""
        place = ticket.queued
        if place is None or place.size < self._max_size:
            return None
        return self._exhausted(place, (now - ticket.began) / 1000)

    def found_none(self, ticket: Ticket[C], now: float) -> NoServerError:
        """The error of a caller whose own time to wait for a server is over."""
        if not any(server.state is ServerState.UP for server in self.rules.servers):
            code = FailureCode.NO_SERVER_ANSWERED
        elif ticket.call.ask.reads == "writable":
            code = FailureCode.NO_WRITABLE_SERVER
        else:
            code = FailureCode.NO_READABLE_SERVER
        return self._no_server(code, ticket, now)

    # Connections in use

    def returned(self, connection: C, reusable: bool, now: float) -> float | None:
        """A connection is given back. Returns the seconds it was in use, or `None` for one that is not in use."""
        held = self.used.get(id(connection))
        if held is None or held.connection is not connection:
            return None
        self._unuse(held)
        server = held.place.server
        keeps = (
            reusable
            and not self.closed
            and not held.retires
            and not server.gone
            and (self.rules.alone or server.state in (ServerState.UP, ServerState.SUSPECT))
        )
        if keeps:
            held.since = now / 1000
            held.place.idle.append(held)
            held.place.wake()
        else:
            self.work.append(Close(connection))
        return now / 1000 - held.leased_at

    def ended(self, connection: C, error: BaseException, now: float) -> None:
        """A connection in use ended, or read that its session does."""
        held = self.used.get(id(connection))
        if held is not None and not held.failed:
            held.failed = True
            self.rules.ended(now, held.place.server, error)
            self._carry_out()

    def told(self, connection: C, report: ServerGroup, now: float) -> None:
        """A server told a report on a connection of the pool."""
        held = self.used.get(id(connection))
        if held is None or self.closed:
            return
        server = held.place.server.now
        known = server.at(server.address) or server.address
        if self.rules.report(now, Route(server, known, through=held.through), report) is not server:
            held.retires = True
        self._carry_out()

    def answered(
        self,
        database: str,
        answer: PendingAnswer,
        now: float,
    ) -> None:
        """A statement ended, or its caller stopped waiting: what its answer says of the position of a write."""
        position = answer.annotations.get("mnemic.position")
        if isinstance(position, int) and not isinstance(position, bool):
            self.rules.positioned(
                now, database, position, answer.annotations.get("mnemic.current") is True, answer.sent_at
            )
            if isinstance(answer.terminal, (MqlOk, ResultEnd)):
                return
        # The position an error tells, or an answer that broke off, says nothing of a write in doubt.
        if _may_have_written(answer):
            self.rules.position_lost(now, database)

    def position_text(self, value: int, database: str) -> str | None:
        group = self.rules.group
        return None if group is None else str(Position(group, value, database))

    # What is sent again

    def follows(
        self,
        repeats: Repeats,
        work: Work,
        answer: PendingAnswer | None,
        error: BaseException,
        now: float,
        *,
        rows: bool = False,
        begun: bool = False,
    ) -> bool:
        """Whether the work is sent again, at once on another server that fits: the rules hold back the ones it failed
        on."""
        if self.closed or self.rules.alone or self.rules.group is None:
            return False
        server = repeats.server
        report = None if server is None else server.now.report
        only_reads = report is not None and not report.flags & GroupFlags.TAKES_WRITES
        attempt = attempt_of(work, answer, error, rows=rows, only_reads=only_reads, begun=begun)
        if attempt is None:
            return False
        return self._goes_on(repeats, repeats.ended(attempt, error), now) is not None

    def _goes_on(self, repeats: Repeats, follows: Next | None, now: float) -> float | None:
        if follows is None or repeats.call is None or repeats.server is None:
            return None
        return self.rules.next_attempt(now, repeats.call, repeats.server, follows, repeats.most)

    def after_transaction(
        self, repeats: Repeats, ending: Ending, error: BaseException, policy: RetryPolicy, now: float
    ) -> float | None:
        """The seconds to wait before a transaction function runs again after an attempt, `None` when it does not. Only
        after a conflict does it wait, by the application's `policy`; after any other end the rules hold back the
        servers it failed on."""
        if self.closed:
            return None
        follows = repeats.function_ended(ending, error)
        if self._goes_on(repeats, follows, now) is None:
            return None
        assert repeats.call is not None
        return policy.delay(repeats.call.attempts.conflicts) if follows is Next.AGAIN else 0

    def bounds(self, ask: Ask) -> DeclaredRead | None:
        return self.rules.bounds(ask)

    # Watches

    def watch_opened(self, check: Check, connection: C, now: float) -> Watch[C] | None:
        """A check succeeded in its `Connect`. Returns the watch of the server that answered, `None` when the connection
        is of no use."""
        server = self.rules.report(now, check.route, connection._group_report)
        if server is None:
            self._carry_out()
            self.work.append(Close(connection))
            return None
        before = self.watches.pop(server, None)
        if before is not None:
            self.work.append(Close(before.connection))
        watch = self.watches[server] = Watch(server, connection)
        self._carry_out()
        return watch

    def watch_failed(self, check: Check, error: BaseException, now: float) -> None:
        if not self.closed:
            self._refusal(now, check.route, error, None)
            self._carry_out()

    def watch_told(self, watch: Watch[C], report: ServerGroup, now: float) -> None:
        if self.watches.get(watch.server) is not watch:
            return
        route = Route(watch.server, watch.server.address)
        if self.rules.report(now, route, report) is not watch.server:
            self.work.append(Close(watch.connection))
            self.watch_ended(now, watch, None)
        self._carry_out()

    def watch_ended(self, now: float, watch: Watch[C], error: BaseException | None) -> None:
        """A watch is gone, unless another took its place already."""
        if self.watches.get(watch.server) is watch:
            del self.watches[watch.server]
            self.rules.watch_ended(now, watch.server, error)
            self._carry_out()

    def ponged(self, watch: Watch[C], now: float) -> None:
        sent_at, _, _ = watch.pings.popleft()
        if self.watches.get(watch.server) is watch:
            self.rules.pong(now, watch.server, max(now - sent_at, 0))
            self._carry_out()

    # The end

    def evict(self, now: float, idle_seconds: float) -> None:
        """Close the idle connections past their time, and those that ended."""
        for place in self._places.values():
            keep: collections.deque[Held[C]] = collections.deque()
            for held in place.idle:
                if held.connection._reusable and (idle_seconds <= 0 or now / 1000 - held.since < idle_seconds):
                    keep.append(held)
                else:
                    self.work.append(Close(held.connection))
            if len(keep) != len(place.idle):
                place.idle = keep
                place.wake()

    def asks(self, connection: C) -> bool:
        """A connection in use is about to carry a question about a transaction. Returns whether the pool is still
        open."""
        held = self.used.get(id(connection))
        if self.closed or held is None:
            return False
        held.asks = True
        return True

    def close(self, now: float) -> None:
        """Close every idle connection and watch, and end every call that waits, a question about a transaction too:
        nobody waits for its answer."""
        if self.closed:
            return
        self.rules.close(now)
        self._carry_out()
        self.closed = True
        self.changed = False
        for place in self._places.values():
            self._close_idle(place)
        for ticket in list(self._tickets.values()):
            ticket.end_opening()
            ticket.wake()
        for watch in self.watches.values():
            self.work.append(Close(watch.connection))
        self.watches.clear()
        for held in self.used.values():
            if held.asks:
                self.work.append(Close(held.connection))

    def idle(self) -> Iterator[C]:
        for place in self._places.values():
            for held in place.idle:
                yield held.connection

    # Carrying out

    def _carry_out(self) -> None:
        """Do in memory what the rules decided, and note what a socket has to do."""
        for decision in self.rules.take():
            match decision:
                case Answered(call=call):
                    ticket = self._tickets.get(call)
                    if ticket is not None:
                        if ticket.moved():
                            ticket.end_opening()
                        ticket.wake()
                case Check():
                    self.work.append(decision)
                case SendPing(server=server):
                    watch = self.watches.get(server)
                    if watch is not None:
                        self.work.append(Ping(watch, self.timers.pong_ms))
                case Probe(server=server):
                    for held in self.used.values():
                        if held.place.server is server and held.probed_at is None and held.connection.busy:
                            self._probe(held, self.rules.now, self.timers.pong_ms)
                case ProbeShort(server=server):
                    self._ask_soon(server)
                case CloseIdle(server=server):
                    self._close_idle(self._places.get(server))
                case CloseCarrying(server=server):
                    self._close_carrying(self._places.get(server))
                case Forget(server=server):
                    self._forget(server)
                case Changed():
                    self.changed = True

    def _close_idle(self, place: Place[C] | None) -> None:
        if place is not None:
            self.work.extend(Close(held.connection) for held in place.idle)
            place.idle.clear()
            place.wake()

    def _close_carrying(self, place: Place[C] | None) -> None:
        if place is None:
            return
        for held in [each for each in place.idle if each.through]:
            place.idle.remove(held)
            self.work.append(Close(held.connection))
        for held in self.used.values():
            if held.place is place and held.through:
                held.retires = True
        place.wake()

    def _forget(self, server: GroupServer) -> None:
        watch = self.watches.pop(server, None)
        if watch is not None:
            self.work.append(Close(watch.connection))
        place = self._places.pop(server, None)
        if place is not None:
            self._close_idle(place)
            for ticket in place.queue:
                # Another server may be this one by now.
                ticket.wake()


def _may_have_written(answer: PendingAnswer) -> bool:
    """Whether a statement may have made a write visible of which nobody told the position: a `COMMIT` the application
    wrote itself, or one inside a transaction that commits beside it, among them."""
    if answer.only_reads or answer.settled_later or (answer.own and answer.commits is None and not answer.outlasts):
        # What goes with its transaction saves nothing before the `COMMIT`, and neither do the client's `BEGIN` and its
        # question what became of a transaction.
        return False
    terminal = answer.terminal
    if isinstance(terminal, ErrorFrame):
        return terminal.outcome == 1 or terminal.code == COMMIT_OUTCOME_UNKNOWN
    if isinstance(terminal, RequestFailed):
        return terminal.written and not isinstance(terminal.error, (SessionTerminatedError, SessionEndedError))
    if isinstance(terminal, (ResultEnd, MqlOk)):
        # While the session holds a transaction, its `COMMIT` is still to come.
        return not terminal.session_state & HOLDS
    return True
