# SPDX-License-Identifier: Apache-2.0
"""The asynchronous connection: an asyncio transport over the same protocol core, which never blocks a thread.

Frames are read as the event loop delivers them and routed to the request each belongs to. When the rows of a result
pile up because nothing reads them, the connection stops reading the socket until they are consumed, so a large
result is streamed rather than buffered whole; it reads on whenever another request awaits its answer.
"""

from __future__ import annotations

import asyncio
import contextlib
import socket
import ssl
import time
import traceback
import uuid
import weakref
from collections import deque
from collections.abc import Awaitable, Callable, Iterable, Mapping, Sequence
from types import TracebackType
from typing import TYPE_CHECKING, Final, Self, TypeVar

from mnemic._client import (
    RESET_UNANSWERED,
    CancelHandle,
    CancelReason,
    Feed,
    Notification,
    Observer,
    Outcome,
    PendingAnswer,
    Session,
    StatementAnswer,
    batch_cancelled,
    cancelled_before_sending,
    collected,
    declared,
    dropped_of,
    first_answer,
    lease_released,
    nothing,
    positioned,
    raise_for,
    row_of,
)
from mnemic._fork import descriptor_of, follow_forks, let_go
from mnemic._groups.again import Began, Ending
from mnemic._groups.settings import DEFAULT_SELECT_TIMEOUT, GroupOptions
from mnemic._options import (
    DEFAULT_CANCEL_GRACE,
    DEFAULT_CANCEL_ROW_BYTES,
    DEFAULT_CONNECT_ANSWER_TIMEOUT,
    DEFAULT_CONNECT_TIMEOUT,
    DEFAULT_HEARTBEAT_INTERVAL,
    DEFAULT_MAX_UNREAD_NOTIFICATIONS,
    OPEN_FAILURES,
    ConnectOptions,
    address_of,
)
from mnemic._secret import Secret
from mnemic._sockets import show_sending, unconfirmed
from mnemic._statement import Parameters, Statement, compile_statement, require_subscribe, statement_text
from mnemic._sync import DEFAULT_RETRY
from mnemic._telemetry import AVAILABLE, Instrumentation, Operation
from mnemic._tls import TlsOptions, build_context, verify_peer
from mnemic._transaction import (
    COMMIT,
    DEFAULT_UNSUBSCRIBE_TIMEOUT,
    NO_RETRY,
    ROLLBACK,
    ROLLED_BACK,
    UNSUBSCRIBE,
    Attempt,
    BatchRun,
    BatchStatement,
    Isolation,
    Rerun,
    RetryPolicy,
    batch_texts,
    begin_statement,
    commit_failure,
    compile_batch,
    note_rollback,
    transaction_not_active,
    went_with_the_session,
)
from mnemic._url import Reads
from mnemic.errors import (
    ConnectionFailedError,
    ConnectionLostError,
    InterfaceError,
    MnemicError,
    RollbackFailedError,
    ServerError,
)
from mnemic.protocol.connect import SessionParameter
from mnemic.protocol.events import Answer, Event
from mnemic.protocol.frames import (
    ConnectOk,
    DeclaredRead,
    MqlOk,
    Pong,
    RequestOptions,
    ResetOk,
    ResultEnd,
    SubscriptionKind,
)
from mnemic.protocol.group import ServerGroup
from mnemic.protocol.rows import Row
from mnemic.protocol.schema import ResultSchema
from mnemic.types import SessionState

if TYPE_CHECKING:
    from mnemic._async_pool import AsyncLease

__all__ = ["AsyncConnection", "AsyncRows", "AsyncSubscription", "AsyncTransaction"]

T = TypeVar("T")

_HIGH_WATER: Final = 4096
"""Buffered events of one answer at which reading pauses, while nothing else awaits an answer."""
_LOW_WATER: Final = 1024
"""Buffered events at which a paused connection reads on."""
_PIECE: Final = 1 << 16
"""How much of a long write a transport is given at once, where it shows nothing of a write until it is gone."""
_CLOSE_GRACE: Final = 2.0


class _StreamProtocol(asyncio.Protocol):
    def __init__(self) -> None:
        self.owner: AsyncConnection | None = None
        self.transport: asyncio.Transport | None = None
        self._early: list[bytes] = []
        self._early_eof = False
        self._early_lost: tuple[Exception | None] | None = None
        self.lost: asyncio.Future[None] = asyncio.get_running_loop().create_future()

    def connection_made(self, transport: asyncio.BaseTransport) -> None:
        assert isinstance(transport, asyncio.Transport)
        self.transport = transport

    def attach(self, owner: AsyncConnection) -> None:
        self.owner = owner
        for data in self._early:
            owner._received(data)
        self._early.clear()
        if self._early_eof:
            owner._ended(None)
        if self._early_lost is not None:
            owner._ended(self._early_lost[0])

    def data_received(self, data: bytes) -> None:
        if self.owner is None:
            self._early.append(data)
        else:
            self.owner._received(data)

    def eof_received(self) -> bool | None:
        if self.owner is None:
            self._early_eof = True
        else:
            self.owner._ended(None)
        return None

    def connection_lost(self, exc: Exception | None) -> None:
        if self.owner is None:
            self._early_lost = (exc,)
        else:
            self.owner._ended(exc)
        if not self.lost.done():
            self.lost.set_result(None)

    def pause_writing(self) -> None:
        if self.owner is not None:
            self.owner._pause_writing()

    def resume_writing(self) -> None:
        if self.owner is not None:
            self.owner._resume_writing()


class AsyncRows:
    """The rows of one statement's answer, streamed as they arrive; iterate it with `async for`.

    `schema` describes the rows' columns. A statement answered without rows gives no rows, a `None` schema and its
    `outcome` at once. `cancel()`, callable from the loop or any thread, cancels the statement, which then ends as its
    answer says; close it, or leave its `async with` block, before the rows run out to cancel the statement and drop
    the rest; cancelling the task that iterates it does the same.
    """

    def __init__(
        self,
        connection: AsyncConnection,
        answer: PendingAnswer,
        first: ResultSchema | MqlOk,
        unregister: Callable[[], None] = nothing,
    ) -> None:
        self._connection = connection
        self._answer = answer
        self._unregister = unregister
        self._count = 0
        self.outcome: Outcome | None = None
        """How the answer ended: set when the rows ran out, or at once for a statement answered without rows."""
        self._finalizer: weakref.finalize[..., AsyncRows] | None = None
        self._finished = False
        self._release: Callable[[], Awaitable[None]] | None = None
        self._again: Callable[[PendingAnswer, BaseException, int], Awaitable[AsyncRows | None]] | None = None
        """Runs the statement once more after a failure, when a pool may, given the number of rows read before it."""
        if isinstance(first, MqlOk):
            self.schema: ResultSchema | None = None
            self.outcome = connection._positioned(answer, Outcome.of_mql_ok(first))
            self._finish()
        else:
            self.schema = first
            self._finalizer = self._collects(connection, answer)

    @property
    def columns(self) -> tuple[str, ...]:
        """The column names, in row order."""
        return () if self.schema is None else self.schema.names

    @property
    def total_count(self) -> int | None:
        """The statement's total row count, when the request asked for it, once the rows ran out."""
        return None if self.outcome is None else self.outcome.total_count

    @property
    def position(self) -> str | None:
        """What the server's data had reached; see `Rows.position`."""
        return None if self.outcome is None else self.outcome.position

    def _collects(self, connection: AsyncConnection, answer: PendingAnswer) -> weakref.finalize[..., AsyncRows]:
        dropped = dropped_of(answer, connection._observer)
        return weakref.finalize(self, _dropped, weakref.ref(connection), answer.request_id, dropped, connection.db_name)

    def _go_on_as(self, other: AsyncRows) -> None:
        """Take the place of the rows of the same statement run once more."""
        if other._finalizer is not None:
            other._finalizer.detach()
            self._finalizer = self._collects(other._connection, other._answer)
        self._connection, self._answer, self._unregister = other._connection, other._answer, other._unregister
        self.schema, self.outcome = other.schema, other.outcome
        self._finished, other._finished = other._finished, True
        self._release, other._release = other._release, None

    def __aiter__(self) -> Self:
        return self

    async def __anext__(self) -> Row:
        while True:
            if self._finished:
                raise StopAsyncIteration
            answer = self._answer
            try:
                item = row_of(answer, await self._connection._next(answer))
                break
            except BaseException as error:
                self._finish(error)
                await self._hand_back()
                rows = None
                if self._again is not None and isinstance(error, MnemicError):
                    rows = await self._again(answer, error, self._count)
                if rows is None:
                    raise
            self._go_on_as(rows)
        if isinstance(item, ResultEnd):
            self.outcome = self._connection._positioned(self._answer, Outcome.of_rows(item, self._count))
            self._finish()
            await self._hand_back()
            raise StopAsyncIteration
        self._count += 1
        return item

    def cancel(self) -> None:
        """Cancel the statement, from the loop or any thread; the iteration then ends as the statement's answer says.

        Rows a completed write's `RETURNING` sent are still its result; the rows of a query end with a
        `CancellationError`. See `Rows.cancel`.
        """
        if not self._finished:
            self._connection._on_loop(self._connection._cancel, self._answer, CancelReason.REQUESTED)

    async def _hold(self, release: Callable[[], Awaitable[None]]) -> None:
        """Await `release` once the rows run out or are closed: a pool's lease, held for as long as they are read."""
        if self._finished:
            await release()
        else:
            self._release = release

    async def _hand_back(self) -> None:
        release, self._release = self._release, None
        if release is not None:
            await release()

    def _finish(self, error: BaseException | None = None) -> None:
        if self._finished:
            return
        self._finished = True
        if self._finalizer is not None:
            self._finalizer.detach()
        self._unregister()
        self._connection._settled(self._answer)
        self._connection._end(self._answer, error)

    async def aclose(self) -> None:
        """Stop reading: cancel the statement if it is still answering and drop the rows still to come."""
        if self._finished:
            return
        self._finish()
        try:
            self._connection._abandon(self._answer)
        finally:
            await self._hand_back()

    async def __aenter__(self) -> Self:
        return self

    async def __aexit__(
        self, kind: type[BaseException] | None, value: BaseException | None, traceback: TracebackType | None
    ) -> None:
        await self.aclose()


class AsyncSubscription:
    """A subscription's notifications, in the order they arrived: `async for` them, or `await get()` the next one.

    See `Subscription`. Close it with `aclose()`, or leave its `async with` block, to `UNSUBSCRIBE`.
    """

    def __init__(self, connection: AsyncConnection, feed: Feed) -> None:
        self._connection = connection
        self._feed = feed
        self._release: Callable[[], Awaitable[None]] | None = None

    @property
    def id(self) -> str:
        """The identifier the server named the subscription by, which `UNSUBSCRIBE` takes."""
        return self._feed.id

    @property
    def kind(self) -> SubscriptionKind:
        """Change, dependency or plugin: what the subscription delivers."""
        return self._feed.kind

    @property
    def ended(self) -> bool:
        """Whether the subscription ended: closed here, or ended by the server or the session."""
        return self._feed.ended

    async def get(self, timeout: float | None = None) -> Notification | None:
        """The next notification, waiting up to `timeout` seconds for it; see `Subscription.get`."""
        if timeout is None:
            event = await self._connection._wait_feed(self._feed)
        else:
            try:
                async with asyncio.timeout(timeout):
                    event = await self._connection._wait_feed(self._feed)
            except TimeoutError:
                raise TimeoutError("No notification arrived in time.") from None
        if event is None:
            await self._hand_back()
            if self._feed.end is not None:
                raise self._feed.end
        return event

    def __aiter__(self) -> Self:
        return self

    async def __anext__(self) -> Notification:
        event = await self.get()
        if event is None:
            raise StopAsyncIteration
        return event

    async def aclose(self, timeout: float | None = DEFAULT_UNSUBSCRIBE_TIMEOUT) -> None:
        """`UNSUBSCRIBE`, unless the subscription already ended; see `Subscription.close`."""
        feed = self._feed
        try:
            if feed.ended or self._connection.closed:
                return
            feed.closing = True
            try:
                await self._connection.execute(UNSUBSCRIBE, {"id": feed.id}, timeout=timeout)
            except ServerError as error:
                if error.code != "UNKNOWN_OBJECT":
                    feed.closing = False
                    raise
            self._connection._session.release_feed(feed)
        finally:
            if feed.ended:
                await self._hand_back()

    def _hold(self, release: Callable[[], Awaitable[None]]) -> None:
        self._release = release

    async def _hand_back(self) -> None:
        release, self._release = self._release, None
        if release is not None:
            await release()

    async def __aenter__(self) -> Self:
        return self

    async def __aexit__(
        self, kind: type[BaseException] | None, value: BaseException | None, traceback: TracebackType | None
    ) -> None:
        await self.aclose()


class AsyncTransaction:
    """A transaction on one connection: `async with connection.transaction() as transaction:`.

    The block begins it; leaving the block commits it, and leaving it by an exception rolls it back and lets the
    exception go on. A cancelled task rolls it back without waiting for the answer, also while its `BEGIN` or `COMMIT`
    is unanswered. A lease's transaction ends when the lease is given back; see `Transaction`.
    """

    def __init__(self, connection: AsyncConnection, isolation: Isolation | None = None) -> None:
        self._connection = connection
        self.isolation = isolation
        self.tx_id: uuid.UUID | None = None
        """The transaction's identity, once begun."""
        self._open = False
        self._commit_unknown = False
        """Whether the COMMIT was written and the connection ended before its answer, so it may have committed."""
        self._lease: AsyncLease | None = None
        """The lease that made the transaction, whose release ends it."""
        self._settles = False
        """Whether a pool asks what became of its COMMIT when nobody says."""

    @property
    def active(self) -> bool:
        """Whether the transaction began and has not ended, the release of the lease that made it included."""
        return self._open and not self._given_back

    @property
    def _given_back(self) -> bool:
        """Whether the lease that made the transaction was given back; see `Transaction._given_back`."""
        return self._lease is not None and self._lease.released

    def _refuse(self, statement: Statement) -> InterfaceError:
        """The refusal of a statement of a lease given back, recorded as an operation that failed."""
        error = lease_released()
        self._connection._refused(statement, error)
        return error

    async def begin(self) -> None:
        if self._open:
            raise InterfaceError("The transaction has begun already.")
        statement = begin_statement(self.isolation)
        if self._given_back:
            raise self._refuse(statement)
        outcome = await self._connection._execute(statement, own=True)
        self.tx_id = outcome.tx_id
        self._open = True

    async def execute(
        self,
        statement: Statement,
        parameters: Parameters | None = None,
        *,
        options: RequestOptions | None = None,
        timeout: float | None = None,
        cancel: CancelHandle | None = None,
    ) -> Outcome:
        """Run a statement of the transaction; see `AsyncConnection.execute` and `Transaction.execute`."""
        self._check(statement)
        own = self._connection._session.within
        return await self._connection._execute(statement, parameters, options, timeout, cancel, own=own)

    async def query(
        self,
        statement: Statement,
        parameters: Parameters | None = None,
        *,
        options: RequestOptions | None = None,
        timeout: float | None = None,
        cancel: CancelHandle | None = None,
    ) -> AsyncRows:
        """Run a statement of the transaction and stream its rows; see `AsyncConnection.query`."""
        self._check(statement)
        own = self._connection._session.within
        return await self._connection._query(statement, parameters, options, timeout, cancel, own=own)

    def _check(self, statement: Statement) -> None:
        """Refuse a statement once the transaction is not active, an operation that failed all the same."""
        if not self._open:
            error = transaction_not_active()
            self._connection._refused(statement, error)
            raise error
        if self._given_back:
            raise self._refuse(statement)

    async def commit(self) -> Outcome:
        """Commit; see `Transaction.commit`."""
        if not self._open:
            error = transaction_not_active()
            self._connection._refused(COMMIT, error)
            raise error
        self._open = False
        if self._given_back:
            raise self._refuse(COMMIT)
        connection = self._connection
        held = connection._session.transaction
        try:
            answer, unregister = await connection._send(
                COMMIT, None, None, None, None, own=True, commits=held, settles=self._settles
            )
        except BaseException as error:
            # An exception refused it unwritten, as every statement on a connection that had ended, by the end it
            # reports; a cancelled task stops waiting to write a COMMIT the core has queued already.
            self._commit_unknown = not isinstance(error, Exception)
            raise
        try:
            return await connection._finish(answer, unregister)
        except ServerError as answered:
            failed = commit_failure(answered, held)
            # An Error answered the COMMIT, or a SessionTerminated notice failed it before the session started it:
            # either way nothing committed, and a refused COMMIT already ended the transaction. One of unknown outcome
            # because its answer never came has no connection left to roll back on.
            # What the session holds then may be what another caller began behind the COMMIT.
            if not connection._session.passed_on(held):
                rollback_error = await connection._end_transaction(by_hand=True)
                if rollback_error is not None:
                    raise RollbackFailedError(failed, rollback_error) from None
            if failed is not answered:
                raise failed from None
            raise
        except BaseException:
            # Written, and the connection ended, or the task stopped waiting, before its answer: it may have committed.
            # Kept from being written by the connection's end, it never ran.
            self._commit_unknown = not answer.unsent
            raise

    async def rollback(self) -> None:
        """Roll back everything the transaction did; of a lease given back, whose pool rolled it back, send nothing."""
        if not self._open:
            return
        self._open = False
        if not self._given_back:
            await self._connection._execute(ROLLBACK, own=True)

    async def _abandon(self, error: BaseException) -> Exception | None:
        """End the transaction after `error`; see `Transaction._abandon`. A cancelled task's rollback is sent behind
        what the transaction sent, without waiting for its answer, so no failure of it is returned."""
        self._open = False
        if self._given_back:
            return None
        if isinstance(error, Exception):
            return await self._connection._end_transaction(by_hand=True)
        self._connection._roll_back_behind()
        return None

    async def __aenter__(self) -> Self:
        await self.begin()
        return self

    async def __aexit__(
        self, kind: type[BaseException] | None, value: BaseException | None, traceback: TracebackType | None
    ) -> None:
        """Commit, or roll back; see `Transaction.__exit__`. A cancelled task's rollback goes unanswered, so it raises
        nothing of its own."""
        if not self._open:
            return
        if value is None:
            await self.commit()
            return
        rollback_error = await self._abandon(value)
        if rollback_error is not None and isinstance(value, Exception):
            raise RollbackFailedError(value, rollback_error) from None


class AsyncConnection:
    """One session on one connection to a Mnemic server, for asyncio.

    Open one with `await AsyncConnection.connect(url)`, and close it, or leave its `async with` block, when the work
    is done. Statements run one after another, in the order they were sent, also when several tasks send them.
    """

    def __init__(self, protocol: _StreamProtocol, transport: asyncio.Transport, options: ConnectOptions) -> None:
        address = options.address
        heartbeat_interval = options.heartbeat_interval
        self._loop = asyncio.get_running_loop()
        self._protocol = protocol
        self._transport = transport
        self._address = address
        self._session_parameters = tuple(options.session_parameters)
        self._session = Session(
            self._notify,
            unread_limit=options.max_unread_notifications,
            cancel_row_bytes=options.cancel_row_bytes,
            on_statement_answered=options.on_statement_answered,
            report_unknown_commit_outcomes=options.report_unknown_commit_outcomes,
        )
        self._grace = options.cancel_grace
        self._telemetry = Instrumentation(address, options.trace_query_text) if AVAILABLE else None
        self._attempt: Attempt | None = None
        """The attempt of a retried transaction running on the connection."""
        self._features = options.features
        self._observer: Observer[AsyncConnection] | None = None
        self._latest: PendingAnswer | None = None
        """The statement sent last, a `ROLLBACK` of the client's own left out, or the one a batch failed at."""
        self._declares: DeclaredRead | None = None
        """What each statement sent on its own says of its data, on a connection opened to read only."""
        self._wire = transport
        """The TCP transport, which lies below that of TLS."""
        self._written = 0
        self._reads_since = 0.0
        """When reading last went on after a pause, on the monotonic clock: nothing is seen to arrive during one."""
        self._closed = False
        self._transport_closed = False
        self._paused_for: PendingAnswer | Feed | None = None
        self._write_ready: asyncio.Future[None] | None = None
        self._held_back: bytearray | None = None
        """What the transport is yet to be given, where it is given a long write in pieces."""
        self._last_send = time.monotonic()
        self._interval = heartbeat_interval
        self._heartbeat: asyncio.Task[None] | None = None
        follow_forks(self)

    @classmethod
    async def connect(
        cls,
        url: str,
        *,
        user: str | None = None,
        password: str | None = None,
        tls: TlsOptions | None = None,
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
        addresses: Sequence[str] | None = None,
        reads: Reads | None = None,
        staleness: float | None = None,
        direct: bool | None = None,
        group: uuid.UUID | str | None = None,
        select_timeout: float = DEFAULT_SELECT_TIMEOUT,
    ) -> AsyncConnection:
        """Open a connection and its session from a `tcps://` or `tcp://` URL.

        The arguments are those of `mnemic.connect`: `connect_timeout` bounds the TCP connection, resolving the host
        and trying its addresses in all, `tls.handshake_timeout` the TLS handshake and `connect_answer_timeout` the
        server's answer to the Connect.
        """
        target = Secret(url), user, None if password is None else Secret(password)
        # The traceback of a failure shows the variables of this frame.
        del url, password
        from mnemic._async_servers import connect_one  # noqa: PLC0415 - it builds on this module

        return await connect_one(
            cls,
            ConnectOptions(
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
                GroupOptions(addresses, reads, staleness, direct, group, select_timeout=select_timeout),
            ),
        )

    @classmethod
    async def _open(cls, options: ConnectOptions, until: float | None = None) -> AsyncConnection:
        """Open a connection, whose `Connect` has to be written by `until` on the loop's clock when that is given."""
        address = options.address
        tls = options.tls_options
        context = build_context(tls) if address.tls else None
        loop = asyncio.get_running_loop()
        where = f"{address.host}:{address.port}"
        try:
            async with asyncio.timeout_at(_sooner(loop, options.connect_timeout, until)):
                # The addresses race as RFC 8305 has it, as the blocking client races them.
                transport, protocol = await _raced(loop, address.host, address.port)
        except TimeoutError as error:
            raise ConnectionFailedError(f"Connecting to {where} timed out.") from error
        except OPEN_FAILURES as error:
            raise ConnectionFailedError(f"Could not connect to {where}: {error}") from error
        assert isinstance(transport, asyncio.Transport)
        connection: AsyncConnection | None = None
        wire = transport
        try:
            raw = transport.get_extra_info("socket")
            if raw is not None:
                with contextlib.suppress(OSError):
                    raw.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                    raw.setsockopt(socket.SOL_SOCKET, socket.SO_KEEPALIVE, 1)
            if context is not None:
                transport = await _start_tls(loop, transport, protocol, context, tls, address.host, where, until)
                verify_peer(transport.get_extra_info("ssl_object").getpeercert(binary_form=True), tls)
            assert isinstance(transport, asyncio.Transport)
            connection = cls(protocol, transport, options)
            connection._wire = wire
            protocol.attach(connection)
            try:
                async with asyncio.timeout(options.connect_answer_timeout):
                    await connection._authenticate()
            except TimeoutError as error:
                raise ConnectionFailedError("The server did not answer the Connect in time.") from error
        except BaseException:
            if connection is not None:
                await connection.close()
            else:
                transport.abort()
            raise
        interval = options.heartbeat_interval
        if interval is not None and interval > 0:
            connection._heartbeat = loop.create_task(_heartbeat(weakref.ref(connection), interval))
        return connection

    # What the connection is

    @property
    def server_version(self) -> str | None:
        """The server's release, as its Connect-Ok reported it; for diagnostics only."""
        return self._session.protocol.server_version

    @property
    def db_name(self) -> str:
        """The database the session is bound to; empty on a server-level connection."""
        return self._address.db_name

    @property
    def schema_level(self) -> int:
        """The bound database's schema level, as the server last reported it."""
        return self._session.protocol.schema_level

    @property
    def session_state(self) -> SessionState:
        """What the session holds, as the last answer reported it."""
        return self._session.protocol.session_state

    @property
    def needs_reset(self) -> bool:
        """Whether an answer since the last Connect or reset reported session state another caller must not inherit."""
        return self._session.protocol.session_dirty

    @property
    def busy(self) -> bool:
        """Whether a request still awaits its answer."""
        return self._session.busy

    @property
    def closed(self) -> bool:
        """Whether the connection can no longer send statements."""
        return self._closed or not self._session.usable

    # Statements

    async def query(
        self,
        statement: Statement,
        parameters: Parameters | None = None,
        *,
        options: RequestOptions | None = None,
        timeout: float | None = None,
        cancel: CancelHandle | None = None,
    ) -> AsyncRows:
        """Run a statement and stream its rows; see `Connection.query`.

        `timeout` bounds the whole answer, the rows included, and `cancel` cancels it from another task or thread;
        either ends the rows as the statement's answer says. Cancelling the awaiting task cancels the statement too.
        """
        return await self._query(statement, parameters, options, timeout, cancel)

    async def _query(
        self,
        statement: Statement,
        parameters: Parameters | None,
        options: RequestOptions | None,
        timeout: float | None,
        cancel: CancelHandle | None,
        *,
        own: bool = False,
    ) -> AsyncRows:
        answer, unregister = await self._send(statement, parameters, options, timeout, cancel, own=own)
        try:
            first = first_answer(answer, await self._next(answer))
        except BaseException as error:
            self._give_up(answer, unregister, error)
            self._end(answer, error)
            raise
        return AsyncRows(self, answer, first, unregister)

    async def execute(
        self,
        statement: Statement,
        parameters: Parameters | None = None,
        *,
        options: RequestOptions | None = None,
        timeout: float | None = None,
        cancel: CancelHandle | None = None,
    ) -> Outcome:
        """Run a statement and return how it ended; see `Connection.execute`.

        Past its `timeout`, or once `cancel` is cancelled, from another task or thread, the statement is cancelled,
        and a write whose answer shows it completed returns its outcome. Cancelling the awaiting task sends the cancel
        and propagates at once; the answer is then read and dropped, so what the statement did is lost. Nothing it
        began stays open in the session: a transaction or a migration is rolled back, and a `JOIN TRANSACTION` closes
        the connection, since no `ROLLBACK` ends what it joined.
        """
        return await self._execute(statement, parameters, options, timeout, cancel)

    def _refused(self, statement: Statement, error: BaseException) -> None:
        """Record a statement the client refused before it reached the connection, when it is instrumented."""
        if self._telemetry is not None:
            self._telemetry.failed(statement_text(statement), error)

    def _refused_batch(self, statements: Sequence[BatchStatement], error: BaseException) -> None:
        """Record a batch the client refused before it reached the connection, an empty one included."""
        if self._telemetry is not None:
            self._telemetry.failed_batch(batch_texts(statements), error)

    async def _execute(
        self,
        statement: Statement,
        parameters: Parameters | None = None,
        options: RequestOptions | None = None,
        timeout: float | None = None,
        cancel: CancelHandle | None = None,
        instrument: bool = True,
        *,
        own: bool = False,
        commits: uuid.UUID | None = None,
    ) -> Outcome:
        answer, unregister = await self._send(
            statement, parameters, options, timeout, cancel, instrument, own=own, commits=commits
        )
        return await self._finish(answer, unregister)

    def _asked(self, options: RequestOptions | None) -> RequestOptions | None:
        """The options of a statement, declared a read on a connection opened to read only, outside a transaction."""
        return declared(options, self._declares, self.session_state)

    def _positioned(self, answer: PendingAnswer, outcome: Outcome) -> Outcome:
        """The outcome with the position its answer told, as text."""
        return positioned(answer, outcome, self.db_name, self._observer, self._group_report)

    async def _finish(self, answer: PendingAnswer, unregister: Callable[[], None]) -> Outcome:
        """Read the answer of a statement `_send` sent to its end, and return how it ended."""
        try:
            outcome = await self._outcome(answer)
        except BaseException as error:
            self._give_up(answer, unregister, error)
            self._end(answer, error)
            raise
        unregister()
        self._settled(answer)
        self._end(answer, None)
        return self._positioned(answer, outcome)

    def _end(self, answer: PendingAnswer, error: BaseException | None) -> None:
        """End a statement's operation, when it is instrumented, and tell a retried transaction how its reading ended.

        A statement the connection's end kept from being written was never sent: it failed on the client's side, as
        one refused on a connection already closed does, and aborted nothing (`Attempt.ended`).
        """
        attempt = self._attempt
        if attempt is not None:
            attempt.ended(answer, error)
        if self._observer is not None and not answer.unsent:
            self._observer.answered(self, answer)
        operation = answer.operation
        if operation is not None:
            answer.operation = None
            assert isinstance(operation, Operation)
            operation.end(error, sent=not answer.unsent)

    async def subscribe(
        self,
        statement: Statement,
        parameters: Parameters | None = None,
        *,
        timeout: float | None = None,
    ) -> AsyncSubscription:
        """Run a `SUBSCRIBE` statement and deliver its notifications; see `Connection.subscribe`. The subscription of a
        cancelled task ends once its answer names it."""
        answer, _ = await self._send(statement, parameters, None, timeout, None, subscribe=True)
        try:
            outcome = await self._outcome(answer)
        except BaseException as error:
            self._give_up(answer, nothing, error)
            self._end(answer, error)
            raise
        self._settled(answer)
        self._end(answer, None)
        feed = None if outcome.subscription_id is None else self._session.feeds.get(outcome.subscription_id)
        if feed is None:
            raise InterfaceError("The statement subscribed to nothing: subscribe() runs a SUBSCRIBE statement.")
        return AsyncSubscription(self, feed)

    async def ping(self, timeout: float | None = None) -> float:
        """Prove the connection alive: send a Ping, await its Pong, and return the round trip in seconds.

        A Pong that does not arrive within `timeout` seconds raises `TimeoutError`; a ping given up on, by its timeout
        or a cancelled task, leaves the connection as it was.
        """
        self._session.check_open()
        waiter = PendingAnswer(0)
        payload = self._session.ping()
        self._session.wait_for_pong(payload, waiter)
        started = time.monotonic()
        self._flush()
        try:
            async with asyncio.timeout(timeout):
                event = await self._wait(waiter)
        except TimeoutError:
            raise TimeoutError("The server did not answer the Ping in time.") from None
        finally:
            self._session.forget_pong(payload)
        if not isinstance(event, Pong) or event.echo != payload:
            raise self._session.failure()
        return time.monotonic() - started

    async def reset(self, timeout: float | None = None) -> None:
        """Return the session to the state a Connect leaves, without signing in again; see `Connection.reset`.

        A reset cannot be cancelled: one not answered within `timeout` closes the connection for that deadline and
        raises `TimeoutError`, and one its task gives up on, cancelled or inside an `asyncio.timeout`, which the
        client cannot tell from any other cancellation, closes it as the application's own close.
        """
        self._session.check_open()
        answer = self._session.reset_session()
        self._flush()
        try:
            async with asyncio.timeout(timeout):
                event = await self._wait(answer)
        except TimeoutError:
            self._abort(TimeoutError(RESET_UNANSWERED))
            raise TimeoutError(RESET_UNANSWERED) from None
        except BaseException:
            self._abort()
            raise
        if not isinstance(event, ResetOk):
            raise_for(event)

    # Transactions and batches

    def transaction(self, isolation: Isolation | None = None) -> AsyncTransaction:
        """A transaction for an `async with` block, which begins it, commits it, or rolls it back on an exception."""
        return AsyncTransaction(self, isolation)

    async def run_transaction(
        self,
        work: Callable[[AsyncTransaction], Awaitable[T]],
        *,
        isolation: Isolation | None = None,
        retry: RetryPolicy | None = DEFAULT_RETRY,
    ) -> T:
        """Run `work` in a transaction and commit it, running it all again when it fails in a way `retry` retries.

        See `Connection.run_transaction`; a cancelled task rolls back the attempt without waiting and stops.
        """
        return await self._run_transaction(work, isolation, retry or NO_RETRY, 1, [])

    async def _run_transaction(
        self,
        work: Callable[[AsyncTransaction], Awaitable[T]],
        isolation: Isolation | None,
        policy: RetryPolicy,
        attempt: int,
        lost: list[int],
        lease: AsyncLease | None = None,
        ending: Ending | None = None,
    ) -> T:
        """`run_transaction` from attempt `attempt`; see `Connection._run_transaction`."""
        while True:
            transaction = AsyncTransaction(self, isolation)
            transaction._lease = lease
            record = self._attempt = Attempt()
            if ending is not None:
                ending.began = Began()
                transaction._settles = True
            try:
                await transaction.begin()
                record.working = True
                try:
                    result = await work(transaction)
                except Exception:
                    record.working = False
                    await self._settle(record)
                    raise
                finally:
                    record.working = False
                await self._settle(record)
                if ending is not None:
                    ending.result, ending.tx_id = result, transaction.tx_id
                if record.ended_by_work:
                    # See `Connection._run_transaction`: the function ended the transaction itself.
                    transaction._open = False
                    return result
                if record.inside is not None:
                    # See `Connection._run_transaction`: a statement that failed fails the attempt, caught or unread.
                    raise record.inside
                if transaction._open:
                    # Refused when the work gave the lease back: the pool's reset rolled the transaction back.
                    await transaction.commit()
            except BaseException as error:
                if transaction._open:
                    await transaction._abandon(error)
                self._leave_attempt(record)
                if not isinstance(error, Exception):
                    if ending is not None:
                        ending.stopped(self._latest, error)
                    raise
                if record.rollback_error is not None:
                    reported = record.report(error)
                    if reported is error:
                        raise
                    raise reported from None
                if lease is not None and lease.released:
                    # See `Connection._run_transaction`: a lease given back has no connection to run an attempt on.
                    raise
                # See `Connection._run_transaction`: nothing committed unless a written COMMIT went unanswered.
                rerun = record.follows(policy, error, ended=self.closed, commit_unknown=transaction._commit_unknown)
                if ending is not None:
                    ending.of(rerun, self._latest, error, record.inside)
                    raise
                if rerun is Rerun.NEW_CONNECTION:
                    lost.append(attempt)
                if rerun is not Rerun.SAME_CONNECTION or attempt >= policy.attempts:
                    raise
                await asyncio.sleep(policy.delay(attempt))
                attempt += 1
                continue
            finally:
                self._leave_attempt(record)
            return result

    def _leave_attempt(self, record: Attempt | None = None) -> None:
        """Detach the connection from the attempt of a retried transaction running on it; see
        `Connection._leave_attempt`."""
        if record is None or self._attempt is record:
            self._attempt = None

    async def batch(
        self,
        statements: Sequence[BatchStatement],
        *,
        timeout: float | None = None,
        cancel: CancelHandle | None = None,
    ) -> list[Outcome]:
        """Run statements as one transaction, pipelined: all commit, or none does; see `Connection.batch`.

        Past `timeout`, or once `cancel` is cancelled, from another task or thread, it stops and raises the
        cancellation. Cancelling the awaiting task stops the batch the same way, without waiting for the rollback's
        answer, and raises `CancelledError`, though a `COMMIT` among the statements may have succeeded, or a `COMMIT`
        may be unanswered, whose outcome is unknown then.
        """
        return await self._batch_on(statements, timeout, cancel, None)

    async def _batch_on(
        self,
        statements: Sequence[BatchStatement],
        timeout: float | None,
        cancel: CancelHandle | None,
        lease: AsyncLease | None,
    ) -> list[Outcome]:
        """`batch`, on the connection of `lease` when one is given; see `Connection._batch_on`."""
        if timeout is not None and not timeout > 0:
            raise ValueError("A timeout is a positive number of seconds.")
        try:
            compiled = compile_batch(statements)
            if cancel is not None and cancel.cancelled:
                raise cancelled_before_sending()
        except BaseException as error:
            self._refused_batch(statements, error)
            raise
        deadline = None if timeout is None else self._loop.time() + timeout

        def remaining() -> float | None:
            return None if deadline is None else max(deadline - self._loop.time(), 0.001)

        operation = None if self._telemetry is None else self._telemetry.start_batch([mql for mql, _ in compiled])
        if not compiled:
            if operation is not None:
                operation.end()
            return []
        try:
            outcomes = await self._batch(compiled, remaining, deadline, cancel, lease)
        except BaseException as error:
            if operation is not None:
                operation.end(error)
            raise
        if operation is not None:
            operation.end()
        return outcomes

    async def _batch(
        self,
        compiled: list[tuple[str, Mapping[str, object] | None]],
        remaining: Callable[[], float | None],
        deadline: float | None,
        cancel: CancelHandle | None,
        lease: AsyncLease | None,
    ) -> list[Outcome]:
        def given_back() -> bool:
            return lease is not None and lease.released

        run = BatchRun([mql for mql, _ in compiled])
        if lease is not None:
            lease._commits_itself = run.commits_itself
        if given_back():
            raise lease_released()
        begun = await self._execute(
            begin_statement(None), timeout=remaining(), cancel=cancel, instrument=False, own=True
        )
        run.begun = begun.tx_id
        if lease is not None:
            lease._begun = True
        unregister = nothing
        try:
            while True:
                piece = run.next(self.session_state)
                if not piece and run.over(self.session_state):
                    unregister()
                    return run.outcomes
                if run.answers:
                    if cancel is not None and cancel.cancelled:
                        raise batch_cancelled(run.nothing_saved())
                    if run.parted and deadline is not None and self._loop.time() >= deadline:
                        raise batch_cancelled(run.nothing_saved(), timeout=True)
                if given_back():
                    raise lease_released()
                if not piece:
                    break
                self._session.check_open()
                for index in piece:
                    answer = self._session.execute(*compiled[index], None, own=True)
                    answer.own = not run.commits_itself
                    answer.sent_at = time.monotonic() * 1000
                    answer.deadline = deadline
                    run.answers.append(answer)
                    self._latest = answer
                self._flush()
                if cancel is not None:
                    unregister()
                    unregister = cancel.register(lambda: self._on_loop(self._cancel_all, run.answers))
                await self._batch_answers(run)
        except MnemicError as error:
            unregister()
            # A lease given back meanwhile ended the transaction: the pool's reset rolled it back.
            if not given_back() and run.owns(self._session.transaction):
                await self._end_transaction(instrument=False, migration=True)
            failure = run.failure(error)
            raise failure from failure.__cause__
        except BaseException:
            unregister()
            if not given_back():
                self._abort_batch(run)
            raise
        unregister()
        run.held = self._session.transaction
        try:
            answer, unregister = await self._send(
                COMMIT, None, None, remaining(), None, False, own=True, commits=run.held
            )
            run.answers.append(answer)
            await self._finish(answer, unregister)
        except MnemicError as error:
            failure = run.failure(error)
            if not given_back() and run.owns(self._session.transaction):
                note_rollback(failure, await self._end_transaction(instrument=False, migration=True))
            raise failure from failure.__cause__
        return run.outcomes

    async def _batch_answers(self, run: BatchRun) -> None:
        """Read the answers of the statements sent last, up to the first failure, which cancels the ones behind it."""
        sent = len(run.outcomes)
        for index, answer in enumerate(run.answers[sent:], sent):
            try:
                outcome = await self._outcome(answer)
            except MnemicError:
                # What the client cancels behind it decides nothing.
                self._latest = answer
                self._statement_ended(answer)
                await self._stop(run.answers[index + 1 :])
                raise
            run.succeeded(outcome)
            self._statement_ended(answer)

    def _statement_ended(self, answer: PendingAnswer) -> None:
        """A statement of a batch ended, or its caller stopped waiting: a pool hears of one that may have committed by
        itself, whose position no answer to the batch's last `COMMIT` tells when the batch fails."""
        self._settled(answer)
        if self._observer is not None and not answer.own and not answer.unsent:
            self._observer.answered(self, answer)

    async def _stop(self, answers: list[PendingAnswer]) -> None:
        """Cancel the statements still unanswered and read each answer to its terminal frame."""
        self._cancel_all(answers)
        for answer in answers:
            with contextlib.suppress(MnemicError):
                await self._outcome(answer)
            self._statement_ended(answer)

    def _cancel_all(self, answers: list[PendingAnswer]) -> None:
        """Cancel every statement of a batch still unanswered, in one write."""
        for answer in answers:
            if self._session.cancel(answer, CancelReason.REQUESTED):
                self._arm_grace(answer)
        self._flush()

    def _abort_batch(self, run: BatchRun) -> None:
        """A batch interrupted by a cancelled task: cancel the rest and roll back what it may have open behind them,
        without waiting."""
        for answer in run.answers:
            if self._session.abandon(answer):
                self._arm_grace(answer)
        boundary = run.boundary
        if (boundary is not None and not boundary.done) or run.owns(self._session.transaction):
            self._roll_back_behind(boundary)
        for answer in run.answers:
            self._statement_ended(answer)

    def _roll_back_behind(self, given_up: PendingAnswer | None = None) -> None:
        """Send a ROLLBACK behind what is pending, whose answer is read and dropped. None ends a transaction the
        session joined, which only its creator ends, so a session that may hold one closes. So does the connection when
        the ROLLBACK behind a BEGIN or a COMMIT `given_up` could end another task's transaction."""
        if self._session.joins:
            self._abort()
        elif given_up is not None and not self._session.left_alone(given_up):
            self._dispatch(self._session.end_for_others())
        elif self._session.usable:
            self._session.discard(self._session.execute(ROLLBACK, None, None, own=True))
            self._flush()

    def _unsubscribe_behind(self, answer: PendingAnswer) -> None:
        """End the subscription a statement nobody waits for any more made, once its answer names it."""
        made = answer.terminal
        if isinstance(made, MqlOk) and made.subscription_id is not None and self._session.usable:
            feed = self._session.feeds.get(made.subscription_id)
            if feed is not None:
                feed.closing = True
            self._session.discard(self._session.execute(UNSUBSCRIBE, {"id": made.subscription_id}, None))
            self._flush()

    async def _end_transaction(
        self, *, instrument: bool = True, by_hand: bool = False, migration: bool = False
    ) -> Exception | None:
        """After a failure, roll back the transaction the session still holds, and return the failure of a ROLLBACK
        that was written and failed, or `None`; see `Connection._end_transaction`."""
        if self.closed or not self.session_state & (ROLLED_BACK if migration else SessionState.TRANSACTION):
            return None
        try:
            answer, unregister = await self._send(ROLLBACK, None, None, None, None, instrument, own=True)
        except MnemicError:
            # Refused unwritten: the connection ended first, which rolled the transaction back, or it cannot send the
            # ROLLBACK, and closing it does.
            await self.close()
            return None
        try:
            await self._finish(answer, unregister)
        except (MnemicError, TimeoutError) as rollback_error:
            if answer.unsent:
                # The connection ended before the ROLLBACK was written: no ROLLBACK failed.
                await self.close()
                return None
            attempt = self._attempt
            await self.close()
            if went_with_the_session(rollback_error):
                return rollback_error if by_hand and attempt is None else None
            if attempt is not None:
                attempt.rollback_error = rollback_error
            return rollback_error
        return None

    async def close(self) -> None:
        """Close the connection; every request still awaiting its answer fails."""
        if self._closed:
            return
        self._abort()
        await self._gone()

    async def _gone(self) -> None:
        """Wait a while for the socket of a connection that closed."""
        try:
            async with asyncio.timeout(_CLOSE_GRACE):
                await asyncio.shield(self._protocol.lost)
        except TimeoutError:
            self._transport.abort()

    async def __aenter__(self) -> Self:
        return self

    async def __aexit__(
        self, kind: type[BaseException] | None, value: BaseException | None, traceback: TracebackType | None
    ) -> None:
        await self.close()

    # Internals

    def _abort(self, bound: TimeoutError | None = None) -> None:
        """Close at once: fail what is pending and end the stream, without awaiting the transport; for the `bound` of
        the client's that passed, or as the application's own close."""
        if self._closed:
            return
        self._closed = True
        if self._heartbeat is not None:
            self._heartbeat.cancel()
        self._dispatch(self._session.protocol.close(bound))
        self._close_transport()

    def _forked(self) -> None:
        """In a child process, where the loop does not run: let go of the socket and refuse every call."""
        self._transport_closed = self._closed = True
        self._heartbeat = None
        self._session = Session.inherited()
        raw = self._transport.get_extra_info("socket")
        if raw is not None:
            let_go(descriptor_of(raw))

    async def _authenticate(self) -> None:
        address = self._address
        answer = self._session.connect(
            address.db_name, address.user or "", address.password, self._session_parameters, self._features
        )
        self._flush()
        event = await self._wait(answer)
        if not isinstance(event, ConnectOk):
            raise_for(event)

    async def _send(
        self,
        statement: Statement,
        parameters: Parameters | None,
        options: RequestOptions | None,
        timeout: float | None,
        cancel: CancelHandle | None,
        instrument: bool = True,
        *,
        subscribe: bool = False,
        own: bool = False,
        commits: uuid.UUID | None = None,
        settles: bool = False,
    ) -> tuple[PendingAnswer, Callable[[], None]]:
        """Queue a statement and write it, returning its answer and the function that unregisters it from `cancel`,
        which runs once the answer settled; a statement given a handle already cancelled is never queued."""
        if timeout is not None and not timeout > 0:
            raise ValueError("A timeout is a positive number of seconds.")
        mql: str | None = None
        abandoned: list[PendingAnswer] = []
        if statement is not ROLLBACK:
            # What fails before it is sent has no answer.
            self._latest = None
        if not own and not subscribe:
            options = self._asked(options)
        try:
            mql, bound = compile_statement(statement, parameters)
            if subscribe:
                require_subscribe(mql)
            if cancel is not None and cancel.cancelled:
                raise cancelled_before_sending()
            self._session.check_open()
            abandoned = self._session.release_abandoned()
            if subscribe:
                answer = self._session.subscribe(mql, bound, options)
            else:
                answer = self._session.execute(mql, bound, options, own=own, commits=commits)
            answer.sent_at = time.monotonic() * 1000
            answer.settled_later = settles
            if not (own and statement is ROLLBACK):
                self._latest = answer
            attempt = self._attempt
            if attempt is not None:
                attempt.sent(answer)
        except BaseException as error:
            if instrument and self._telemetry is not None:
                self._telemetry.failed(mql, error)
            raise
        finally:
            for earlier in abandoned:
                self._arm_grace(earlier)
        if timeout is not None:
            answer.deadline = self._loop.time() + timeout
        if instrument and self._telemetry is not None:
            answer.operation = self._telemetry.start(mql)
        self._flush()
        unregister = (
            nothing
            if cancel is None
            else cancel.register(lambda: self._on_loop(self._cancel, answer, CancelReason.REQUESTED))
        )
        if self._write_ready is not None:
            try:
                await asyncio.shield(self._write_ready)
            except BaseException as error:
                self._give_up(answer, unregister, error)
                raise
        return answer, unregister

    async def _outcome(self, answer: PendingAnswer) -> Outcome:
        first = first_answer(answer, await self._next(answer))
        if isinstance(first, MqlOk):
            return Outcome.of_mql_ok(first)
        count = 0
        while True:
            item = row_of(answer, await self._next(answer))
            if isinstance(item, ResultEnd):
                return Outcome.of_rows(item, count)
            count += 1

    async def _next(self, answer: PendingAnswer) -> Answer | Pong:
        """The next event of a statement's answer, cancelling the statement once its timeout passes."""
        while True:
            if answer.reason is None and answer.deadline is not None and not answer.events:
                try:
                    async with asyncio.timeout_at(answer.deadline):
                        return await self._wait(answer)
                except TimeoutError:
                    self._cancel(answer, CancelReason.TIMEOUT)
                    continue
            return await self._wait(answer)

    def _give_up(self, answer: PendingAnswer, unregister: Callable[[], None], error: BaseException) -> None:
        """A caller stopped reading an answer, by an exception or a cancelled task: cancel it and drop the rest. What
        the statement of a cancelled task leaves the session holding, although it was cancelled, ends with it, since
        nobody was told of it."""
        unregister()
        if not answer.done:
            self._abandon(answer)
        if not isinstance(error, Exception):
            if self._session.left_open(answer):
                self._roll_back_behind(answer)
            self._unsubscribe_behind(answer)
        self._settled(answer)

    def _cancel(self, answer: PendingAnswer, reason: CancelReason) -> None:
        if self._session.cancel(answer, reason):
            self._arm_grace(answer)
            self._flush()

    def _on_loop(self, function: Callable[..., None], *arguments: object) -> None:
        """Run `function` on the connection's loop: at once when called on it, as another task's cancel is, and on its
        next turn when called from another thread, as a cancel handle or the rows' `cancel()` may be; a loop that
        closed has nothing left to cancel."""
        try:
            running: asyncio.AbstractEventLoop | None = asyncio.get_running_loop()
        except RuntimeError:
            running = None
        if running is self._loop:
            function(*arguments)
            return
        with contextlib.suppress(RuntimeError):
            self._loop.call_soon_threadsafe(function, *arguments)

    def _abandon(self, answer: PendingAnswer) -> None:
        if self._session.abandon(answer):
            self._arm_grace(answer)
        if self._paused_for is answer:
            self._resume_reading()
        self._flush()

    def _arm_grace(self, answer: PendingAnswer) -> None:
        answer.timer = self._loop.call_later(self._grace, self._grace_expired, answer)

    def _settled(self, answer: PendingAnswer) -> None:
        timer = answer.timer
        if answer.done and isinstance(timer, asyncio.TimerHandle):
            timer.cancel()
            answer.timer = None

    def _grace_expired(self, answer: PendingAnswer) -> None:
        events = self._session.grace_expired(answer)
        if events:
            self._dispatch(events)

    async def _wait(self, answer: PendingAnswer) -> Answer | Pong:
        """The next event of an answer, awaiting it while it has none."""
        while not answer.events:
            if self._transport_closed and self._session.closed is not None and not answer.events:
                raise ConnectionLostError("The connection is closed.")
            # A caller waits on what is not buffered yet, so the connection must read on.
            self._resume_reading()
            waiter: asyncio.Future[None] = self._loop.create_future()
            answer.waiter = waiter
            try:
                await waiter
            finally:
                answer.waiter = None
        event = answer.take()
        if self._paused_for is answer and len(answer.events) <= _LOW_WATER:
            self._resume_reading()
        return event

    async def _settle(self, record: Attempt) -> None:
        """Wait until the answer of every statement the attempt's function sent reached its terminal frame; see
        `Connection._settle`. Reading does not pause meanwhile for rows nobody reads, which stay readable."""
        for answer in list(record.started.values()):
            await self._await_terminal(answer)
        record.settle()

    async def _await_terminal(self, answer: PendingAnswer) -> None:
        """Wait for an answer's terminal frame, leaving its events to its reader, and cancel its statement once its
        timeout passes."""
        while not answer.done:
            if self._transport_closed and self._session.closed is not None:
                return
            self._resume_reading()
            settler: asyncio.Future[None] = self._loop.create_future()
            answer.settler = settler
            try:
                if answer.reason is None and answer.deadline is not None:
                    try:
                        async with asyncio.timeout_at(answer.deadline):
                            await settler
                    except TimeoutError:
                        self._cancel(answer, CancelReason.TIMEOUT)
                else:
                    await settler
            finally:
                answer.settler = None

    async def _wait_feed(self, feed: Feed) -> Notification | None:
        """A subscription's next notification, awaiting it while it has none; `None` once it ended."""
        while not feed.events:
            if feed.ended:
                return None
            if self._transport_closed and self._session.closed is not None:
                feed.finish(feed.end or ConnectionLostError("The connection is closed."))
                return None
            # A caller waits on what is not buffered yet, so the connection must read on.
            self._resume_reading()
            waiter: asyncio.Future[None] = self._loop.create_future()
            feed.waiter = waiter
            try:
                await waiter
            finally:
                feed.waiter = None
        event = feed.events.popleft()
        if self._paused_for is feed and len(feed.events) <= self._session.unread_resume:
            self._resume_reading()
        return event

    def _notify(self, answer: PendingAnswer | Feed) -> None:
        waiter = answer.waiter
        if isinstance(waiter, asyncio.Future) and not waiter.done():
            waiter.set_result(None)
        if isinstance(answer, PendingAnswer) and answer.done:
            if answer.abandoned:
                self._unsubscribe_behind(answer)
            settler = answer.settler
            if isinstance(settler, asyncio.Future) and not settler.done():
                settler.set_result(None)

    def _received(self, data: bytes) -> None:
        self._session.last_received = time.monotonic()
        self._dispatch(self._session.protocol.receive_data(data))

    def _ended(self, error: Exception | None) -> None:
        protocol = self._session.protocol
        # Without its frames, one of which holds what was sent, a password when it was the Connect.
        lost = None if error is None else error.with_traceback(None)
        self._dispatch(protocol.receive_eof() if lost is None else protocol.connection_lost(lost))

    def _dispatch(self, events: list[Event]) -> None:
        """Report the statements that ended, then let their callers see it."""
        try:
            reports = [event for event in events if isinstance(event, ServerGroup)]
            answers = self._session.answered(events)
            if reports and self._observer is not None:
                # Of several that came at once only the newest counts.
                self._observer.told(self, reports[-1])
            if answers:
                self._session.report(answers)
        finally:
            self._route(events)

    def _route(self, events: list[Event]) -> None:
        for _, waiter, pong in self._session.receive(events):
            assert isinstance(waiter, PendingAnswer)
            waiter.events.append(pong)
            self._notify(waiter)
            if self._observer is not None:
                self._observer.ponged(self)
        if self._session.closed is not None or self._session.terminated is not None:
            self._tell_end()
            self._close_transport()
            return
        self._release_dropped()
        if self._paused_for is None:
            self._maybe_pause()

    def _tell_end(self) -> None:
        """Tell the observer that the connection ended, unless the application closed it."""
        if self._observer is None or self._closed:
            return
        session = self._session
        error = session.terminated.to_exception() if session.terminated is not None else session.protocol.error
        self._observer.ended(self, error or ConnectionLostError("The server closed the connection."))

    def _release_dropped(self) -> None:
        """Abandon the results collected unread, reading their answers to the terminal frame within the grace."""
        for answer in self._session.release_abandoned():
            self._arm_grace(answer)
            if self._paused_for is answer:
                self._resume_reading()
        self._flush()

    def _maybe_pause(self) -> None:
        crowded: PendingAnswer | Feed | None = None
        for answer in self._session.answers.values():
            # A transaction settling its statements waits for an answer's end behind rows nobody reads yet.
            if answer.waiter is not None or answer.settler is not None:
                return
            if len(answer.events) >= _HIGH_WATER:
                crowded = answer
        if crowded is None and self._session.backed_up:
            limit = self._session.unread_limit
            crowded = next(feed for feed in self._session.feeds.values() if len(feed.events) >= limit)
        if crowded is not None and not self._transport_closed:
            self._paused_for = crowded
            self._transport.pause_reading()

    def _resume_reading(self) -> None:
        if self._paused_for is not None:
            self._paused_for = None
            self._reads_since = time.monotonic()
            if not self._transport_closed:
                self._transport.resume_reading()

    def _flush(self) -> None:
        data = self._session.protocol.data_to_send()
        if data and not self._transport_closed:
            if self._held_back is None:
                self._transport.write(data)
            else:
                self._held_back += data
                self._hand_over()
            self._written += len(data)
            self._last_send = time.monotonic()

    def _pause_writing(self) -> None:
        if self._write_ready is None:
            self._write_ready = self._loop.create_future()

    def _show_sending(self) -> None:
        """Let what leaves for the server be seen, now that its silence is counted. Where the system tells nothing of
        it, neither does its event loop, which shows a write as waiting until all of it is gone: so it gets pieces."""
        if self._held_back is None and show_sending(self._wire.get_extra_info("socket")):
            self._held_back = bytearray()
            self._transport.set_write_buffer_limits(high=_PIECE)

    def _hand_over(self) -> bool:
        """Give the transport what was held back, as long as it takes more. Returns whether it still does."""
        held = self._held_back
        while held and self._write_ready is None and not self._transport_closed:
            piece = bytes(held[:_PIECE])
            del held[:_PIECE]
            self._transport.write(piece)
        return self._write_ready is None

    def _resume_writing(self) -> None:
        ready, self._write_ready = self._write_ready, None
        if not self._hand_over() and ready is not None:
            # It paused again, so who waited for the first pause to end waits on.
            self._write_ready = ready
            return
        if ready is not None and not ready.done():
            ready.set_result(None)

    def _close_transport(self) -> None:
        if self._transport_closed:
            return
        self._transport_closed = True
        self._resume_writing()
        self._transport.close()

    # What a pool asks of a connection

    @property
    def _last_received(self) -> float:
        """When bytes last arrived from the server, on the monotonic clock."""
        return self._session.last_received

    @property
    def _group_report(self) -> ServerGroup | None:
        """The newest report the server told of its group on this connection, `None` when it told of none."""
        return self._session.protocol.server_group

    @property
    def _waiting_to_leave(self) -> int:
        """Bytes written that the socket did not take yet."""
        waiting = self._wire.get_write_buffer_size() + len(self._held_back or b"")
        return waiting if self._transport is self._wire else waiting + self._transport.get_write_buffer_size()

    @property
    def _way_out(self) -> float:
        """A mark that grows when bytes leave for the server."""
        return self._written - self._waiting_to_leave - self._unconfirmed

    @property
    def _unconfirmed(self) -> int:
        return unconfirmed(self._wire.get_extra_info("socket"))

    def _unread(self) -> bool:
        """Whether reading paused, for rows or notifications nobody takes: nothing is seen to arrive meanwhile."""
        return self._paused_for is not None

    def _probe(self, waiter: PendingAnswer, *, behind: bool) -> bool:
        """Send a Ping whose Pong `waiter` will hold; see `Connection._probe`."""
        session = self._session
        if not session.usable or self._transport_closed or self._waiting_to_leave:
            return False
        if not behind and self._unconfirmed:
            return False
        session.wait_for_pong(session.ping(), waiter)
        self._flush()
        return True

    @property
    def _reusable(self) -> bool:
        """Whether the connection can serve another lease: open, and with request identifiers left."""
        return not self.closed and not self._session.protocol.exhausted

    def _beat(self, interval: float) -> None:
        if time.monotonic() - self._last_send >= interval and self._session.usable:
            self._session.ping()
            self._flush()


def _dropped(
    reference: weakref.ref[AsyncConnection], request_id: int, dropped: deque[str] | None, database: str
) -> None:
    """A result collected unread: note its request for abandoning, and abandon it on the loop's next turn.

    It runs wherever the collector runs, so it only appends and schedules; a closed loop has nothing left to read.
    """
    connection = reference()
    collected(deque() if connection is None else connection._session.abandoned, request_id, dropped, database)
    if connection is None:
        return
    with contextlib.suppress(RuntimeError):
        connection._loop.call_soon_threadsafe(connection._release_dropped)


async def _raced(
    loop: asyncio.AbstractEventLoop, host: str, port: int
) -> tuple[asyncio.BaseTransport, _StreamProtocol]:
    try:
        return await loop.create_connection(_StreamProtocol, host, port, happy_eyeballs_delay=0.25, interleave=1)
    except asyncio.CancelledError as cancelled:
        # A race cancelled just after an address answered forgets the socket in a local variable, and nobody closes it.
        for frame, _ in traceback.walk_tb(cancelled.__traceback__):
            for value in list(frame.f_locals.values()):
                if isinstance(value, socket.socket):
                    value.close()
        raise


def _sooner(loop: asyncio.AbstractEventLoop, timeout: float | None, until: float | None) -> float | None:
    """When a step of an opening is out of time, on the loop's clock."""
    bounds = [] if timeout is None else [loop.time() + timeout]
    if until is not None:
        bounds.append(until)
    return min(bounds, default=None)


async def _start_tls(
    loop: asyncio.AbstractEventLoop,
    transport: asyncio.Transport,
    protocol: _StreamProtocol,
    context: ssl.SSLContext,
    tls: TlsOptions,
    host: str,
    where: str,
    until: float | None = None,
) -> asyncio.Transport:
    """Run the TLS handshake on an open TCP connection, failing once `tls.handshake_timeout` passes."""
    bound = tls.handshake_timeout
    try:
        # asyncio's own handshake bound, a second later, never ends it first, so a slow handshake is a timeout.
        async with asyncio.timeout_at(_sooner(loop, bound, until)):
            secured = await loop.start_tls(
                transport,
                protocol,
                context,
                server_hostname=tls.server_name or host,
                ssl_handshake_timeout=bound + 1.0,
            )
    except TimeoutError as error:
        raise ConnectionFailedError(f"The TLS handshake with {where} timed out.") from error
    except (OSError, ssl.SSLError) as error:
        failed = ConnectionFailedError(f"The TLS handshake with {where} failed: {error}")
        failed.untrusted_certificate = isinstance(error, ssl.SSLCertVerificationError)
        raise failed from error
    if not isinstance(secured, asyncio.Transport):
        raise ConnectionFailedError(f"The TLS handshake with {where} left no transport.")
    protocol.transport = secured
    return secured


async def _heartbeat(reference: weakref.ref[AsyncConnection], interval: float) -> None:
    tick = max(interval / 2, 1.0)
    while True:
        await asyncio.sleep(tick)
        connection = reference()
        if connection is None:
            return
        try:
            connection._beat(interval)
        except MnemicError:
            return
        finally:
            del connection
