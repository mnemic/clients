# SPDX-License-Identifier: Apache-2.0
"""The asyncio connection pool and its leases: the synchronous pool's guarantees, with tasks waiting their turn on
futures."""

from __future__ import annotations

import asyncio
import collections
import contextlib
import time
import weakref
from collections.abc import AsyncIterator, Awaitable, Callable, Iterable, Sequence
from types import TracebackType
from typing import Self, TypeVar

from mnemic._async import AsyncConnection, AsyncRows, AsyncSubscription, AsyncTransaction
from mnemic._client import PROBE_UNANSWERED, CancelHandle, Outcome, StatementAnswer, lease_released
from mnemic._fork import follow_forks
from mnemic._options import (
    DEFAULT_CANCEL_GRACE,
    DEFAULT_CANCEL_ROW_BYTES,
    DEFAULT_CONNECT_ANSWER_TIMEOUT,
    DEFAULT_CONNECT_TIMEOUT,
    DEFAULT_HEARTBEAT_INTERVAL,
    DEFAULT_MAX_UNREAD_NOTIFICATIONS,
    ConnectOptions,
    address_of,
)
from mnemic._pool import (
    DEFAULT_ACQUIRE_TIMEOUT,
    DEFAULT_CLOSE_TIMEOUT,
    DEFAULT_EVICTION_INTERVAL,
    DEFAULT_HEALTH_CHECK_BYPASS,
    DEFAULT_HEALTH_CHECK_TIMEOUT,
    DEFAULT_IDLE_TIMEOUT,
    DEFAULT_MAX_SIZE,
    DEFAULT_RESET_TIMEOUT,
    PoolOptions,
    exhausted,
)
from mnemic._secret import Secret
from mnemic._statement import Parameters, Statement, compile_statement, require_subscribe, statement_text
from mnemic._sync import DEFAULT_RETRY
from mnemic._telemetry import AVAILABLE, Instrumentation, PoolInstrumentation
from mnemic._tls import TlsOptions
from mnemic._transaction import NO_RETRY, BatchStatement, Isolation, RetryPolicy, batch_texts, begin_statement
from mnemic.errors import InterfaceError, MnemicError
from mnemic.protocol.connect import SessionParameter
from mnemic.protocol.frames import RequestOptions
from mnemic.types import SessionState

__all__ = ["AsyncConnectionPool", "AsyncLease"]

T = TypeVar("T")

_CAPACITY = object()
"""What a waiter's future resolves to when the pool has room for it to open a connection."""


class AsyncLease:
    """A pool's connection leased to one holder until `release` gives it back, which its `async with` block does at
    its end; see `Lease`."""

    def __init__(self, pool: AsyncConnectionPool, connection: AsyncConnection) -> None:
        self._pool = pool
        self._connection = connection
        self._released = False
        self._returned = asyncio.Event()
        """Set once the pool took the connection back, which a second release waits for."""

    @property
    def released(self) -> bool:
        """Whether the lease was given back."""
        return self._released

    @property
    def closed(self) -> bool:
        """Whether the lease can no longer run anything: it was given back, or its connection can no longer send."""
        return self._released or self._connection.closed

    def _leased(self) -> AsyncConnection:
        """The leased connection, or the refusal of a call once the lease was given back."""
        if self._released:
            raise lease_released()
        return self._connection

    @property
    def server_version(self) -> str | None:
        """The server's release, as the leased connection's Connect-Ok reported it; for diagnostics only."""
        return self._leased().server_version

    @property
    def db_name(self) -> str:
        """The database the session is bound to; empty on a server-level connection."""
        return self._leased().db_name

    @property
    def schema_level(self) -> int:
        """The bound database's schema level, as the server last reported it."""
        return self._leased().schema_level

    @property
    def session_state(self) -> SessionState:
        """What the session holds, as the last answer reported it."""
        return self._leased().session_state

    @property
    def needs_reset(self) -> bool:
        """Whether the session holds state that the pool resets when the lease is given back."""
        return self._leased().needs_reset

    def _refuse(self, statement: Statement) -> InterfaceError:
        """The refusal of a statement on the lease given back, recorded as an operation that failed."""
        error = lease_released()
        self._connection._refused(statement, error)
        return error

    async def query(
        self,
        statement: Statement,
        parameters: Parameters | None = None,
        *,
        options: RequestOptions | None = None,
        timeout: float | None = None,
        cancel: CancelHandle | None = None,
    ) -> AsyncRows:
        """Run a statement on the leased connection and stream its rows; see `AsyncConnection.query`."""
        if self._released:
            raise self._refuse(statement)
        return await self._connection.query(statement, parameters, options=options, timeout=timeout, cancel=cancel)

    async def execute(
        self,
        statement: Statement,
        parameters: Parameters | None = None,
        *,
        options: RequestOptions | None = None,
        timeout: float | None = None,
        cancel: CancelHandle | None = None,
    ) -> Outcome:
        """Run a statement on the leased connection; see `AsyncConnection.execute`."""
        if self._released:
            raise self._refuse(statement)
        return await self._connection.execute(statement, parameters, options=options, timeout=timeout, cancel=cancel)

    async def subscribe(
        self, statement: Statement, parameters: Parameters | None = None, *, timeout: float | None = None
    ) -> AsyncSubscription:
        """Run a `SUBSCRIBE` statement on the leased connection; see `AsyncConnection.subscribe`. The subscription
        ends when the lease is given back."""
        if self._released:
            raise self._refuse(statement)
        return await self._connection.subscribe(statement, parameters, timeout=timeout)

    async def ping(self, timeout: float | None = None) -> float:
        """Prove the leased connection alive; see `AsyncConnection.ping`."""
        if self._released:
            raise lease_released()
        return await self._connection.ping(timeout)

    async def reset(self, timeout: float | None = None) -> None:
        """Reset the leased connection's session; see `AsyncConnection.reset`."""
        if self._released:
            raise lease_released()
        await self._connection.reset(timeout)

    def transaction(self, isolation: Isolation | None = None) -> AsyncTransaction:
        """A transaction on the leased connection for an `async with` block; see `AsyncConnection.transaction`.
        Giving the lease back ends it."""
        if self._released:
            raise self._refuse(begin_statement(isolation))
        transaction = self._connection.transaction(isolation)
        transaction._lease = self
        return transaction

    async def run_transaction(
        self,
        work: Callable[[AsyncTransaction], Awaitable[T]],
        *,
        isolation: Isolation | None = None,
        retry: RetryPolicy | None = DEFAULT_RETRY,
    ) -> T:
        """Run `work` in a retried transaction on the leased connection, every attempt on it; see
        `AsyncConnection.run_transaction`."""
        if self._released:
            raise self._refuse(begin_statement(isolation))
        return await self._connection._run_transaction(work, isolation, retry or NO_RETRY, 1, [], self)

    async def batch(
        self,
        statements: Sequence[BatchStatement],
        *,
        timeout: float | None = None,
        cancel: CancelHandle | None = None,
    ) -> list[Outcome]:
        """Run statements as one pipelined transaction on the leased connection; see `AsyncConnection.batch`."""
        if self._released:
            error = lease_released()
            self._connection._refused_batch(statements, error)
            raise error
        return await self._connection._batch_on(statements, timeout, cancel, self)

    async def release(self) -> None:
        """Give the connection back to the pool; releasing again does nothing more, once the pool took it back.

        See `Lease.release`.
        """
        if self._released:
            await self._returned.wait()
            return
        self._released = True
        # A transaction function the lease runs sends nothing more: the next holder's statements are not its own.
        self._connection._leave_attempt()
        try:
            await self._pool._release(self._connection)
        finally:
            self._returned.set()

    async def __aenter__(self) -> Self:
        return self

    async def __aexit__(
        self, kind: type[BaseException] | None, value: BaseException | None, traceback: TracebackType | None
    ) -> None:
        await self.release()


class AsyncConnectionPool:
    """A pool of connections to one database, as one user, with one set of options, for asyncio; see `ConnectionPool`.

    Lease a connection with `async with pool.connection() as lease:`. Creating the pool opens nothing; its first
    acquire starts the eviction task in the running loop.
    """

    def __init__(
        self,
        url: str,
        *,
        user: str | None = None,
        password: str | None = None,
        tls: TlsOptions | None = None,
        max_size: int = DEFAULT_MAX_SIZE,
        acquire_timeout: float = DEFAULT_ACQUIRE_TIMEOUT,
        idle_timeout: float = DEFAULT_IDLE_TIMEOUT,
        health_check: bool = True,
        health_check_bypass: float = DEFAULT_HEALTH_CHECK_BYPASS,
        health_check_timeout: float = DEFAULT_HEALTH_CHECK_TIMEOUT,
        reset_timeout: float = DEFAULT_RESET_TIMEOUT,
        eviction_interval: float = DEFAULT_EVICTION_INTERVAL,
        connect_timeout: float | None = DEFAULT_CONNECT_TIMEOUT,
        heartbeat_interval: float | None = DEFAULT_HEARTBEAT_INTERVAL,
        cancel_grace: float = DEFAULT_CANCEL_GRACE,
        trace_query_text: bool = False,
        cancel_row_bytes: int = DEFAULT_CANCEL_ROW_BYTES,
        max_unread_notifications: int = DEFAULT_MAX_UNREAD_NOTIFICATIONS,
        connect_answer_timeout: float | None = DEFAULT_CONNECT_ANSWER_TIMEOUT,
        session_parameters: Iterable[SessionParameter] = (),
        on_statement_answered: Callable[[StatementAnswer], None] | None = None,
        report_unknown_commit_outcomes: bool = False,
        name: str | None = None,
    ) -> None:
        target = Secret(url), user, None if password is None else Secret(password)
        # The traceback of a failure shows the variables of this frame.
        del url, password
        self.options = PoolOptions(
            max_size,
            acquire_timeout,
            idle_timeout,
            health_check,
            health_check_bypass,
            health_check_timeout,
            reset_timeout,
            eviction_interval,
        )
        self._connect = ConnectOptions(
            address_of(*target, tls),
            tls,
            connect_timeout,
            heartbeat_interval,
            cancel_grace,
            trace_query_text,
            cancel_row_bytes,
            max_unread_notifications,
            connect_answer_timeout,
            session_parameters,
            on_statement_answered,
            report_unknown_commit_outcomes,
        )
        self.name = self._connect.pool_name(name)
        """The pool's name in its `db.client.connection.*` metrics."""
        self._metrics = PoolInstrumentation(self.name, max_size, self._connect.address) if AVAILABLE else None
        self._telemetry = Instrumentation(self._connect.address, trace_query_text) if AVAILABLE else None
        self._closed = False
        self._closed_metrics = False
        self._begin()
        follow_forks(self)

    def _begin(self) -> None:
        """Hold nothing yet."""
        self._published = (0, 0, 0)
        self._leased_at: dict[int, float] = {}
        self._idle: collections.deque[tuple[AsyncConnection, float]] = collections.deque()
        self._leased: dict[int, AsyncConnection] = {}
        self._opening = 0
        self._waiters: collections.deque[asyncio.Future[object]] = collections.deque()
        self._drained: asyncio.Event | None = None
        self._evictor: asyncio.Task[None] | None = None

    def _forked(self) -> None:
        """In a child process: begin anew, since the connections are the parent's."""
        self._begin()

    # What the pool holds

    @property
    def size(self) -> int:
        """Connections open or opening, leased and idle together."""
        return len(self._idle) + len(self._leased) + self._opening

    @property
    def idle_count(self) -> int:
        return len(self._idle)

    @property
    def leased_count(self) -> int:
        return len(self._leased)

    @property
    def waiting(self) -> int:
        """Acquires waiting for a connection."""
        return len(self._waiters)

    @property
    def closed(self) -> bool:
        return self._closed

    def _publish(self) -> None:
        """Bring the connection-count metrics to the pool's state."""
        metrics = self._metrics
        if metrics is None:
            return
        idle, used, pending = len(self._idle), len(self._leased), len(self._waiters)
        old_idle, old_used, old_pending = self._published
        if idle != old_idle:
            metrics.idle(idle - old_idle)
        if used != old_used:
            metrics.used(used - old_used)
        if pending != old_pending:
            metrics.pending(pending - old_pending)
        self._published = (idle, used, pending)

    def _leased_now(self, connection: AsyncConnection, started: float) -> AsyncConnection:
        now = time.monotonic()
        self._leased_at[id(connection)] = now
        self._publish()
        if self._metrics is not None:
            self._metrics.waited(now - started)
        return connection

    # Leases

    async def acquire(self, timeout: float | None = None) -> AsyncLease:
        """Lease a connection, waiting up to `timeout` (by default the pool's `acquire_timeout`) for one, until the
        lease's `release` gives it back."""
        return AsyncLease(self, await self._acquire(timeout))

    async def _acquire(self, timeout: float | None) -> AsyncConnection:
        wait = self.options.acquire_timeout if timeout is None else timeout
        started = time.monotonic()
        loop = asyncio.get_running_loop()
        self._start_evictor()
        while True:
            if self._closed:
                raise InterfaceError("The pool is closed.")
            connection: AsyncConnection | None = None
            open_new = False
            if not self._waiters and self._idle:
                connection, _ = self._idle.pop()
                self._leased[id(connection)] = connection
            elif not self._waiters and self.size < self.options.max_size:
                self._opening += 1
                open_new = True
            else:
                waiter: asyncio.Future[object] = loop.create_future()
                self._waiters.append(waiter)
                self._publish()
                handed = await self._wait(waiter, started + wait, started)
                if handed is _CAPACITY:
                    open_new = True
                else:
                    assert isinstance(handed, AsyncConnection)
                    connection = handed
            if open_new:
                return self._leased_now(await self._open(), started)
            assert connection is not None
            if await self._ready(connection):
                return self._leased_now(connection, started)
            await self._discard(connection)

    async def _wait(self, waiter: asyncio.Future[object], deadline: float, started: float) -> object:
        try:
            async with asyncio.timeout(max(deadline - time.monotonic(), 0.0)):
                return await asyncio.shield(waiter)
        except BaseException as error:
            if waiter.done() and not waiter.cancelled() and waiter.exception() is None:
                # The handoff and the timeout or cancellation crossed: give back what was handed over.
                self._give_back(waiter.result())
            else:
                with contextlib.suppress(ValueError):
                    self._waiters.remove(waiter)
                waiter.cancel()
            self._publish()
            if isinstance(error, TimeoutError):
                if self._metrics is not None:
                    self._metrics.timed_out()
                raise exhausted(self._connect.address, self.options.max_size, time.monotonic() - started) from None
            raise

    def _give_back(self, handed: object) -> None:
        if handed is _CAPACITY:
            self._opening -= 1
            self._hand_capacity()
        elif isinstance(handed, AsyncConnection):
            del self._leased[id(handed)]
            self._returned(handed)

    async def _open(self) -> AsyncConnection:
        options = self._connect
        opening = time.monotonic()
        try:
            connection = await AsyncConnection._open(options)
        except BaseException:
            self._opening -= 1
            self._hand_capacity()
            self._publish()
            raise
        if self._metrics is not None:
            self._metrics.created(time.monotonic() - opening)
        self._opening -= 1
        if not self._closed:
            self._leased[id(connection)] = connection
            return connection
        self._hand_capacity()
        await connection.close()
        raise InterfaceError("The pool is closed.")

    async def _ready(self, connection: AsyncConnection) -> bool:
        if not connection._reusable:
            return False
        options = self.options
        if options.health_check and time.monotonic() - connection._last_received >= options.health_check_bypass:
            try:
                async with asyncio.timeout(options.health_check_timeout):
                    await connection.ping()
            except TimeoutError:
                # The probe's bound passed: the connection closes for it, which a later refusal on it reports.
                connection._abort(TimeoutError(PROBE_UNANSWERED))
                return False
            except MnemicError:
                return False
        return connection._reusable

    async def _release(self, connection: AsyncConnection) -> None:
        """Take a lease's connection back: settled, reset when its session holds state, or closed when it cannot
        serve."""
        if self._leased.get(id(connection)) is not connection:
            if self._closed or connection.closed:
                # Closed under its holder with the pool, or left to a child process by its parent.
                return
            raise InterfaceError("The connection was not leased from this pool.")
        reusable = not self._closed and await self._prepare(connection)
        del self._leased[id(connection)]
        leased_at = self._leased_at.pop(id(connection), None)
        if self._metrics is not None and leased_at is not None:
            self._metrics.held(time.monotonic() - leased_at)
        if reusable and not self._closed:
            self._returned(connection)
            self._publish()
        else:
            self._hand_capacity()
            self._publish()
            await connection.close()
        self._signal_drained()

    def _returned(self, connection: AsyncConnection) -> None:
        """A reusable connection came back: hand it to the first waiter, or keep it idle."""
        while self._waiters:
            waiter = self._waiters.popleft()
            if not waiter.done():
                self._leased[id(connection)] = connection
                waiter.set_result(connection)
                return
        self._idle.append((connection, time.monotonic()))

    async def _prepare(self, connection: AsyncConnection) -> bool:
        if not connection._reusable:
            return False
        if connection.busy:
            # A request still awaiting its answer: nothing one holder sent may reach the next.
            return False
        if connection.needs_reset:
            try:
                await connection.reset(self.options.reset_timeout)
            except (MnemicError, TimeoutError):
                return False
        return connection._reusable

    async def _discard(self, connection: AsyncConnection) -> None:
        self._leased.pop(id(connection), None)
        self._hand_capacity()
        self._publish()
        self._signal_drained()
        await connection.close()

    def _hand_capacity(self) -> None:
        while self._waiters and not self._closed:
            waiter = self._waiters.popleft()
            if not waiter.done():
                self._opening += 1
                waiter.set_result(_CAPACITY)
                return

    @contextlib.asynccontextmanager
    async def connection(self, timeout: float | None = None) -> AsyncIterator[AsyncLease]:
        """Lease a connection for the `async with` block, and give the lease back when the block ends."""
        async with await self.acquire(timeout) as lease:
            yield lease

    # Statements on a lease

    def _subscription_statement(
        self, statement: Statement, parameters: Parameters | None
    ) -> tuple[str, Parameters | None]:
        """A subscription's text and parameters, refused, as its connection would refuse them, before a connection is
        leased for it, and recorded as an operation when refused."""
        mql: str | None = None
        try:
            mql, bound = compile_statement(statement, parameters)
            require_subscribe(mql)
        except BaseException as error:
            if self._telemetry is not None:
                self._telemetry.failed(mql, error)
            raise
        return mql, bound

    async def _acquire_for(self, statement: Statement) -> AsyncLease:
        """Lease a connection for a statement, recording the statement's operation when no connection comes."""
        try:
            return await self.acquire()
        except BaseException as error:
            if self._telemetry is not None:
                self._telemetry.failed(statement_text(statement), error)
            raise

    async def query(
        self,
        statement: Statement,
        parameters: Parameters | None = None,
        *,
        options: RequestOptions | None = None,
        timeout: float | None = None,
        cancel: CancelHandle | None = None,
    ) -> AsyncRows:
        """Run a statement on a lease held until its rows run out or are closed; see `AsyncConnection.query`.

        Read the rows to their end, or close them, as `async with` does: rows left unread keep their connection leased.
        """
        lease = await self._acquire_for(statement)
        try:
            rows = await lease.query(statement, parameters, options=options, timeout=timeout, cancel=cancel)
        except BaseException:
            await lease.release()
            raise
        await rows._hold(lease.release)
        return rows

    async def subscribe(self, statement: Statement, parameters: Parameters | None = None) -> AsyncSubscription:
        """Run a `SUBSCRIBE` statement on a lease it keeps until it ends; see `ConnectionPool.subscribe`."""
        mql, bound = self._subscription_statement(statement, parameters)
        lease = await self._acquire_for(mql)
        try:
            subscription = await lease.subscribe(mql, bound)
        except BaseException:
            await lease.release()
            raise
        subscription._hold(lease.release)
        return subscription

    async def execute(
        self,
        statement: Statement,
        parameters: Parameters | None = None,
        *,
        options: RequestOptions | None = None,
        timeout: float | None = None,
        cancel: CancelHandle | None = None,
    ) -> Outcome:
        """Run one statement on a lease; see `AsyncConnection.execute`."""
        async with await self._acquire_for(statement) as lease:
            return await lease.execute(statement, parameters, options=options, timeout=timeout, cancel=cancel)

    @contextlib.asynccontextmanager
    async def transaction(self, isolation: Isolation | None = None) -> AsyncIterator[AsyncTransaction]:
        """A transaction on a lease held for the `async with` block; see `ConnectionPool.transaction`."""
        async with await self._acquire_for(begin_statement(isolation)) as lease, lease.transaction(isolation) as tx:
            yield tx

    async def run_transaction(
        self,
        work: Callable[[AsyncTransaction], Awaitable[T]],
        *,
        isolation: Isolation | None = None,
        retry: RetryPolicy | None = DEFAULT_RETRY,
    ) -> T:
        """Run `work` in a retried transaction on a lease; see `ConnectionPool.run_transaction`."""
        policy = retry or NO_RETRY
        attempt = 1
        while True:
            lost: list[int] = []
            try:
                async with await self._acquire_for(begin_statement(isolation)) as lease:
                    return await lease._connection._run_transaction(work, isolation, policy, attempt, lost, lease)
            except Exception:
                if not lost or lost[0] >= policy.attempts:
                    raise
            await asyncio.sleep(policy.delay(lost[0]))
            attempt = lost[0] + 1

    async def batch(
        self,
        statements: Sequence[BatchStatement],
        *,
        timeout: float | None = None,
        cancel: CancelHandle | None = None,
    ) -> list[Outcome]:
        """Run statements as one pipelined transaction on a lease; see `AsyncConnection.batch`.

        An empty batch leases nothing and sends nothing, and returns an empty list.
        """
        if not statements and not isinstance(statements, (str, bytes)):
            if self._telemetry is not None:
                self._telemetry.start_batch([]).end()
            return []
        try:
            lease = await self.acquire()
        except BaseException as error:
            if self._telemetry is not None:
                self._telemetry.failed_batch(batch_texts(statements), error)
            raise
        async with lease:
            return await lease.batch(statements, timeout=timeout, cancel=cancel)

    # Eviction and closing

    def _start_evictor(self) -> None:
        if self._evictor is None and not self._closed:
            self._evictor = asyncio.get_running_loop().create_task(
                _evict(weakref.ref(self), self.options.eviction_interval)
            )

    async def _evict(self) -> None:
        now = time.monotonic()
        limit = self.options.idle_timeout
        keep: collections.deque[tuple[AsyncConnection, float]] = collections.deque()
        evicted = []
        for connection, since in self._idle:
            if not connection._reusable or (limit > 0 and now - since >= limit):
                evicted.append(connection)
                self._hand_capacity()
            else:
                keep.append((connection, since))
        self._idle = keep
        self._publish()
        for connection in evicted:
            await connection.close()

    def _signal_drained(self) -> None:
        if self._drained is not None and not self._leased:
            self._drained.set()

    async def close(self, timeout: float | None = DEFAULT_CLOSE_TIMEOUT) -> None:
        """Close the pool: refuse new acquires, close idle connections, and wait up to `timeout` for leases to return.

        A lease still out when the time is up is closed under its holder.
        """
        self._closed = True
        if self._evictor is not None:
            self._evictor.cancel()
        while self._waiters:
            waiter = self._waiters.popleft()
            if not waiter.done():
                waiter.set_exception(InterfaceError("The pool is closed."))
        idle = [connection for connection, _ in self._idle]
        self._idle.clear()
        self._publish()
        for connection in idle:
            await connection.close()
        if self._leased:
            self._drained = asyncio.Event()
            with contextlib.suppress(TimeoutError):
                async with asyncio.timeout(timeout):
                    await self._drained.wait()
        leased = list(self._leased.values())
        self._leased.clear()
        self._publish()
        if self._metrics is not None and not self._closed_metrics:
            self._closed_metrics = True
            self._metrics.closed(self.options.max_size)
        for connection in leased:
            await connection.close()

    async def __aenter__(self) -> Self:
        return self

    async def __aexit__(
        self, kind: type[BaseException] | None, value: BaseException | None, traceback: TracebackType | None
    ) -> None:
        await self.close()


async def _evict(reference: weakref.ref[AsyncConnectionPool], interval: float) -> None:
    while True:
        await asyncio.sleep(interval)
        pool = reference()
        if pool is None:
            return
        try:
            await pool._evict()
        finally:
            del pool
