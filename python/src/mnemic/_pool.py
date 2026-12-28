# SPDX-License-Identifier: Apache-2.0
"""The synchronous connection pool and its leases.

A pool holds connections of one URL and one set of options, so a lease is always of a connection opened with exactly
them. A lease is exclusive, and a handle of its own: once given back it refuses every call, since its connection may
already be the next holder's. A connection returned while its session holds state is reset before anyone leases it
again; one that failed, that the server ended, that used every request identifier or whose reset failed is closed and
never leased again, and so is one returned with a request still awaiting its answer.
"""

from __future__ import annotations

import collections
import contextlib
import threading
import time
import weakref
from collections.abc import Callable, Iterable, Iterator, Sequence
from dataclasses import dataclass
from types import TracebackType
from typing import Final, Self, TypeVar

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
from mnemic._secret import Secret
from mnemic._statement import Parameters, Statement, compile_statement, require_subscribe, statement_text
from mnemic._sync import (
    DEFAULT_RETRY,
    Connection,
    Rows,
    Subscription,
    Transaction,
)
from mnemic._telemetry import AVAILABLE, Instrumentation, PoolInstrumentation
from mnemic._tls import TlsOptions
from mnemic._transaction import NO_RETRY, BatchStatement, Isolation, RetryPolicy, batch_texts, begin_statement
from mnemic._url import Address
from mnemic.errors import InterfaceError, MnemicError, PoolExhaustedError
from mnemic.protocol.connect import SessionParameter
from mnemic.protocol.frames import RequestOptions
from mnemic.types import SessionState

__all__ = ["ConnectionPool", "Lease", "PoolOptions"]

T = TypeVar("T")

DEFAULT_MAX_SIZE: Final = 16
DEFAULT_ACQUIRE_TIMEOUT: Final = 10.0
DEFAULT_IDLE_TIMEOUT: Final = 300.0
DEFAULT_HEALTH_CHECK_BYPASS: Final = 0.5
DEFAULT_HEALTH_CHECK_TIMEOUT: Final = 2.0
DEFAULT_RESET_TIMEOUT: Final = 5.0
DEFAULT_EVICTION_INTERVAL: Final = 60.0
DEFAULT_CLOSE_TIMEOUT: Final = 5.0


@dataclass(frozen=True, slots=True)
class PoolOptions:
    """How a pool sizes, probes, resets and evicts its connections; both pools take these as keyword arguments."""

    max_size: int = DEFAULT_MAX_SIZE
    """Connections the pool holds at most, leased and idle together."""
    acquire_timeout: float = DEFAULT_ACQUIRE_TIMEOUT
    """Seconds an acquire waits for a connection when all are leased; zero fails at once."""
    idle_timeout: float = DEFAULT_IDLE_TIMEOUT
    """Seconds a connection may sit idle before it is closed; zero keeps idle connections."""
    health_check: bool = True
    """Ping a reused connection before leasing it."""
    health_check_bypass: float = DEFAULT_HEALTH_CHECK_BYPASS
    """Skip the ping when the server sent something on the connection less than this many seconds ago."""
    health_check_timeout: float = DEFAULT_HEALTH_CHECK_TIMEOUT
    """Seconds the health check's Pong may take before the connection is replaced."""
    reset_timeout: float = DEFAULT_RESET_TIMEOUT
    """Seconds a reset may take before its connection is closed instead."""
    eviction_interval: float = DEFAULT_EVICTION_INTERVAL
    """Seconds between the checks that close idle connections past their time or ended by the server."""

    def __post_init__(self) -> None:
        if self.max_size < 1:
            raise ValueError("A pool's max_size is a positive number of connections.")
        for name in ("acquire_timeout", "idle_timeout", "health_check_bypass"):
            if getattr(self, name) < 0:
                raise ValueError(f"A pool's {name} is zero or a positive number of seconds.")
        for name in ("health_check_timeout", "reset_timeout", "eviction_interval"):
            if not getattr(self, name) > 0:
                raise ValueError(f"A pool's {name} is a positive number of seconds.")


class _Waiter:
    __slots__ = ("capacity", "connection", "error", "event")

    def __init__(self) -> None:
        self.event = threading.Event()
        self.connection: Connection | None = None
        self.capacity = False
        """The waiter may open a connection: one was discarded, so the pool has room."""
        self.error: MnemicError | None = None


def exhausted(address: Address, max_size: int, waited: float) -> PoolExhaustedError:
    where = f"{address.host}:{address.port}/{address.db_name}"
    return PoolExhaustedError(
        f"All {max_size} connections of the pool for {where} stayed leased for {waited:.3g} s.",
        host=address.host,
        port=address.port,
        db_name=address.db_name,
        max_size=max_size,
        waited=waited,
    )


class Lease:
    """A pool's connection leased to one holder until `release` gives it back, which its `with` block does at its end.

    It runs statements as a connection does, and once given back refuses every one, a batch, an empty one included, a
    transaction and a subscription each with `InterfaceError`, and a ping and a reset too, before anything is sent: its
    connection may already be the next holder's. Each refused statement is an operation that failed as `Refused`. A
    transaction it made ends when it is given back, and so does a subscription made on it, since the pool resets the
    session. Its transaction function runs every attempt on its one connection.
    """

    def __init__(self, pool: ConnectionPool, connection: Connection) -> None:
        self._pool = pool
        self._connection = connection
        self._released = False
        self._releasing = threading.RLock()
        connection._hold_for(self)

    @property
    def released(self) -> bool:
        """Whether the lease was given back."""
        return self._released

    @property
    def closed(self) -> bool:
        """Whether the lease can no longer run anything: it was given back, or its connection can no longer send."""
        return self._released or self._connection.closed

    def _leased(self) -> Connection:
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

    def query(
        self,
        statement: Statement,
        parameters: Parameters | None = None,
        *,
        options: RequestOptions | None = None,
        timeout: float | None = None,
        cancel: CancelHandle | None = None,
    ) -> Rows:
        """Run a statement on the leased connection and stream its rows; see `Connection.query`."""
        if self._released:
            raise self._refuse(statement)
        return self._connection._query(statement, parameters, options, timeout, cancel, via=self)

    def execute(
        self,
        statement: Statement,
        parameters: Parameters | None = None,
        *,
        options: RequestOptions | None = None,
        timeout: float | None = None,
        cancel: CancelHandle | None = None,
    ) -> Outcome:
        """Run a statement on the leased connection; see `Connection.execute`."""
        if self._released:
            raise self._refuse(statement)
        return self._connection._execute(statement, parameters, options, timeout, cancel, via=self)

    def subscribe(
        self, statement: Statement, parameters: Parameters | None = None, *, timeout: float | None = None
    ) -> Subscription:
        """Run a `SUBSCRIBE` statement on the leased connection; see `Connection.subscribe`. The subscription ends
        when the lease is given back."""
        if self._released:
            raise self._refuse(statement)
        return self._connection._subscribe(statement, parameters, timeout, via=self)

    def ping(self, timeout: float | None = None) -> float:
        """Prove the leased connection alive; see `Connection.ping`."""
        if self._released:
            raise lease_released()
        return self._connection._ping(timeout, via=self)

    def reset(self, timeout: float | None = None) -> None:
        """Reset the leased connection's session; see `Connection.reset`."""
        if self._released:
            raise lease_released()
        self._connection._reset(timeout, via=self)

    def transaction(self, isolation: Isolation | None = None) -> Transaction:
        """A transaction on the leased connection for a `with` block; see `Connection.transaction`. Giving the lease
        back ends it."""
        if self._released:
            raise self._refuse(begin_statement(isolation))
        transaction = self._connection.transaction(isolation)
        transaction._lease = self
        return transaction

    def run_transaction(
        self,
        work: Callable[[Transaction], T],
        *,
        isolation: Isolation | None = None,
        retry: RetryPolicy | None = DEFAULT_RETRY,
    ) -> T:
        """Run `work` in a retried transaction on the leased connection, every attempt on it; see
        `Connection.run_transaction`."""
        if self._released:
            raise self._refuse(begin_statement(isolation))
        return self._connection._run_transaction(work, isolation, retry or NO_RETRY, 1, [], self)

    def batch(
        self,
        statements: Sequence[BatchStatement],
        *,
        timeout: float | None = None,
        cancel: CancelHandle | None = None,
    ) -> list[Outcome]:
        """Run statements as one pipelined transaction on the leased connection; see `Connection.batch`."""
        if self._released:
            error = lease_released()
            self._connection._refused_batch(statements, error)
            raise error
        return self._connection._batch_on(statements, timeout, cancel, self)

    def release(self) -> None:
        """Give the connection back to the pool; releasing again does nothing more.

        The pool resets the session when it holds state, and closes the connection instead when a request on it still
        awaits its answer or it can serve no more.
        """
        with self._releasing:
            if self._released:
                return
            self._released = True
            # A statement racing the return either reached the connection already, and the pool sees it awaiting its
            # answer, or is refused unsent from here on.
            self._connection._revoke(self)
            # A transaction function the lease runs sends nothing more: the next holder's statements are not its own.
            self._connection._leave_attempt()
            self._pool._release(self._connection)

    def __enter__(self) -> Self:
        return self

    def __exit__(
        self, kind: type[BaseException] | None, value: BaseException | None, traceback: TracebackType | None
    ) -> None:
        self.release()


class ConnectionPool:
    """A pool of connections to one database, as one user, with one set of options, for blocking code.

    Lease a connection with `with pool.connection() as lease:` for as long as a unit of work needs it, or run one
    statement, transaction or batch on a lease with `execute`, `transaction`, `run_transaction` and `batch`.
    Connections are opened as acquires need them, up to `max_size`; an acquire that finds all of them leased waits,
    in the order acquires came, up to `acquire_timeout`.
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
        self._begin()
        follow_forks(self)

    def _begin(self) -> None:
        """Hold nothing yet."""
        self._published = (0, 0, 0)
        self._leased_at: dict[int, float] = {}
        self._lock = threading.Lock()
        self._changed = threading.Condition(self._lock)
        self._idle: collections.deque[tuple[Connection, float]] = collections.deque()
        self._leased: dict[int, Connection] = {}
        self._opening = 0
        self._waiters: collections.deque[_Waiter] = collections.deque()
        self._stop = threading.Event()
        self._evictor: threading.Thread | None = None

    def _forked(self) -> None:
        """In a child process: begin anew, since the connections are the parent's."""
        self._begin()

    # What the pool holds

    @property
    def size(self) -> int:
        """Connections open or opening, leased and idle together."""
        with self._lock:
            return self._size()

    @property
    def idle_count(self) -> int:
        with self._lock:
            return len(self._idle)

    @property
    def leased_count(self) -> int:
        with self._lock:
            return len(self._leased)

    @property
    def waiting(self) -> int:
        """Acquires waiting for a connection."""
        with self._lock:
            return len(self._waiters)

    @property
    def closed(self) -> bool:
        return self._closed

    def _size(self) -> int:
        return len(self._idle) + len(self._leased) + self._opening

    def _publish(self) -> None:
        """Under the lock: bring the connection-count metrics to the pool's state."""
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

    def _leased_now(self, connection: Connection, started: float) -> Connection:
        """An acquire is returning `connection`: start its use time and record the wait."""
        now = time.monotonic()
        with self._lock:
            self._leased_at[id(connection)] = now
            self._publish()
        if self._metrics is not None:
            self._metrics.waited(now - started)
        return connection

    # Leases

    def acquire(self, timeout: float | None = None) -> Lease:
        """Lease a connection, waiting up to `timeout` (by default the pool's `acquire_timeout`) for one, until the
        lease's `release` gives it back."""
        return Lease(self, self._acquire(timeout))

    def _acquire(self, timeout: float | None) -> Connection:
        wait = self.options.acquire_timeout if timeout is None else timeout
        started = time.monotonic()
        deadline = started + wait
        self._start_evictor()
        while True:
            connection: Connection | None = None
            open_new = False
            with self._lock:
                if self._closed:
                    raise InterfaceError("The pool is closed.")
                if not self._waiters and self._idle:
                    connection, _ = self._idle.pop()
                    self._leased[id(connection)] = connection
                elif not self._waiters and self._size() < self.options.max_size:
                    self._opening += 1
                    open_new = True
                else:
                    waiter = _Waiter()
                    self._waiters.append(waiter)
                self._publish()
            if connection is None and not open_new:
                connection, open_new = self._wait(waiter, deadline, started)
            if open_new:
                return self._leased_now(self._open(), started)
            assert connection is not None
            if self._ready(connection):
                return self._leased_now(connection, started)
            self._discard(connection)

    def _wait(self, waiter: _Waiter, deadline: float, started: float) -> tuple[Connection | None, bool]:
        if not waiter.event.wait(max(deadline - time.monotonic(), 0.0)):
            with self._lock:
                if not waiter.event.is_set():
                    self._waiters.remove(waiter)
                    self._publish()
                    if self._metrics is not None:
                        self._metrics.timed_out()
                    raise exhausted(self._connect.address, self.options.max_size, time.monotonic() - started)
        if waiter.error is not None:
            raise waiter.error
        return waiter.connection, waiter.capacity

    def _open(self) -> Connection:
        """Open a connection for a lease the pool counted as opening."""
        options = self._connect
        opening = time.monotonic()
        try:
            connection = Connection._open(options)
        except BaseException:
            with self._lock:
                self._opening -= 1
                self._hand_capacity()
                self._publish()
            raise
        if self._metrics is not None:
            self._metrics.created(time.monotonic() - opening)
        with self._lock:
            self._opening -= 1
            if not self._closed:
                self._leased[id(connection)] = connection
                return connection
            self._hand_capacity()
            self._publish()
        connection.close()
        raise InterfaceError("The pool is closed.")

    def _ready(self, connection: Connection) -> bool:
        """Whether a reused connection may be leased: still open, and alive when probed."""
        connection._poll()
        if not connection._reusable:
            return False
        options = self.options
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

    def _release(self, connection: Connection) -> None:
        """Take a lease's connection back: settled, reset when its session holds state, or closed when it cannot
        serve."""
        with self._lock:
            if self._leased.get(id(connection)) is not connection:
                if self._closed or connection.closed:
                    # Closed under its holder with the pool, or left to a child process by its parent.
                    return
                raise InterfaceError("The connection was not leased from this pool.")
            closed = self._closed
        reusable = not closed and self._prepare(connection)
        with self._lock:
            del self._leased[id(connection)]
            leased_at = self._leased_at.pop(id(connection), None)
            if reusable and not self._closed:
                if self._waiters:
                    waiter = self._waiters.popleft()
                    self._leased[id(connection)] = connection
                    waiter.connection = connection
                    waiter.event.set()
                else:
                    self._idle.append((connection, time.monotonic()))
            else:
                self._hand_capacity()
                reusable = False
            self._publish()
            self._changed.notify_all()
        if self._metrics is not None and leased_at is not None:
            self._metrics.held(time.monotonic() - leased_at)
        if not reusable:
            connection.close()

    def _prepare(self, connection: Connection) -> bool:
        if not connection._reusable:
            return False
        if connection.busy:
            # A request still awaiting its answer: nothing one holder sent may reach the next.
            return False
        if connection.needs_reset:
            try:
                connection.reset(self.options.reset_timeout)
            except (MnemicError, TimeoutError):
                return False
        return connection._reusable

    def _discard(self, connection: Connection) -> None:
        with self._lock:
            self._leased.pop(id(connection), None)
            self._hand_capacity()
            self._publish()
            self._changed.notify_all()
        connection.close()

    def _hand_capacity(self) -> None:
        """Under the lock: the pool has room for one more connection; the first waiter opens it."""
        if self._waiters and not self._closed:
            waiter = self._waiters.popleft()
            self._opening += 1
            waiter.capacity = True
            waiter.event.set()

    @contextlib.contextmanager
    def connection(self, timeout: float | None = None) -> Iterator[Lease]:
        """Lease a connection for the `with` block, and give the lease back when the block ends."""
        with self.acquire(timeout) as lease:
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

    def _acquire_for(self, statement: Statement) -> Lease:
        """Lease a connection for a statement, recording the statement's operation when no connection comes."""
        try:
            return self.acquire()
        except BaseException as error:
            if self._telemetry is not None:
                self._telemetry.failed(statement_text(statement), error)
            raise

    def query(
        self,
        statement: Statement,
        parameters: Parameters | None = None,
        *,
        options: RequestOptions | None = None,
        timeout: float | None = None,
        cancel: CancelHandle | None = None,
    ) -> Rows:
        """Run a statement on a lease held until its rows run out or are closed; see `Connection.query`.

        Read the rows to their end, or close them, as `with` does: rows left unread keep their connection leased.
        """
        lease = self._acquire_for(statement)
        try:
            rows = lease.query(statement, parameters, options=options, timeout=timeout, cancel=cancel)
        except BaseException:
            lease.release()
            raise
        rows._hold(lease.release)
        return rows

    def subscribe(self, statement: Statement, parameters: Parameters | None = None) -> Subscription:
        """Run a `SUBSCRIBE` statement on a lease the subscription keeps until it is closed or ends.

        See `Connection.subscribe`. A subscription's lease is no other caller's while it lives, and its connection
        returns to the pool, through a reset, once the subscription ended.
        """
        mql, bound = self._subscription_statement(statement, parameters)
        lease = self._acquire_for(mql)
        try:
            subscription = lease.subscribe(mql, bound)
        except BaseException:
            lease.release()
            raise
        subscription._hold(lease.release)
        return subscription

    def execute(
        self,
        statement: Statement,
        parameters: Parameters | None = None,
        *,
        options: RequestOptions | None = None,
        timeout: float | None = None,
        cancel: CancelHandle | None = None,
    ) -> Outcome:
        """Run one statement on a lease; see `Connection.execute`."""
        with self._acquire_for(statement) as lease:
            return lease.execute(statement, parameters, options=options, timeout=timeout, cancel=cancel)

    @contextlib.contextmanager
    def transaction(self, isolation: Isolation | None = None) -> Iterator[Transaction]:
        """A transaction on a lease held for the `with` block; see `Connection.transaction`.

        When no lease comes, the transaction's operation is its `BEGIN TRANSACTION`, which it never sent.
        """
        with self._acquire_for(begin_statement(isolation)) as lease, lease.transaction(isolation) as transaction:
            yield transaction

    def run_transaction(
        self,
        work: Callable[[Transaction], T],
        *,
        isolation: Isolation | None = None,
        retry: RetryPolicy | None = DEFAULT_RETRY,
    ) -> T:
        """Run `work` in a retried transaction on a lease; see `Connection.run_transaction`.

        When the lease's connection fails before the transaction's COMMIT was sent, the server rolled the transaction
        back with its session, and the work runs again on a fresh lease, within the policy's attempts. An attempt that
        gets no lease is an operation of its `BEGIN TRANSACTION`, which it never sent.
        """
        policy = retry or NO_RETRY
        attempt = 1
        while True:
            lost: list[int] = []
            try:
                with self._acquire_for(begin_statement(isolation)) as lease:
                    return lease._connection._run_transaction(work, isolation, policy, attempt, lost, lease)
            except Exception:
                if not lost or lost[0] >= policy.attempts:
                    raise
            time.sleep(policy.delay(lost[0]))
            attempt = lost[0] + 1

    def batch(
        self,
        statements: Sequence[BatchStatement],
        *,
        timeout: float | None = None,
        cancel: CancelHandle | None = None,
    ) -> list[Outcome]:
        """Run statements as one pipelined transaction on a lease; see `Connection.batch`.

        An empty batch leases nothing and sends nothing, and returns an empty list.
        """
        if not statements and not isinstance(statements, (str, bytes)):
            if self._telemetry is not None:
                self._telemetry.start_batch([]).end()
            return []
        try:
            lease = self.acquire()
        except BaseException as error:
            if self._telemetry is not None:
                self._telemetry.failed_batch(batch_texts(statements), error)
            raise
        with lease:
            return lease.batch(statements, timeout=timeout, cancel=cancel)

    # Eviction and closing

    def _start_evictor(self) -> None:
        with self._lock:
            if self._evictor is not None or self._closed:
                return
            self._evictor = threading.Thread(
                target=_evict,
                args=(weakref.ref(self), self.options.eviction_interval, self._stop),
                name="mnemic-pool-eviction",
                daemon=True,
            )
            self._evictor.start()

    def _evict(self) -> None:
        with self._lock:
            idle = list(self._idle)
        for connection, _ in idle:
            connection._poll()
        now = time.monotonic()
        limit = self.options.idle_timeout
        with self._lock:
            keep: collections.deque[tuple[Connection, float]] = collections.deque()
            evicted = []
            for connection, since in self._idle:
                if not connection._reusable or (limit > 0 and now - since >= limit):
                    evicted.append(connection)
                    self._hand_capacity()
                else:
                    keep.append((connection, since))
            self._idle = keep
            self._publish()
            if evicted:
                self._changed.notify_all()
        for connection in evicted:
            connection.close()

    def close(self, timeout: float | None = DEFAULT_CLOSE_TIMEOUT) -> None:
        """Close the pool: refuse new acquires, close idle connections, and wait up to `timeout` for leases to return.

        A lease still out when the time is up is closed under its holder.
        """
        with self._lock:
            if self._closed and not self._leased and not self._idle:
                return
            self._closed = True
            self._stop.set()
            idle = [connection for connection, _ in self._idle]
            self._idle.clear()
            while self._waiters:
                waiter = self._waiters.popleft()
                waiter.error = InterfaceError("The pool is closed.")
                waiter.event.set()
            self._publish()
        for connection in idle:
            connection.close()
        with self._lock:
            self._changed.wait_for(lambda: not self._leased, timeout)
            leased = list(self._leased.values())
            self._leased.clear()
            self._publish()
        if self._metrics is not None:
            self._metrics.closed(self.options.max_size)
        for connection in leased:
            connection.close()

    def __enter__(self) -> Self:
        return self

    def __exit__(
        self, kind: type[BaseException] | None, value: BaseException | None, traceback: TracebackType | None
    ) -> None:
        self.close()


def _evict(reference: weakref.ref[ConnectionPool], interval: float, stop: threading.Event) -> None:
    while not stop.wait(interval):
        pool = reference()
        if pool is None:
            return
        try:
            pool._evict()
        finally:
            del pool
