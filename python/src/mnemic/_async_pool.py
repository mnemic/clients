# SPDX-License-Identifier: Apache-2.0
"""The asyncio connection pool and its leases: the synchronous pool's guarantees, with tasks waiting their turn on
futures."""

from __future__ import annotations

import asyncio
import contextlib
import math
import time
import uuid
import weakref
from collections.abc import AsyncIterator, Awaitable, Callable, Iterable, Sequence
from types import TracebackType
from typing import Self, TypeVar, cast

from mnemic._async import AsyncConnection, AsyncRows, AsyncSubscription, AsyncTransaction
from mnemic._async_servers import AsyncServers
from mnemic._client import CancelHandle, Outcome, PendingAnswer, StatementAnswer, declared, lease_released
from mnemic._fork import follow_forks
from mnemic._groups.again import Ending, Repeats, TransactionOutcome, settled_failure
from mnemic._groups.repeats import Work
from mnemic._groups.servers import Ask
from mnemic._groups.settings import DEFAULT_SELECT_TIMEOUT, DEFAULT_SETTLE_TIMEOUT, GroupOptions, read_ask
from mnemic._groups.view import ServerInfo
from mnemic._options import (
    DEFAULT_ACQUIRE_TIMEOUT,
    DEFAULT_CANCEL_GRACE,
    DEFAULT_CANCEL_ROW_BYTES,
    DEFAULT_CLOSE_TIMEOUT,
    DEFAULT_CONNECT_ANSWER_TIMEOUT,
    DEFAULT_CONNECT_TIMEOUT,
    DEFAULT_EVICTION_INTERVAL,
    DEFAULT_HEALTH_CHECK_BYPASS,
    DEFAULT_HEALTH_CHECK_TIMEOUT,
    DEFAULT_HEARTBEAT_INTERVAL,
    DEFAULT_IDLE_TIMEOUT,
    DEFAULT_MAX_SIZE,
    DEFAULT_MAX_UNREAD_NOTIFICATIONS,
    DEFAULT_RESET_TIMEOUT,
    ConnectOptions,
    PoolOptions,
    address_of,
)
from mnemic._secret import Secret
from mnemic._statement import Parameters, Statement, compile_statement, require_subscribe, statement_text
from mnemic._sync import DEFAULT_RETRY
from mnemic._telemetry import AVAILABLE, Instrumentation, PoolInstrumentation
from mnemic._tls import TlsOptions
from mnemic._transaction import NO_RETRY, BatchStatement, Isolation, RetryPolicy, batch_texts, begin_statement
from mnemic._url import Reads
from mnemic.errors import InterfaceError, MnemicError
from mnemic.protocol.connect import SessionParameter
from mnemic.protocol.frames import RequestOptions
from mnemic.types import SessionState

__all__ = ["AsyncConnectionPool", "AsyncLease"]

T = TypeVar("T")


class AsyncLease:
    """A pool's connection leased to one holder until `release` gives it back, which its `async with` block does at
    its end; see `Lease`."""

    def __init__(self, pool: AsyncConnectionPool, connection: AsyncConnection, ask: Ask | None = None) -> None:
        self._pool = pool
        self._connection = connection
        self._ask = ask
        """What the lease was asked for, when its statements are declared reads."""
        self._commits_itself = False
        """Whether statements of its last batch may commit by themselves, so that it is not sent a second time."""
        self._begun = False
        """Whether the `BEGIN` of a batch on it was answered."""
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

    def _asked(self, options: RequestOptions | None) -> RequestOptions | None:
        """The options of a statement on a lease acquired to read, declared a read outside a transaction."""
        if self._ask is None:
            return options
        return declared(options, self._pool._servers.bounds(self._ask), self._connection.session_state)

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
        return await self._connection._query(statement, parameters, self._asked(options), timeout, cancel)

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
        return await self._connection._execute(statement, parameters, self._asked(options), timeout, cancel)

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
            await self._pool._servers.release(self._connection)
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

    Lease a connection with `async with pool.connection() as lease:`. Creating the pool opens nothing; its first call
    binds it to the running loop.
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
        addresses: Sequence[str] | None = None,
        reads: Reads | None = None,
        staleness: float | None = None,
        direct: bool | None = None,
        group: uuid.UUID | str | None = None,
        own_writes: bool = True,
        select_timeout: float = DEFAULT_SELECT_TIMEOUT,
        settle_timeout: float = DEFAULT_SETTLE_TIMEOUT,
        on_servers_changed: Callable[[tuple[ServerInfo, ...]], None] | None = None,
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
            GroupOptions(
                addresses,
                reads,
                staleness,
                direct,
                group,
                own_writes,
                select_timeout,
                settle_timeout,
                on_servers_changed,
            ),
        )
        self.name = self._connect.pool_name(name)
        """The pool's name in its `db.client.connection.*` metrics."""
        self._metrics = PoolInstrumentation(self.name, max_size, self._connect.address) if AVAILABLE else None
        self._telemetry = Instrumentation(self._connect.address, trace_query_text) if AVAILABLE else None
        self._servers = AsyncServers(self._connect, self.options, self._metrics)
        # What the loop calls to follow a server group holds what the pool is made of, and not the pool.
        weakref.finalize(self, self._servers.forsake).atexit = False
        follow_forks(self)

    def _forked(self) -> None:
        """In a child process: begin anew, since the connections are the parent's."""
        self._servers.begin()

    # What the pool holds

    @property
    def size(self) -> int:
        """Connections open or opening, leased and idle together."""
        fleet = self._servers.fleet
        return fleet.idle_count + len(fleet.used) + fleet.opening_count

    @property
    def idle_count(self) -> int:
        return self._servers.fleet.idle_count

    @property
    def leased_count(self) -> int:
        return len(self._servers.fleet.used)

    @property
    def waiting(self) -> int:
        """Acquires waiting for a connection."""
        return self._servers.fleet.waiting

    @property
    def closed(self) -> bool:
        return self._servers.fleet.closed

    @property
    def servers(self) -> tuple[ServerInfo, ...]:
        """What the pool knows of its servers now, each with its state."""
        return self._servers.fleet.servers()

    @property
    def position(self) -> str | None:
        """The highest position of any answer; see `ConnectionPool.position`."""
        return self._servers.fleet.rules.position(self._connect.address.db_name)

    async def transaction_outcome(self, tx_id: uuid.UUID, age: float | None = None) -> TransactionOutcome:
        """Ask the server that takes writes what became of a transaction that began `age` seconds ago; see
        `ConnectionPool.transaction_outcome`."""
        if age is not None and not age >= 0:
            raise ValueError("The age of a transaction is zero or a positive number of seconds.")
        age_ms = None if age is None else math.ceil(age * 1000)
        return await self._servers.transaction_outcome(tx_id, age_ms, self._connect.address.db_name)

    # Leases

    def _reading(self, reads: Reads | None, staleness: float | None, after: str | None) -> Ask:
        """What a statement asks for that is no read unless its call says so."""
        database = self._connect.address.db_name
        if reads is None and staleness is None and after is None:
            return Ask(database=database)
        return read_ask(self._connect.group, database, reads, staleness, after)

    async def acquire(
        self,
        timeout: float | None = None,
        *,
        reads: Reads | None = None,
        staleness: float | None = None,
        after: str | None = None,
    ) -> AsyncLease:
        """Lease a connection, waiting up to `timeout` (by default the pool's `acquire_timeout`) for one, until the
        lease's `release` gives it back; see `ConnectionPool.acquire`."""
        ask = self._reading(reads, staleness, after)
        repeats = self._servers.repeats(ask, timeout)
        repeats.leases = True
        connection = await self._servers.acquire(repeats, timeout)
        return AsyncLease(self, connection, None if ask.reads == "writable" else ask)

    @contextlib.asynccontextmanager
    async def connection(
        self,
        timeout: float | None = None,
        *,
        reads: Reads | None = None,
        staleness: float | None = None,
        after: str | None = None,
    ) -> AsyncIterator[AsyncLease]:
        """Lease a connection for the `async with` block, and give the lease back when the block ends; see
        `acquire`."""
        async with await self.acquire(timeout, reads=reads, staleness=staleness, after=after) as lease:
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

    async def _attempts(
        self,
        ask: Ask,
        run: Callable[[AsyncLease, float | None], Awaitable[T]],
        failed: Callable[[BaseException], None],
        timeout: float | None = None,
        cancel: CancelHandle | None = None,
        repeats: Repeats | None = None,
        holds: bool = False,
    ) -> T:
        """Run work on a lease, and once more on another while it is known that nothing came of it; see
        `ConnectionPool._attempts`."""
        servers = self._servers
        repeats = repeats or servers.repeats(ask, timeout)
        while True:
            try:
                lease = AsyncLease(self, await servers.acquire(repeats, cancel=cancel))
            except BaseException as error:
                if self._telemetry is not None and error is not repeats.failure:
                    failed(error)
                raise
            keeps = False
            try:
                left = timeout
                if repeats.until is not None and servers.follows_group:
                    left = max(repeats.until - time.monotonic(), 0.001)
                result = await run(lease, left)
                keeps = holds
                return result
            except MnemicError as error:
                if lease._commits_itself:
                    work = Work.BATCH
                else:
                    work = Work.STATEMENT if servers.bounds(ask) is None else Work.DECLARED_READ
                if not servers.follows(repeats, work, lease._connection._latest, error, begun=lease._begun):
                    servers.failed(error)
                    raise
            finally:
                if not keeps:
                    await lease.release()

    def _failed(self, statement: Statement) -> Callable[[BaseException], None]:
        """Records the operation of a statement no connection came for."""

        def failed(error: BaseException) -> None:
            assert self._telemetry is not None
            self._telemetry.failed(statement_text(statement), error)

        return failed

    async def query(
        self,
        statement: Statement,
        parameters: Parameters | None = None,
        *,
        options: RequestOptions | None = None,
        timeout: float | None = None,
        cancel: CancelHandle | None = None,
        reads: Reads | None = None,
        staleness: float | None = None,
        after: str | None = None,
    ) -> AsyncRows:
        """Run a statement on a lease held until its rows run out or are closed; see `ConnectionPool.query`.

        Read the rows to their end, or close them, as `async with` does: rows left unread keep their connection leased.
        """
        ask = read_ask(self._connect.group, self._connect.address.db_name, reads, staleness, after)
        servers = self._servers
        repeats = servers.repeats(ask, timeout)

        async def run(lease: AsyncLease, left: float | None) -> AsyncRows:
            asked = declared(options, servers.bounds(ask), SessionState(0))
            rows = await lease.query(statement, parameters, options=asked, timeout=left, cancel=cancel)
            await rows._hold(lease.release)
            return rows

        async def again(answer: PendingAnswer, error: BaseException, count: int) -> AsyncRows | None:
            work = Work.DECLARED_READ if answer.only_reads else Work.STATEMENT
            if count or not servers.follows(repeats, work, answer, error):
                servers.failed(error)
                return None
            return await self._attempts(ask, run, self._failed(statement), timeout, cancel, repeats, holds=True)

        rows = await self._attempts(ask, run, self._failed(statement), timeout, cancel, repeats, holds=True)
        rows._again = again
        return rows

    async def subscribe(self, statement: Statement, parameters: Parameters | None = None) -> AsyncSubscription:
        """Run a `SUBSCRIBE` statement on a lease it keeps until it ends; see `ConnectionPool.subscribe`."""
        mql, bound = self._subscription_statement(statement, parameters)

        async def run(lease: AsyncLease, left: float | None) -> AsyncSubscription:
            subscription = await lease.subscribe(mql, bound)
            subscription._hold(lease.release)
            return subscription

        return await self._attempts(self._reading(None, None, None), run, self._failed(mql), holds=True)

    async def execute(
        self,
        statement: Statement,
        parameters: Parameters | None = None,
        *,
        options: RequestOptions | None = None,
        timeout: float | None = None,
        cancel: CancelHandle | None = None,
        reads: Reads | None = None,
        staleness: float | None = None,
        after: str | None = None,
    ) -> Outcome:
        """Run one statement on a lease; see `ConnectionPool.execute`."""
        ask = self._reading(reads, staleness, after)

        async def run(lease: AsyncLease, left: float | None) -> Outcome:
            asked = declared(options, self._servers.bounds(ask), SessionState(0))
            return await lease.execute(statement, parameters, options=asked, timeout=left, cancel=cancel)

        return await self._attempts(ask, run, self._failed(statement), timeout, cancel)

    async def _begins(self, isolation: Isolation | None, repeats: Repeats | None = None) -> AsyncLease:
        """Lease a connection for a transaction, whose operation is its `BEGIN TRANSACTION` when none comes."""
        servers = self._servers
        try:
            acquired = await servers.acquire(repeats or servers.repeats(self._reading(None, None, None)))
            return AsyncLease(self, acquired)
        except BaseException as error:
            if self._telemetry is not None:
                self._telemetry.failed(begin_statement(isolation), error)
            raise

    @contextlib.asynccontextmanager
    async def transaction(self, isolation: Isolation | None = None) -> AsyncIterator[AsyncTransaction]:
        """A transaction on a lease held for the `async with` block; see `ConnectionPool.transaction`."""
        try:
            async with await self._begins(isolation) as lease, lease.transaction(isolation) as transaction:
                yield transaction
        except MnemicError as error:
            self._servers.failed(error)
            raise

    async def run_transaction(
        self,
        work: Callable[[AsyncTransaction], Awaitable[T]],
        *,
        isolation: Isolation | None = None,
        retry: RetryPolicy | None = DEFAULT_RETRY,
    ) -> T:
        """Run `work` in a retried transaction on a lease; see `ConnectionPool.run_transaction`.

        On a server group a task cancelled once the `COMMIT` was sent, and before anybody said what became of it,
        raises `TransactionOutcomeUnknownError` from its `CancelledError`, which alone would say that nothing happened.
        """
        try:
            return await self._run(work, isolation, retry or NO_RETRY)
        except MnemicError as error:
            self._servers.failed(error)
            raise

    async def _run(
        self, work: Callable[[AsyncTransaction], Awaitable[T]], isolation: Isolation | None, policy: RetryPolicy
    ) -> T:
        servers = self._servers
        repeats = servers.repeats(self._reading(None, None, None))
        repeats.most = policy.attempts
        attempt = 1
        while True:
            lost: list[int] = []
            lease = await self._begins(isolation, repeats)
            ending = Ending() if servers.follows_group else None
            try:
                async with lease:
                    return await lease._connection._run_transaction(
                        work, isolation, policy, attempt, lost, lease, ending
                    )
            except BaseException as error:
                if ending is None:
                    if not isinstance(error, Exception) or not lost or lost[0] >= policy.attempts:
                        raise
                    pause = policy.delay(lost[0])
                    attempt = lost[0] + 1
                else:
                    failure = error
                    if ending.in_doubt:
                        assert ending.tx_id is not None
                        if not isinstance(error, Exception):
                            raise servers.stopped(ending.tx_id, repeats.ask.database) from error
                        if await servers.settle(ending.tx_id, ending.began, repeats.ask.database, error):
                            return cast(T, ending.result)
                        failure = settled_failure(error)
                    follows = servers.after_transaction(repeats, ending, failure, policy)
                    if follows is None:
                        if failure is error:
                            raise
                        raise failure from None
                    pause = follows
            await servers.sleep(pause)

    async def batch(
        self,
        statements: Sequence[BatchStatement],
        *,
        timeout: float | None = None,
        cancel: CancelHandle | None = None,
    ) -> list[Outcome]:
        """Run statements as one pipelined transaction on a lease; see `AsyncConnection.batch`.

        An empty batch leases nothing and sends nothing, and returns an empty list. On a server group a batch that
        certainly had no effect is sent again. One with a statement that may commit by itself, which is any whose first
        word is not `FROM`, `WITH`, `INSERT`, `UPDATE`, `REPLACE`, `DELETE`, `SEAL` or `UNSEAL`, is sent again only when
        nothing of it was written.
        """
        if not statements and not isinstance(statements, (str, bytes)):
            if self._telemetry is not None:
                self._telemetry.start_batch([]).end()
            return []
        if not isinstance(statements, (str, bytes)):
            # An iterator would have nothing left for a second attempt.
            statements = tuple(statements)

        async def run(lease: AsyncLease, left: float | None) -> list[Outcome]:
            return await lease.batch(statements, timeout=left, cancel=cancel)

        def failed(error: BaseException) -> None:
            assert self._telemetry is not None
            self._telemetry.failed_batch(batch_texts(statements), error)

        return await self._attempts(self._reading(None, None, None), run, failed, timeout, cancel)

    # Closing

    async def close(self, timeout: float | None = DEFAULT_CLOSE_TIMEOUT) -> None:
        """Close the pool: refuse new acquires, close idle connections, and wait up to `timeout` for leases to return.

        A lease still out when the time is up is closed under its holder.
        """
        await self._servers.close(timeout)

    async def __aenter__(self) -> Self:
        return self

    async def __aexit__(
        self, kind: type[BaseException] | None, value: BaseException | None, traceback: TracebackType | None
    ) -> None:
        await self.close()
