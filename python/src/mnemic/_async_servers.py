# SPDX-License-Identifier: Apache-2.0
"""The servers of an `asyncio` pool, and its connections to them: the twin of `_sync_servers`, on the event loop.

Everything a server tells arrives in a callback of the loop and goes to the `Fleet` there, and what the fleet leaves to
do is done right after it, with no `await` between. Only opening a connection waits, each in a task of its own, which is
cancelled when nobody wants the connection any more. The timers are one handle of the loop's, so nothing but openings
runs beside the application's tasks.
"""

from __future__ import annotations

import asyncio
import contextlib
import functools
import math
import time
import uuid
import weakref
from collections import deque
from collections.abc import Callable, Iterator

from mnemic._async import AsyncConnection
from mnemic._client import PROBE_UNANSWERED, CancelHandle, PendingAnswer, cancelled_before_sending, nothing
from mnemic._groups.again import Began, Question, Repeats, TransactionOutcome, in_doubt, outcome_of
from mnemic._groups.fleet import Close, Fleet, Judge, Ping, Ticket, Watch, pool_closed
from mnemic._groups.repeats import AfterAsking
from mnemic._groups.rules import Check, Route
from mnemic._groups.servers import Ask
from mnemic._groups.view import ServerInfo
from mnemic._options import ConnectOptions, PoolOptions
from mnemic._servers import ENDS_WITHIN, POOL_WAS_CLOSED, ServersBase, Told, clock, what_told
from mnemic._telemetry import PoolInstrumentation
from mnemic.errors import InterfaceError, MnemicError, PoolExhaustedError
from mnemic.protocol.group import ServerGroup

__all__ = ["AsyncServers", "connect_one"]


class AsyncServers(ServersBase[AsyncConnection]):
    """The servers of one pool and its connections to them, for `asyncio`."""

    def __init__(
        self,
        options: ConnectOptions,
        pool: PoolOptions,
        metrics: PoolInstrumentation | None = None,
        kind: type[AsyncConnection] = AsyncConnection,
    ) -> None:
        self._kind = kind
        super().__init__(options, pool, metrics)

    def begin(self) -> None:
        # The loop runs one callback at a time, and none of them waits in a block of the fleet's.
        self.lock = contextlib.nullcontext()
        self._begin()
        self._loop: asyncio.AbstractEventLoop | None = None
        self._timer: asyncio.TimerHandle | None = None
        self._due = math.inf
        self._evictor: asyncio.TimerHandle | None = None
        self._tasks: set[asyncio.Task[AsyncConnection]] = set()
        """The openings that run, those nobody waits for any more included."""
        self._closing: set[AsyncConnection] = set()
        """The connections that closed and whose sockets are still open."""
        self._pauses: set[asyncio.Event] = set()
        """What wakes the calls that wait for their next attempt."""
        self._returned: asyncio.Event | None = None
        self._view: tuple[ServerInfo, ...] | None = None
        self._teller: asyncio.Handle | None = None

    # The fleet, and what it leaves to do

    @contextlib.contextmanager
    def _fleet(self) -> Iterator[Fleet[AsyncConnection]]:
        try:
            yield self.fleet
        finally:
            self._settle()

    def _settle(self) -> None:
        fleet = self.fleet
        jobs, fleet.work = fleet.work, []
        for job in jobs:
            match job:
                case Check():
                    self._watch(job)
                case Ping(watch=watch):
                    self._ping(watch)
                case Judge():
                    self._judge(job)
                case Close(connection=connection, bound=bound):
                    self._end(connection, bound)
        self._publish()
        if fleet.changed:
            fleet.changed = False
            self._tell(fleet.servers())
        self._arm()

    def _arm(self) -> None:
        """Have the loop call when the next timer is due. A single server without a group has none."""
        fleet = self.fleet
        due = None if fleet.closed or fleet.rules.alone else fleet.due
        if due is None:
            if self._timer is not None:
                self._timer.cancel()
                self._timer = None
            return
        if self._loop is None or (self._timer is not None and self._due <= due):
            # One that fires early looks when the next is due.
            return
        if self._timer is not None:
            self._timer.cancel()
        self._due = due
        self._timer = self._loop.call_later(max(due - clock(), 0) / 1000, self._advance)

    def _advance(self) -> None:
        self._timer = None
        with self._fleet() as fleet:
            fleet.advance(clock())

    def _end(self, connection: AsyncConnection, bound: TimeoutError | None = None) -> None:
        connection._abort(bound)
        if bound is not None:
            # The server answers nothing more, so what was not sent yet waits for nobody.
            connection._transport.abort()
        lost = connection._protocol.lost
        if not lost.done():
            self._closing.add(connection)
            lost.add_done_callback(lambda _: self._closing.discard(connection))

    def _tell(self, servers: tuple[ServerInfo, ...]) -> None:
        """Hand the application the servers on the loop's next turn, and pass over what a newer view replaced."""
        if self.options.group.on_servers_changed is None or self._loop is None:
            return
        self._view = servers
        if self._teller is None:
            self._teller = self._loop.call_soon(self._tell_now)

    def _tell_now(self) -> None:
        view, self._view, self._teller = self._view, None, None
        handler = self.options.group.on_servers_changed
        if handler is not None and view is not None:
            # What the application raises is its own, and ends nothing of the client's.
            with contextlib.suppress(Exception):
                handler(view)

    def _enter(self) -> asyncio.AbstractEventLoop:
        """The loop that runs, on which the pool works from its first call on."""
        loop = asyncio.get_running_loop()
        if self._loop is not loop:
            self._loop = loop
            self._timer = None
            self._evictor = None
        if self._evictor is None and not self.fleet.closed:
            self._evict_later(loop)
        return loop

    def _opens(self, options: ConnectOptions, until: float | None = None) -> asyncio.Task[AsyncConnection]:
        assert self._loop is not None
        task = self._loop.create_task(self._kind._open(options, until))
        self._tasks.add(task)
        task.add_done_callback(self._tasks.discard)
        return task

    def _unwanted(self, task: asyncio.Task[AsyncConnection]) -> None:
        """End an opening nobody waits for, and close its connection should there be one already."""

        def close(done: asyncio.Task[AsyncConnection]) -> None:
            if not done.cancelled() and done.exception() is None:
                self._end(done.result())

        task.cancel()
        task.add_done_callback(close)

    # Watches

    def _watch(self, check: Check) -> None:
        """Open a server's watch, which the loop reads until it ends."""
        if self._loop is None or self._loop.is_closed():
            return
        fleet = self.fleet
        until = self._loop.time() + fleet.timers.check_ms / 1000
        task = self._opens(self._toward(fleet, check.route, watch=True), until)

        def opened(done: asyncio.Task[AsyncConnection]) -> None:
            if done.cancelled():
                # The pool closed, or the loop ends.
                return
            error = done.exception()
            if error is not None:
                with self._fleet() as fleet:
                    fleet.watch_failed(check, error, clock())
                return
            connection = done.result()
            if self.fleet.closed:
                self._end(connection)
                return
            with self._fleet() as fleet:
                watch = fleet.watch_opened(check, connection, clock())
                if watch is not None:
                    connection._observer = _WatchObserver(self, watch)
            if watch is not None and connection._transport_closed:
                # It ended before anybody was told.
                connection._tell_end()

        task.add_done_callback(opened)

    # Leases

    async def acquire(
        self, repeats: Repeats, wait: float | None = None, cancel: CancelHandle | None = None
    ) -> AsyncConnection:
        """A connection for one attempt of a call, waiting up to `wait` seconds for a pool that is full."""
        loop = self._enter()
        patience = self.pool.acquire_timeout if wait is None else wait
        started = time.monotonic()
        woken = asyncio.Event()
        ticket: Ticket[AsyncConnection] | None = None

        def stop() -> None:
            if ticket is not None:
                ticket.give_up()
            woken.set()

        unregister = nothing if cancel is None else cancel.register(lambda: _on_loop(loop, stop))
        try:
            with self._fleet() as fleet:
                ticket = fleet.call(clock(), repeats, woken.set, patience * 1000)
            while True:
                woken.clear()
                if cancel is not None and cancel.cancelled:
                    raise cancelled_before_sending()
                self._check_time(repeats, ticket)
                with self._fleet() as fleet:
                    got = fleet.step(ticket, clock(), not repeats.written)
                    until = fleet.until(ticket)
                if got is None:
                    with contextlib.suppress(TimeoutError):
                        async with asyncio.timeout(self._waits_for(repeats, until)):
                            await woken.wait()
                    continue
                if isinstance(got, Route):
                    opened = await self._open(ticket, got)
                    if opened is None:
                        continue
                    got = opened
                elif not await self._ready(got):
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
                    got._show_sending()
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

    async def _open(self, ticket: Ticket[AsyncConnection], route: Route) -> AsyncConnection | None:
        """Open the connection a call was given the route of; `None` when it goes on without it."""
        began = time.monotonic()
        task = self._opens(self._toward(self.fleet, route))
        ticket.abort = functools.partial(_cancel, task)
        try:
            # Unlike `await task`, this tells the end of the caller from that of the opening.
            await asyncio.wait({task})
        except BaseException:
            self._unwanted(task)
            raise
        error = asyncio.CancelledError() if task.cancelled() else task.exception()
        if error is not None:
            with self._fleet() as fleet:
                goes_on = fleet.not_opened(ticket, error, clock())
            if goes_on:
                return None
            raise error
        connection = task.result()
        if self._metrics is not None:
            self._metrics.created(time.monotonic() - began)
        connection._observer = self
        with self._fleet() as fleet:
            taken = fleet.opened(ticket, connection, clock())
        if connection._transport_closed:
            # It ended before anybody was told.
            connection._tell_end()
        return taken

    async def _ready(self, connection: AsyncConnection) -> bool:
        """Whether a reused connection may be leased: still open, and alive when probed."""
        if not connection._reusable:
            return False
        options = self.pool
        if options.health_check and time.monotonic() - connection._last_received >= options.health_check_bypass:
            try:
                await connection.ping(options.health_check_timeout)
            except TimeoutError:
                # The probe's bound passed: the connection closes for it, which a later refusal on it reports.
                connection._abort(TimeoutError(PROBE_UNANSWERED))
                return False
            except MnemicError:
                return False
        return connection._reusable

    async def release(self, connection: AsyncConnection) -> None:
        """Take a lease's connection back: settled, reset when its session holds state, or closed when it cannot
        serve."""
        held = self.fleet.used.get(id(connection))
        if held is None or held.connection is not connection:
            if self.fleet.closed or connection.closed:
                # Closed under its holder with the pool, or left to a child process by its parent.
                return
            raise InterfaceError("The connection was not leased from this pool.")
        reusable = False
        try:
            reusable = not self.fleet.closed and await self._prepare(connection)
        finally:
            with self._fleet() as fleet:
                seconds = fleet.returned(connection, reusable, clock())
            if self._returned is not None and not self.fleet.used:
                self._returned.set()
            if self._metrics is not None and seconds is not None:
                self._metrics.held(seconds)
        if connection._closed:
            await connection._gone()

    async def _prepare(self, connection: AsyncConnection) -> bool:
        if not connection._reusable:
            return False
        if connection.busy:
            # A request still awaiting its answer: nothing one holder sent may reach the next.
            return False
        if connection.needs_reset:
            try:
                await connection.reset(self.pool.reset_timeout)
            except (MnemicError, TimeoutError):
                return False
        return connection._reusable

    async def pause(self, seconds: float, repeats: Repeats, cancel: CancelHandle | None = None) -> None:
        """Wait before the next attempt, for no longer than the caller does."""
        await self.sleep(self._pauses_for(seconds, repeats), cancel)
        if cancel is not None and cancel.cancelled:
            raise cancelled_before_sending()

    async def sleep(self, seconds: float, cancel: CancelHandle | None = None) -> None:
        """Wait between two attempts, at most until the caller gives up or the pool closes, which the next one finds."""
        if self.fleet.closed or seconds <= 0:
            return
        loop = asyncio.get_running_loop()
        woken = asyncio.Event()
        self._pauses.add(woken)
        unregister = nothing if cancel is None else cancel.register(lambda: _on_loop(loop, woken.set))
        try:
            with contextlib.suppress(TimeoutError):
                async with asyncio.timeout(seconds):
                    await woken.wait()
        finally:
            unregister()
            self._pauses.discard(woken)

    # What became of a transaction

    async def settle(self, tx_id: uuid.UUID, began: Began, database: str, cause: BaseException) -> bool:
        """Ask what became of a transaction whose `COMMIT` nobody answered: whether it committed. Raises
        `TransactionOutcomeUnknownError` when no server can tell, also when the task is cancelled meanwhile."""
        until = time.monotonic() + self.options.group.timers.settle_ms / 1000
        question = Question(tx_id, began, settles=True)
        attempt = 1
        why = "no server said what became of it in time"
        try:
            while time.monotonic() < until:
                told = await self._ask(question, database, until)
                follows, why = what_told(told)
                if follows is AfterAsking.RETURN:
                    assert isinstance(told, tuple)
                    self._wrote(database, told[1])
                    return True
                if follows is AfterAsking.AGAIN:
                    return False
                if follows is AfterAsking.UNKNOWN:
                    break
                await self.sleep(self._settle_pause(attempt, until))
                attempt += 1
        except (asyncio.CancelledError, KeyboardInterrupt, SystemExit) as stopped:
            raise self.stopped(tx_id, database) from stopped
        except InterfaceError as closed:
            raise self.in_doubt(tx_id, database, POOL_WAS_CLOSED, cause) from closed
        raise self.in_doubt(tx_id, database, why, cause)

    async def _ask(self, question: Question, database: str, until: float) -> Told:
        repeats = Repeats(Ask(database=database), 1, until)
        try:
            connection = await self.acquire(repeats)
        except InterfaceError:
            raise
        except MnemicError as error:
            return error
        question.reached = True
        try:
            assert repeats.server is not None
            if not self.fleet.asks(connection):
                return pool_closed()
            left = max(until - time.monotonic(), 0.001)
            text = question.text(left * 1000) if self.fleet.rules.answers_outcomes(repeats.server) else None
            if text is None:
                return None
            rows = await connection._query(text, None, None, left, None, own=True)
            return outcome_of([list(row) async for row in rows])
        except (MnemicError, TimeoutError) as error:
            return error
        finally:
            await self.release(connection)

    async def transaction_outcome(self, tx_id: uuid.UUID, age_ms: int | None, database: str) -> TransactionOutcome:
        """What became of a transaction that was so old at the call, asked of the server that takes writes until it
        answers."""
        until = time.monotonic() + self.options.group.timers.settle_ms / 1000
        question = Question(tx_id, Began(), given_ms=age_ms)
        attempt = 1
        opened = not self.fleet.closed
        try:
            while True:
                told = await self._ask(question, database, until)
                pause = self._asks_again(question, told, attempt, until)
                if pause is not None:
                    await self.sleep(pause)
                    attempt += 1
                if pause is None or time.monotonic() >= until:
                    return self._outcome(question, told, database)
        except InterfaceError as closed:
            if not (opened and self.fleet.closed):
                raise
            raise in_doubt(tx_id, POOL_WAS_CLOSED, None) from closed

    # Eviction and the end

    def _evict_later(self, loop: asyncio.AbstractEventLoop) -> None:
        self._evictor = loop.call_later(self.pool.eviction_interval, _evict, weakref.ref(self))

    def evict(self) -> None:
        self._evictor = None
        if self.fleet.closed:
            return
        if self._loop is not None:
            self._evict_later(self._loop)
        with self._fleet() as fleet:
            fleet.evict(clock(), self.pool.idle_timeout)

    def forsake(self) -> None:
        loop = self._loop
        if loop is not None:
            with contextlib.suppress(RuntimeError):
                loop.call_soon_threadsafe(self._end_all)

    def _end_all(self) -> None:
        """End every wait, watch and opening."""
        for handle in (self._evictor, self._teller):
            if handle is not None:
                handle.cancel()
        self._evictor = self._teller = None
        with self._fleet() as fleet:
            fleet.close(clock())
        for task in self._tasks:
            task.cancel()
        for pause in self._pauses:
            pause.set()

    async def close(self, wait: float | None) -> None:
        """Close everything, waiting up to `wait` seconds for the leases to return."""
        self._closed = True
        fleet = self.fleet
        if not fleet.closed:
            self._end_all()
        if fleet.used:
            returned = self._returned = self._returned or asyncio.Event()
            with contextlib.suppress(TimeoutError):
                async with asyncio.timeout(wait):
                    await returned.wait()
        for held in list(fleet.used.values()):
            self._end(held.connection)
        fleet.used.clear()
        self._publish()
        self._publish_closed()
        if self._tasks:
            await asyncio.wait(self._tasks, timeout=ENDS_WITHIN)
        await asyncio.gather(*(connection._gone() for connection in self._closing))


class _WatchObserver:
    """What a server's watch tells the pool; it runs no statement."""

    __slots__ = ("_servers", "_watch", "dropped")

    def __init__(self, servers: AsyncServers, watch: Watch[AsyncConnection]) -> None:
        self.dropped: deque[str] = deque()
        self._servers = servers
        self._watch = watch

    def told(self, connection: AsyncConnection, report: ServerGroup) -> None:
        with self._servers._fleet() as fleet:
            fleet.watch_told(self._watch, report, clock())

    def answered(self, connection: AsyncConnection, answer: PendingAnswer) -> None:
        return None

    def ended(self, connection: AsyncConnection, error: BaseException) -> None:
        with self._servers._fleet() as fleet:
            fleet.watch_ended(clock(), self._watch, error)

    def ponged(self, connection: AsyncConnection) -> None:
        pings = self._watch.pings
        while pings and pings[0][2].events:
            with self._servers._fleet() as fleet:
                fleet.ponged(self._watch, clock())

    def position(self, value: int, database: str) -> str | None:
        return None


def _on_loop(loop: asyncio.AbstractEventLoop, function: Callable[[], None]) -> None:
    """Run what a cancel handle does on the pool's loop, at once when called there."""
    try:
        running: asyncio.AbstractEventLoop | None = asyncio.get_running_loop()
    except RuntimeError:
        running = None
    if running is loop:
        function()
        return
    with contextlib.suppress(RuntimeError):
        loop.call_soon_threadsafe(function)


def _cancel(task: asyncio.Task[AsyncConnection]) -> None:
    task.cancel()


def _evict(reference: weakref.ref[AsyncServers]) -> None:
    servers = reference()
    if servers is not None:
        servers.evict()


async def connect_one(kind: type[AsyncConnection], options: ConnectOptions) -> AsyncConnection:
    """Open one connection to the server that fits, and keep nothing else."""
    pool = PoolOptions(max_size=1, health_check=False, idle_timeout=0)
    servers = AsyncServers(options, pool, kind=kind)
    group = options.group
    ask = Ask(group.reads, group.staleness_ms, None, options.address.db_name)
    try:
        connection = await servers.acquire(servers.repeats(ask))
        connection._declares = servers.bounds(ask)
        connection._session.reports_unknown(options.report_unknown_commit_outcomes)
        connection._observer = None
        servers.disown(connection)
    finally:
        await servers.close(0)
    return connection
