# SPDX-License-Identifier: Apache-2.0
"""What the blocking pool and the `asyncio` one do alike with their servers: each event goes to the `Fleet`, and none of
it waits for a socket."""

from __future__ import annotations

import contextlib
import random
import time
import uuid
from abc import ABC, abstractmethod
from collections import deque
from collections.abc import Callable
from typing import Any, Final, Generic, Protocol, TypeAlias, TypeVar

from mnemic._client import PendingAnswer
from mnemic._groups.again import Ending, Question, Repeats, TransactionOutcome, in_doubt
from mnemic._groups.fleet import UNANSWERED, Fleet, Judge, Place, Pooled, Ticket, Watch
from mnemic._groups.repeats import AfterAsking, Work, after_asking
from mnemic._groups.rules import Route
from mnemic._groups.servers import Ask, GroupServer
from mnemic._options import ConnectOptions, PoolOptions
from mnemic._telemetry import PoolInstrumentation
from mnemic._transaction import RetryPolicy
from mnemic.errors import (
    ErrorClass,
    NoServerError,
    PoolExhaustedError,
    RequestTimeoutError,
    ServerError,
    TransactionOutcomeUnknownError,
)
from mnemic.protocol.frames import DeclaredRead
from mnemic.protocol.group import ServerGroup

__all__ = ["ENDS_WITHIN", "Followed", "ServersBase", "Told", "clock", "what_told"]

ENDS_WITHIN: Final = 5.0
"""Seconds `close` waits for what reads the watches, which ends as soon as their connections are closed."""


def clock() -> float:
    """Milliseconds of a clock that never goes back."""
    return time.monotonic() * 1000


class Followed(Pooled, Protocol):
    """What a pool asks of a connection, none of it with a wait."""

    @property
    def db_name(self) -> str: ...
    def _unread(self) -> bool: ...
    def _probe(self, waiter: PendingAnswer, *, behind: bool) -> bool: ...
    @property
    def _reads_since(self) -> float: ...
    @property
    def _way_out(self) -> float: ...


C = TypeVar("C", bound=Followed)

Told: TypeAlias = "tuple[str, int | None, str | None] | BaseException | None"
"""What came of the question what became of a transaction: the word, the position and the reason of the answer, the
error that kept it, or `None` when the server answers no such question, or none of a transaction so old."""


def _out_of_time(cause: BaseException | None) -> RequestTimeoutError:
    """The failure of a call whose own time ended while it had no server."""
    error = RequestTimeoutError(
        "The request's timeout passed before a server was found that it could be sent to.",
        error_class=ErrorClass.CANCELLATION,
        code="CANCELLED",
        answered=False,
    )
    error.__cause__ = cause
    return error


def _exhausted(options: ConnectOptions, max_size: int) -> Callable[[Place[Any], float], PoolExhaustedError]:
    db_name = options.address.db_name

    def error(place: Place[Any], waited: float) -> PoolExhaustedError:
        where = place.server.address.where
        return PoolExhaustedError(
            f"All {max_size} connections of the pool for {where.host}:{where.port}/{db_name} stayed leased for "
            f"{waited:.3g} s.",
            host=where.host,
            port=where.port,
            db_name=db_name,
            max_size=max_size,
            waited=waited,
        )

    return error


POOL_WAS_CLOSED: Final = "the pool was closed before anybody said what became of it"
OUT_OF_TIME: Final = "no server said what became of it in time"


def what_told(told: Told) -> tuple[AfterAsking, str]:
    """What a transaction function does after the client asked what became of its `COMMIT`, and why nobody can tell when
    nobody can."""
    if told is None:
        return AfterAsking.UNKNOWN, "the server that takes writes cannot say what became of it"
    if isinstance(told, BaseException):
        refused = told.error_class if isinstance(told, ServerError) and told.answered else None
        said = str(told).rstrip(".")
        return after_asking(refused=refused, lost=refused is None), f"asking what became of it failed with {said}"
    word, _, reason = told
    return after_asking(word), "it still ran" if word == "running" else f"no server can tell ({reason or word})"


class ServersBase(ABC, Generic[C]):
    """The servers of one pool and its connections to them. Each event is one block of `_fleet`, which does afterwards
    what the fleet left to do."""

    lock: contextlib.AbstractContextManager[Any]
    """Guards the fleet, and is never held over I/O."""

    def __init__(self, options: ConnectOptions, pool: PoolOptions, metrics: PoolInstrumentation | None = None) -> None:
        self.options = options
        self.pool = pool
        self._metrics = metrics
        self._closed = False
        self._closed_metrics = False
        self.dropped: deque[str] = deque()
        self.begin()

    @abstractmethod
    def begin(self) -> None:
        """Know nothing yet, as in a child process, where neither what runs beside the pool nor its connections go
        on."""

    def _begin(self) -> None:
        self.fleet: Fleet[C] = Fleet(
            self.options.group,
            random=random.random,
            max_size=self.pool.max_size,
            trusts_fingerprints=self.options.address.tls and bool(self.options.tls_options.digests),
            exhausted=_exhausted(self.options, self.pool.max_size),
        )
        if self._closed:
            self.fleet.close(clock())
        self._published = (0, 0, 0)
        self._writable: GroupServer | None = None
        """The server that took writes last, as far as anybody told."""

    @abstractmethod
    def _fleet(self) -> contextlib.AbstractContextManager[Fleet[C]]:
        """The fleet, for one event."""

    @abstractmethod
    def _end(self, connection: C, bound: TimeoutError | None = None) -> None:
        """Close a connection, for the `bound` that passed, when there is one."""

    @abstractmethod
    def forsake(self) -> None:
        """Nobody holds the pool any more. A finalizer calls this wherever it runs, so it takes no lock."""

    def _publish(self) -> None:
        """Bring the connection-count metrics to the pool's state, and count a change of the server that takes
        writes."""
        metrics = self._metrics
        if metrics is None:
            return
        now = idle, used, pending = self.fleet.idle_count, len(self.fleet.used), self.fleet.waiting
        old_idle, old_used, old_pending = self._published
        if idle != old_idle:
            metrics.idle(idle - old_idle)
        if used != old_used:
            metrics.used(used - old_used)
        if pending != old_pending:
            metrics.pending(pending - old_pending)
        self._published = now
        writable = self.fleet.rules.writable
        if writable is not None:
            if self._writable is not None and self._writable.now is not writable:
                metrics.writable_changed()
            self._writable = writable

    def _publish_closed(self) -> None:
        if self._metrics is not None and not self._closed_metrics:
            self._closed_metrics = True
            self._metrics.closed(self.pool.max_size)

    def _leased(self, repeats: Repeats, ticket: Ticket[C], server: GroupServer, seconds: float) -> None:
        """An attempt of a call has its connection to a server, after so many seconds."""
        before, repeats.server = repeats.server, server
        metrics = self._metrics
        if metrics is None:
            return
        metrics.waited(seconds)
        metrics.chose((ticket.fitted_at - ticket.began) / 1000, repeats.ask.reads != "writable")
        if before is not None and before.now is not server:
            metrics.moved()

    def _not_leased(self, repeats: Repeats, error: BaseException) -> None:
        """An attempt of a call failed with `error` before it had a connection."""
        metrics = self._metrics
        if metrics is None:
            return
        if isinstance(error, PoolExhaustedError):
            metrics.timed_out()
        elif isinstance(error, NoServerError):
            metrics.chose(error.waited or 0, repeats.ask.reads != "writable", error)

    def failed(self, error: BaseException) -> None:
        """A call of the pool failed for good."""
        if self._metrics is not None:
            self._metrics.failed(error)

    def _toward(self, fleet: Fleet[C], route: Route, watch: bool = False) -> ConnectOptions:
        return self.options.toward(
            route.address.where,
            fingerprint=fleet.rules.trusts(route.server.now),
            served_here=not route.through,
            watch=watch,
        )

    # Whether the servers are still there

    def _ping(self, watch: Watch[C], within: float) -> None:
        waiter = PendingAnswer(0)
        with self.lock:
            self.fleet.pinged(watch, waiter, clock(), within)
        watch.connection._probe(waiter, behind=True)

    def _judge(self, job: Judge[C]) -> None:
        """Send a connection in use a Ping, or close it when nothing arrived since the last one."""
        held, connection = job.held, job.held.connection
        waits = connection._unread()
        if job.probe and not waits:
            held.pinged = connection._probe(held.pong, behind=False)
            held.way_out = connection._way_out
            return
        # The time in which nobody read says nothing, and bytes that leave say as much while they keep the Ping back.
        reads = max(connection._last_received, connection._reads_since) * 1000 >= job.since
        if waits or reads or (not held.pinged and connection._way_out > held.way_out):
            with self._fleet() as fleet:
                fleet.alive(held, clock())
            return
        unanswered = TimeoutError(UNANSWERED)
        with self._fleet() as fleet:
            closes = fleet.silent(held, clock(), unanswered)
        if closes:
            self._end(connection, unanswered)

    # What the connections of the pool tell

    def told(self, connection: C, report: ServerGroup) -> None:
        with self._fleet() as fleet:
            fleet.told(connection, report, clock())

    def answered(self, connection: C, answer: PendingAnswer) -> None:
        if self.fleet.rules.group is not None:
            with self._fleet() as fleet:
                self._forget(fleet)
                fleet.answered(connection.db_name, answer, clock())

    def _forget(self, fleet: Fleet[C]) -> None:
        """Nobody knows the position of a write whose rows were collected unread."""
        while self.dropped:
            fleet.rules.position_lost(clock(), self.dropped.popleft())

    def ended(self, connection: C, error: BaseException) -> None:
        with self._fleet() as fleet:
            fleet.ended(connection, error, clock())

    def ponged(self, connection: C) -> None:
        """Only a watch waits for its Pongs here."""

    def position(self, value: int, database: str) -> str | None:
        return self.fleet.position_text(value, database)

    # What is sent again

    def repeats(self, ask: Ask, timeout: float | None = None) -> Repeats:
        until = None if timeout is None else time.monotonic() + timeout
        return Repeats(ask, self.options.group.timers.attempts, until)

    @property
    def follows_group(self) -> bool:
        """Whether the client follows a server group, rather than work with one server."""
        rules = self.fleet.rules
        return rules.group is not None and not rules.alone

    def _check_time(self, repeats: Repeats, ticket: Ticket[C]) -> None:
        """Raise when the caller's own time is over. A single server's pool bounds only the wait for a connection, as
        its `acquire_timeout` says."""
        if repeats.until is None or self.fleet.rules.alone or time.monotonic() < repeats.until:
            return
        with self.lock:
            now = clock()
            full = self.fleet.full(ticket, now)
            if full is not None:
                raise full from repeats.failure
            if repeats.leases:
                raise self.fleet.found_none(ticket, now)
        raise _out_of_time(repeats.failure)

    def _waits_for(self, repeats: Repeats, until: float | None) -> float | None:
        """The seconds a call waits at most until it looks again, though nothing wakes it; `until` in milliseconds."""
        bounds = [] if until is None else [until / 1000]
        if repeats.until is not None and not self.fleet.rules.alone:
            bounds.append(repeats.until)
        return max(min(bounds) - time.monotonic(), 0) if bounds else None

    def bounds(self, ask: Ask) -> DeclaredRead | None:
        """What a statement of a call is sent with, `None` for one that is no declared read."""
        if ask.reads == "writable":
            return None
        with self.lock:
            self._forget(self.fleet)
            return self.fleet.bounds(ask)

    def follows(
        self,
        repeats: Repeats,
        work: Work,
        answer: PendingAnswer | None,
        error: BaseException,
        *,
        rows: bool = False,
        begun: bool = False,
    ) -> bool:
        """Whether the work is sent again, on another server at once and on one it failed on after a pause."""
        with self._fleet() as fleet:
            return fleet.follows(repeats, work, answer, error, clock(), rows=rows, begun=begun)

    def after_transaction(
        self, repeats: Repeats, ending: Ending, error: BaseException, policy: RetryPolicy
    ) -> float | None:
        """The seconds to wait before a transaction function runs again, `None` when it does not."""
        with self._fleet() as fleet:
            return fleet.after_transaction(repeats, ending, error, policy, clock())

    # What became of a transaction

    def _settle_pause(self, attempt: int, until: float) -> float:
        """The seconds before a transaction is asked about once more."""
        with self.lock:
            pause = self.fleet.rules.pause_ms(attempt) / 1000
        return max(min(pause, until - time.monotonic()), 0)

    def _wrote(self, database: str, position: int | None) -> None:
        with self._fleet() as fleet:
            now = clock()
            if position is None:
                fleet.rules.position_lost(now, database)
            else:
                fleet.rules.positioned(now, database, position, False, now)

    def in_doubt(
        self, tx_id: uuid.UUID, database: str, why: str, cause: BaseException | None
    ) -> TransactionOutcomeUnknownError:
        """The failure of a transaction nobody can tell the outcome of, whose position is unknown."""
        self._wrote(database, None)
        return in_doubt(tx_id, why, cause)

    def stopped(self, tx_id: uuid.UUID, database: str) -> TransactionOutcomeUnknownError:
        """The failure of a transaction whose caller stopped waiting before anybody said what became of its `COMMIT`: a
        cancellation would say that nothing happened."""
        return self.in_doubt(tx_id, database, "the caller stopped waiting for it", None)

    def _asks_again(self, question: Question, told: Told, attempt: int, until: float) -> float | None:
        """The seconds before the question of an application is asked once more, whose answer was lost or refused for
        now, `None` when it is not: that the transaction still runs is an answer, and that no server took the question
        at all fails it as any call."""
        if isinstance(told, NoServerError) and not question.reached:
            return None
        if not isinstance(told, BaseException) or what_told(told)[0] is not AfterAsking.ASK:
            return None
        return self._settle_pause(attempt, until) if time.monotonic() < until else None

    def _outcome(self, question: Question, told: Told, database: str, until: float) -> TransactionOutcome:
        """What the application gets that asked what became of a transaction. An error that ends a question whose time
        is over says nothing, that of its own cancellation least of all."""
        if isinstance(told, BaseException):
            follows, why = what_told(told)
            if isinstance(told, NoServerError) and not question.reached:
                raise told
            if follows is not AfterAsking.ASK:
                if not isinstance(told, RequestTimeoutError) and time.monotonic() < until:
                    raise told
                why = OUT_OF_TIME
            # Its class is not that of the refusal, which would look like one to run the transaction again for.
            raise in_doubt(question.tx_id, why, None) from told
        if told is None:
            return TransactionOutcome("unknown")
        word, position, reason = told
        return TransactionOutcome(word, None if position is None else self.position(position, database), reason)

    def disown(self, connection: C) -> None:
        """Let a connection go its own way."""
        with self.lock:
            self.fleet.used.pop(id(connection), None)
