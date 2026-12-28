# SPDX-License-Identifier: Apache-2.0
"""The servers of a blocking pool: opens, watches, pings and closes the connections as its `Fleet` says.

One lock guards the fleet and is never held over I/O. While the client works with one server that told of no group,
nothing runs between its calls. Once it follows a group, one thread keeps the timers and does what sockets have to do,
and one thread for each server reads its watch. They are daemons, which keep no interpreter alive, and none is left
after `close`; a pool nobody holds any more closes too, when the first of them notices.
"""

from __future__ import annotations

import contextlib
import math
import threading
import time
import uuid
import weakref
from collections import deque
from collections.abc import Callable, Iterator, Sequence
from typing import Final

from mnemic._client import (
    PROBE_UNANSWERED,
    CancelHandle,
    PendingAnswer,
    cancelled_before_sending,
    nothing,
)
from mnemic._groups.again import Began, Question, Repeats, TransactionOutcome, in_doubt, outcome_of
from mnemic._groups.fleet import Close, Fleet, Job, Judge, Ping, Ticket, Watch, pool_closed
from mnemic._groups.repeats import AfterAsking
from mnemic._groups.rules import Check, Route
from mnemic._groups.servers import Ask
from mnemic._groups.view import ServerInfo
from mnemic._options import ConnectOptions, PoolOptions
from mnemic._servers import ENDS_WITHIN, POOL_WAS_CLOSED, ServersBase, Told, clock, what_told
from mnemic._sync import Connection, Opening
from mnemic._telemetry import PoolInstrumentation
from mnemic.errors import InterfaceError, MnemicError, PoolExhaustedError
from mnemic.protocol.group import ServerGroup

__all__ = ["Servers", "connect_one"]

LOOKS_EVERY: Final = 10.0
"""Seconds after which the thread that keeps the timers looks whether anybody still holds the pool."""


class Servers(ServersBase[Connection]):
    """The servers of one pool and its connections to them, for blocking code."""

    def __init__(
        self,
        options: ConnectOptions,
        pool: PoolOptions,
        metrics: PoolInstrumentation | None = None,
        kind: type[Connection] = Connection,
    ) -> None:
        self.forsaken = False
        """Whether nobody holds the pool any more, which a finalizer says, without a lock."""
        self._kind = kind
        super().__init__(options, pool, metrics)

    def begin(self) -> None:
        self.lock = self._lock = threading.Lock()
        self._begin()
        self._wakes = threading.Condition(self._lock)
        self._returned = threading.Condition(self._lock)
        self._keeper: threading.Thread | None = None
        self._sleeps_until = math.inf
        self._threads: set[threading.Thread] = set()
        self._openings: set[Opening] = set()
        self._pauses: set[threading.Event] = set()
        """What wakes the calls that wait for their next attempt."""
        self._stop = threading.Event()
        self._evictor: threading.Thread | None = None
        self._view: tuple[ServerInfo, ...] | None = None
        self._teller: threading.Thread | None = None

    # The fleet under its lock

    @contextlib.contextmanager
    def _fleet(self) -> Iterator[Fleet[Connection]]:
        """The fleet, for one event. What it leaves to do is done after the lock: by the thread that keeps the timers
        when the client follows a group, and here when it works with a single server."""
        jobs: list[Job[Connection]] = []
        try:
            with self.lock:
                try:
                    yield self.fleet
                finally:
                    jobs = self._settle()
        finally:
            self._do(jobs)

    def _settle(self) -> list[Job[Connection]]:
        fleet = self.fleet
        self._publish()
        if fleet.changed:
            fleet.changed = False
            self._tell(fleet.servers())
        if fleet.closed or (self._keeper is None and fleet.rules.alone):
            jobs, fleet.work = fleet.work, []
            return jobs
        if self._keeper is None:
            self._keeper = threading.Thread(target=self._keep, name="mnemic-pool-servers", daemon=True)
            self._keeper.start()
        elif fleet.work or (fleet.due or math.inf) < self._sleeps_until:
            self._wakes.notify_all()
        return []

    def _keep(self) -> None:
        """Keep the timers, and do what the fleet leaves to do, until the pool closes."""
        while True:
            with self.lock:
                fleet = self.fleet
                if self.forsaken:
                    self._end_all()
                fleet.advance(clock())
                jobs, fleet.work = fleet.work, []
                self._publish()
                if fleet.changed:
                    fleet.changed = False
                    self._tell(fleet.servers())
                closed = fleet.closed
                if not jobs and not closed:
                    due = fleet.due
                    now = clock()
                    self._sleeps_until = min(math.inf if due is None else due, now + LOOKS_EVERY * 1000)
                    self._wakes.wait(max(self._sleeps_until - now, 0) / 1000)
                    self._sleeps_until = -math.inf
                    continue
            self._do(jobs)
            if closed:
                return

    def _do(self, jobs: list[Job[Connection]]) -> None:
        for job in jobs:
            match job:
                case Check():
                    self._start(self._watch, job, f"mnemic-watch-{job.address.where}")
                case Ping(watch=watch):
                    self._ping(watch)
                case Judge():
                    self._judge(job)
                case Close(connection=connection, bound=bound):
                    self._end(connection, bound)

    def _end(self, connection: Connection, bound: TimeoutError | None = None) -> None:
        with contextlib.suppress(MnemicError, OSError):
            connection._close(bound)

    def _start(self, target: Callable[[Check], None], check: Check, name: str) -> None:
        def run() -> None:
            try:
                target(check)
            finally:
                with self.lock:
                    self._threads.discard(thread)

        thread = threading.Thread(target=run, name=name, daemon=True)
        try:
            with self.lock:
                if self.fleet.closed:
                    return
                # Whoever closes the pool waits for the threads it finds here, which have to be started by then.
                thread.start()
                self._threads.add(thread)
        except RuntimeError as error:
            # The process has no room for another thread, or ends.
            with self._fleet() as fleet:
                fleet.watch_failed(check, error, clock())

    def _tell(self, servers: tuple[ServerInfo, ...]) -> None:
        """Under the lock: hand the application the servers, in one call at a time, and pass over what a newer view
        replaced."""
        if self.options.group.on_servers_changed is None:
            return
        self._view = servers
        if self._teller is None:
            self._teller = threading.Thread(target=self._tell_all, name="mnemic-servers-changed", daemon=True)
            self._teller.start()

    def _tell_all(self) -> None:
        handler = self.options.group.on_servers_changed
        assert handler is not None
        while True:
            with self.lock:
                view, self._view = self._view, None
                if view is None:
                    self._teller = None
                    return
            # What the application raises is its own, and ends nothing of the client's.
            with contextlib.suppress(Exception):
                handler(view)

    # Watches

    def _watch(self, check: Check) -> None:
        """Open a server's watch, and read it until it ends."""
        opening = Opening(time.monotonic() + self.fleet.timers.check_ms / 1000)
        with self.lock:
            if self.fleet.closed:
                return
            options = self._toward(self.fleet, check.route, watch=True)
            self._openings.add(opening)
        try:
            connection = self._kind._open(options, opening)
        except BaseException as error:
            with self._fleet() as fleet:
                fleet.watch_failed(check, error, clock())
            return
        finally:
            with self.lock:
                self._openings.discard(opening)
        with self._fleet() as fleet:
            watch = fleet.watch_opened(check, connection, clock())
        if watch is None:
            return
        connection._observer = _WatchObserver(self, watch)

        def ponged() -> bool:
            return bool(watch.pings) and bool(watch.pings[0][2].events)

        while True:
            connection._read_until(ponged, None)
            if connection._transport_closed:
                break
            with self._fleet() as fleet:
                fleet.ponged(watch, clock())
        ended = connection._session.terminated
        with self._fleet() as fleet:
            fleet.watch_ended(clock(), watch, None if ended is None else ended.to_exception())

    # Leases

    def acquire(self, repeats: Repeats, wait: float | None = None, cancel: CancelHandle | None = None) -> Connection:
        """A connection for one attempt of a call, waiting up to `wait` seconds for a pool that is full."""
        self._start_evictor()
        patience = self.pool.acquire_timeout if wait is None else wait
        started = time.monotonic()
        woken = threading.Event()
        ticket: Ticket[Connection] | None = None

        def stop() -> None:
            if ticket is not None:
                ticket.give_up()
            woken.set()

        unregister = nothing if cancel is None else cancel.register(stop)
        try:
            while True:
                woken.clear()
                opening = Opening()
                with self._fleet() as fleet:
                    if ticket is None:
                        ticket = fleet.call(clock(), repeats, woken.set, patience * 1000)
                    # Whoever gives the call up from now on ends its opening too.
                    ticket.abort = opening.abort
                if cancel is not None and cancel.cancelled:
                    raise cancelled_before_sending()
                self._check_time(repeats, ticket)
                with self._fleet() as fleet:
                    got = fleet.step(ticket, clock(), not repeats.written)
                    until = fleet.until(ticket)
                    if isinstance(got, Route):
                        options = self._toward(fleet, got)
                if got is None:
                    woken.wait(self._waits_for(repeats, until))
                    continue
                if isinstance(got, Route):
                    opened = self._open(ticket, options, opening)
                    if opened is None:
                        continue
                    got = opened
                elif not self._ready(got):
                    with self._fleet() as fleet:
                        fleet.not_ready(ticket)
                    continue
                with self._fleet() as fleet:
                    repeats.server = fleet.ready(ticket, clock())
                    now = time.monotonic()
                    fleet.used[id(got)].leased_at = now
                    follows = self.follows_group
                got._session.reports_unknown(follows or self.options.report_unknown_commit_outcomes, follows)
                if follows:
                    got._transport.show_sending()
                if self._metrics is not None:
                    self._metrics.waited(now - started)
                return got
        except BaseException as error:
            if self._metrics is not None and isinstance(error, PoolExhaustedError):
                self._metrics.timed_out()
            if ticket is not None:
                with self._fleet() as fleet:
                    fleet.leave(ticket, clock())
            raise
        finally:
            unregister()

    def _open(self, ticket: Ticket[Connection], options: ConnectOptions, opening: Opening) -> Connection | None:
        """Open the connection a call was given the route of; `None` when it goes on without it."""
        began = time.monotonic()
        try:
            connection = self._kind._open(options, opening)
        except BaseException as error:
            with self._fleet() as fleet:
                goes_on = fleet.not_opened(ticket, error, clock())
            if not goes_on:
                raise
            return None
        if self._metrics is not None:
            self._metrics.created(time.monotonic() - began)
        connection._observer = self
        with self._fleet() as fleet:
            taken = fleet.opened(ticket, connection, clock())
        if connection._transport_closed:
            # It ended before anybody was told.
            connection._tell_end()
        return taken

    def _ready(self, connection: Connection) -> bool:
        """Whether a reused connection may be leased: still open, and alive when probed."""
        connection._poll()
        if not connection._reusable:
            return False
        options = self.pool
        if options.health_check and time.monotonic() - connection._last_received >= options.health_check_bypass:
            try:
                connection.ping(options.health_check_timeout)
            except TimeoutError:
                # The probe's bound passed: the connection closes for it, which a later refusal on it reports.
                connection._close(TimeoutError(PROBE_UNANSWERED))
                return False
            except MnemicError:
                return False
        return connection._reusable

    def release(self, connection: Connection) -> None:
        """Take a lease's connection back: settled, reset when its session holds state, or closed when it cannot
        serve."""
        with self.lock:
            held = self.fleet.used.get(id(connection))
            if held is None or held.connection is not connection:
                if self.fleet.closed or connection.closed:
                    # Closed under its holder with the pool, or left to a child process by its parent.
                    return
                raise InterfaceError("The connection was not leased from this pool.")
            closed = self.fleet.closed
        reusable = not closed and self._prepare(connection)
        with self._fleet() as fleet:
            seconds = fleet.returned(connection, reusable, clock())
            self._returned.notify_all()
        if self._metrics is not None and seconds is not None:
            self._metrics.held(seconds)

    def _prepare(self, connection: Connection) -> bool:
        if not connection._reusable:
            return False
        if connection.busy:
            # A request still awaiting its answer: nothing one holder sent may reach the next.
            return False
        if connection.needs_reset:
            try:
                connection.reset(self.pool.reset_timeout)
            except (MnemicError, TimeoutError):
                return False
        return connection._reusable

    def pause(self, seconds: float, repeats: Repeats, cancel: CancelHandle | None = None) -> None:
        """Wait before the next attempt, for no longer than the caller does."""
        self.sleep(self._pauses_for(seconds, repeats), cancel)
        if cancel is not None and cancel.cancelled:
            raise cancelled_before_sending()

    def sleep(self, seconds: float, cancel: CancelHandle | None = None) -> None:
        """Wait between two attempts, at most until the caller gives up or the pool closes, which the next one finds."""
        woken = threading.Event()
        with self.lock:
            if self.fleet.closed or seconds <= 0:
                return
            self._pauses.add(woken)
        unregister = nothing if cancel is None else cancel.register(woken.set)
        try:
            woken.wait(seconds)
        finally:
            unregister()
            with self.lock:
                self._pauses.discard(woken)

    # What became of a transaction

    def settle(self, tx_id: uuid.UUID, began: Began, database: str, cause: BaseException) -> bool:
        """Ask what became of a transaction whose `COMMIT` nobody answered: whether it committed. Raises
        `TransactionOutcomeUnknownError` when no server can tell, also when the caller stops meanwhile."""
        until = time.monotonic() + self.options.group.timers.settle_ms / 1000
        question = Question(tx_id, began, settles=True)
        attempt = 1
        why = "no server said what became of it in time"
        try:
            while time.monotonic() < until:
                told = self._ask(question, database, until)
                follows, why = what_told(told)
                if follows is AfterAsking.RETURN:
                    assert isinstance(told, tuple)
                    self._wrote(database, told[1])
                    return True
                if follows is AfterAsking.AGAIN:
                    return False
                if follows is AfterAsking.UNKNOWN:
                    break
                self.sleep(self._settle_pause(attempt, until))
                attempt += 1
        except (KeyboardInterrupt, SystemExit) as stopped:
            raise self.stopped(tx_id, database) from stopped
        except InterfaceError as closed:
            raise self.in_doubt(tx_id, database, POOL_WAS_CLOSED, cause) from closed
        raise self.in_doubt(tx_id, database, why, cause)

    def _ask(self, question: Question, database: str, until: float) -> Told:
        repeats = Repeats(Ask(database=database), 1, until)
        try:
            connection = self.acquire(repeats)
        except InterfaceError:
            raise
        except MnemicError as error:
            return error
        question.reached = True
        try:
            assert repeats.server is not None
            with self.lock:
                if not self.fleet.asks(connection):
                    return pool_closed()
                answers = self.fleet.rules.answers_outcomes(repeats.server)
            left = max(until - time.monotonic(), 0.001)
            text = question.text(left * 1000) if answers else None
            if text is None:
                return None
            rows = connection._query(text, None, None, left, None, own=True)
            return outcome_of([list(row) for row in rows])
        except (MnemicError, TimeoutError) as error:
            return error
        finally:
            self.release(connection)

    def transaction_outcome(self, tx_id: uuid.UUID, age_ms: int | None, database: str) -> TransactionOutcome:
        """What became of a transaction that was so old at the call, asked of the server that takes writes until it
        answers."""
        until = time.monotonic() + self.options.group.timers.settle_ms / 1000
        question = Question(tx_id, Began(), given_ms=age_ms)
        attempt = 1
        opened = not self.fleet.closed
        try:
            while True:
                told = self._ask(question, database, until)
                pause = self._asks_again(question, told, attempt, until)
                if pause is not None:
                    self.sleep(pause)
                    attempt += 1
                if pause is None or time.monotonic() >= until:
                    return self._outcome(question, told, database)
        except InterfaceError as closed:
            if not (opened and self.fleet.closed):
                raise
            raise in_doubt(tx_id, POOL_WAS_CLOSED, None) from closed

    # Eviction and the end

    def _start_evictor(self) -> None:
        with self.lock:
            if self._evictor is not None or self.fleet.closed:
                return
            self._evictor = threading.Thread(
                target=_evict,
                args=(weakref.ref(self), self.pool.eviction_interval, self._stop),
                name="mnemic-pool-eviction",
                daemon=True,
            )
            self._evictor.start()

    def evict(self) -> None:
        with self.lock:
            idle = list(self.fleet.idle())
        for connection in idle:
            connection._poll()
        with self._fleet() as fleet:
            fleet.evict(clock(), self.pool.idle_timeout)

    def forsake(self) -> None:
        self.forsaken = True

    def _end_all(self) -> None:
        """Under the lock: end every wait, watch and opening."""
        self.fleet.close(clock())
        self._stop.set()
        for opening in self._openings:
            opening.abort()
        for pause in self._pauses:
            pause.set()
        self._wakes.notify_all()

    def close(self, timeout: float | None) -> None:
        with self.lock:
            self._closed = True
            if self.fleet.closed and not self.fleet.used:
                return
            self._end_all()
            jobs, self.fleet.work = self.fleet.work, []
            self._publish()
        self._do(jobs)
        with self.lock:
            self._returned.wait_for(lambda: not self.fleet.used, timeout)
            leased = [held.connection for held in self.fleet.used.values()]
            self.fleet.used.clear()
            self._publish()
            jobs, self.fleet.work = self.fleet.work, []
            threads: Sequence[threading.Thread | None] = [*self._threads, self._keeper, self._evictor]
        self._do(jobs)
        self._publish_closed()
        for connection in leased:
            connection.close()
        until = time.monotonic() + ENDS_WITHIN
        for thread in threads:
            if thread is not None and thread is not threading.current_thread():
                thread.join(max(until - time.monotonic(), 0))


class _WatchObserver:
    """What a server's watch tells the pool; it runs no statement."""

    __slots__ = ("_servers", "_watch", "dropped")

    def __init__(self, servers: Servers, watch: Watch[Connection]) -> None:
        self.dropped: deque[str] = deque()
        self._servers = servers
        self._watch = watch

    def told(self, connection: Connection, report: ServerGroup) -> None:
        with self._servers._fleet() as fleet:
            fleet.watch_told(self._watch, report, clock())

    def answered(self, connection: Connection, answer: PendingAnswer) -> None:
        return None

    def ended(self, connection: Connection, error: BaseException) -> None:
        return None

    def ponged(self, connection: Connection) -> None:
        return None

    def position(self, value: int, database: str) -> str | None:
        return None


def _evict(reference: weakref.ref[Servers], interval: float, stop: threading.Event) -> None:
    while not stop.wait(interval):
        servers = reference()
        if servers is None:
            return
        try:
            servers.evict()
        finally:
            del servers


def connect_one(kind: type[Connection], options: ConnectOptions) -> Connection:
    """Open one connection to the server that fits, and keep nothing else."""
    pool = PoolOptions(max_size=1, health_check=False, idle_timeout=0)
    servers = Servers(options, pool, kind=kind)
    group = options.group
    ask = Ask(group.reads, group.staleness_ms, None, options.address.db_name)
    try:
        connection = servers.acquire(servers.repeats(ask))
        connection._declares = servers.bounds(ask)
        connection._session.reports_unknown(options.report_unknown_commit_outcomes)
        connection._observer = None
        servers.disown(connection)
    finally:
        servers.close(0)
    return connection
