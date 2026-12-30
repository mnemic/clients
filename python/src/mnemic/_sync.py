# SPDX-License-Identifier: Apache-2.0
"""The synchronous connection: blocking sockets, no event loop.

Several threads may share a `Connection`: statements run one after another in the order they were sent, as the server
runs them. Whichever thread needs the next frame reads it and hands every frame it reads to the request it belongs to,
while the others wait; a write never waits for a read. TLS runs through `ssl.MemoryBIO`, so the socket's reads and
writes stay independent and every TLS record is written in the order it was made.
"""

from __future__ import annotations

import contextlib
import errno
import ipaddress
import math
import os
import select
import selectors
import socket
import ssl
import threading
import time
import uuid
import weakref
from collections import deque
from collections.abc import Callable, Iterable, Iterator, Mapping, Sequence
from types import TracebackType
from typing import TYPE_CHECKING, Any, Final, Self, TypeVar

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
from mnemic._url import Address, Reads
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
    from mnemic._pool import Lease

__all__ = ["Connection", "Rows", "Subscription", "Transaction", "connect"]

T = TypeVar("T")

_READ_SIZE: Final = 256 * 1024
DEFAULT_RETRY: Final = RetryPolicy()


_SEND_SIZE: Final = 1 << 16
"""Bytes sent at once, after which the transport counts them."""


class Opening:
    """The opening of a connection, which another thread may end."""

    def __init__(self, until: float | None = None) -> None:
        self.until = until
        """When its `Connect` has to be written, on the monotonic clock."""
        self.gave_up = False
        self._lock = threading.Lock()
        self._sock: socket.socket | None = None

    def abort(self) -> None:
        with self._lock:
            self.gave_up = True
            if self._sock is not None:
                with contextlib.suppress(OSError):
                    self._sock.shutdown(socket.SHUT_RDWR)

    def check(self) -> None:
        if self.gave_up:
            raise ConnectionAbortedError("the client gave the opening up")

    def goes_on(self, sock: socket.socket) -> None:
        """The opening goes on over a socket, which `abort` ends."""
        with self._lock:
            self._sock = sock
        self.check()

    def left(self, timeout: float | None) -> float | None:
        """A bound of the opening, cut to the time there is."""
        if self.until is None:
            return timeout
        remaining = max(self.until - time.monotonic(), 0.001)
        return remaining if timeout is None else min(timeout, remaining)


def _close_socket(sock: socket.socket) -> None:
    """Closes sock so that a recv another thread is blocked in returns: on Linux close alone leaves that recv
    blocked until the peer sends or ends, while shutdown wakes it."""
    with contextlib.suppress(OSError):
        sock.shutdown(socket.SHUT_RDWR)
    sock.close()


def _takes_more(sock: socket.socket) -> bool:
    """Whether a few bytes more leave at once."""
    try:
        _, ready, _ = select.select([], [sock], [], 0)
    except (OSError, ValueError):
        return False
    return bool(ready)


class _SocketTransport:
    """Plain TCP."""

    def __init__(self, sock: socket.socket) -> None:
        self._sock = sock
        self._sent = 0

    def send(self, data: bytes) -> None:
        for at in range(0, len(data), _SEND_SIZE):
            part = data[at : at + _SEND_SIZE]
            self._sock.sendall(part)
            self._sent += len(part)

    @property
    def way_out(self) -> int:
        """A mark that grows when bytes leave for the server."""
        return self._sent - unconfirmed(self._sock)

    def receive(self) -> bytes:
        return self._sock.recv(_READ_SIZE)

    def readable(self, timeout: float) -> bool:
        ready, _, _ = select.select([self._sock], [], [], max(timeout, 0.0))
        return bool(ready)

    def writable(self) -> bool:
        return _takes_more(self._sock)

    def confirmed(self) -> bool:
        return not unconfirmed(self._sock)

    def show_sending(self) -> None:
        """Let what leaves for the server be seen, now that its silence is counted."""
        show_sending(self._sock)

    def close(self) -> None:
        _close_socket(self._sock)

    def let_go(self) -> None:
        let_go(descriptor_of(self._sock))


class _TlsTransport:
    """TLS over a blocking socket through memory BIOs.

    The TLS object is touched only under `_tls_lock`; raw bytes leave only under `_send_lock`, taken before it, so
    records reach the socket in the order they were made, whichever thread made them.
    """

    def __init__(self, sock: socket.socket, context: ssl.SSLContext, server_name: str) -> None:
        self._sock = sock
        self._incoming = ssl.MemoryBIO()
        self._outgoing = ssl.MemoryBIO()
        self._tls = context.wrap_bio(self._incoming, self._outgoing, server_hostname=server_name)
        self._tls_lock = threading.Lock()
        self._send_lock = threading.Lock()
        self._sent = 0

    def handshake(self, deadline: float) -> None:
        """Run the TLS handshake, failing with `TimeoutError` once `deadline` passes."""
        while True:
            try:
                with self._tls_lock:
                    self._tls.do_handshake()
            except ssl.SSLWantReadError:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise TimeoutError("The TLS handshake did not complete in time.") from None
                self._sock.settimeout(remaining)
                self._send_pending()
                data = self._sock.recv(_READ_SIZE)
                with self._tls_lock:
                    if data:
                        self._incoming.write(data)
                    else:
                        self._incoming.write_eof()
            else:
                self._send_pending()
                return

    def peer_certificate(self) -> bytes | None:
        return self._tls.getpeercert(binary_form=True)

    def _send_pending(self) -> None:
        with self._send_lock:
            with self._tls_lock:
                data = self._outgoing.read()
            if data:
                self._sock.sendall(data)

    def send(self, data: bytes) -> None:
        with self._send_lock:
            with self._tls_lock:
                view = memoryview(data)
                while view:
                    written = self._tls.write(view)
                    view = view[written:]
                records = self._outgoing.read()
            for at in range(0, len(records), _SEND_SIZE):
                part = records[at : at + _SEND_SIZE]
                self._sock.sendall(part)
                self._sent += len(part)

    @property
    def way_out(self) -> int:
        """A mark that grows when bytes leave for the server."""
        return self._sent - unconfirmed(self._sock)

    def receive(self) -> bytes:
        while True:
            with self._tls_lock:
                try:
                    data: bytes | None = self._tls.read(_READ_SIZE)
                except ssl.SSLWantReadError:
                    data = None
                except (ssl.SSLZeroReturnError, ssl.SSLEOFError):
                    # The end of the stream at a frame boundary is the close, with or without close_notify.
                    data = b""
                answer_pending = self._outgoing.pending > 0
            if answer_pending:
                self._send_pending()
            if data is not None:
                return data
            raw = self._sock.recv(_READ_SIZE)
            with self._tls_lock:
                if raw:
                    self._incoming.write(raw)
                else:
                    self._incoming.write_eof()

    def readable(self, timeout: float) -> bool:
        with self._tls_lock:
            if self._tls.pending() or self._incoming.pending:
                return True
        ready, _, _ = select.select([self._sock], [], [], max(timeout, 0.0))
        return bool(ready)

    def writable(self) -> bool:
        return _takes_more(self._sock)

    def confirmed(self) -> bool:
        return not unconfirmed(self._sock)

    def show_sending(self) -> None:
        """Let what leaves for the server be seen, now that its silence is counted."""
        show_sending(self._sock)

    def close(self) -> None:
        _close_socket(self._sock)

    def let_go(self) -> None:
        let_go(descriptor_of(self._sock))


_Transport = _SocketTransport | _TlsTransport


class Rows:
    """The rows of one statement's answer, streamed as they arrive.

    Iterate it for `Row` values; `schema` describes their columns. A statement answered without rows gives no rows,
    a `None` schema and its `outcome` at once. `cancel()`, callable from any thread, cancels the statement, which then
    ends as its answer says; close it, or leave its `with` block, before the rows run out to cancel the statement and
    drop the rest. An error the server reports after some rows raises from the iteration, and the rows read before it
    are no result.
    """

    def __init__(
        self,
        connection: Connection,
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
        self._finalizer: weakref.finalize[[deque[int], int, deque[str] | None, str], Rows] | None = None
        self._release: Callable[[], None] | None = None
        self._again: Callable[[PendingAnswer, BaseException, int], Rows | None] | None = None
        """Runs the statement once more after a failure, when a pool may, given the number of rows read before it."""
        if isinstance(first, MqlOk):
            self.schema: ResultSchema | None = None
            self.outcome = connection._positioned(answer, Outcome.of_mql_ok(first))
            self._finished = False
            self._finish()
        else:
            self.schema = first
            self._finished = False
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
        """What the server's data had reached, as text to read after, once the rows ran out, when a server of a group
        said so."""
        return None if self.outcome is None else self.outcome.position

    def _collects(
        self, connection: Connection, answer: PendingAnswer
    ) -> weakref.finalize[[deque[int], int, deque[str] | None, str], Rows]:
        dropped = dropped_of(answer, connection._observer)
        return weakref.finalize(
            self, collected, connection._session.abandoned, answer.request_id, dropped, connection.db_name
        )

    def _go_on_as(self, other: Rows) -> None:
        """Take the place of the rows of the same statement run once more."""
        if other._finalizer is not None:
            other._finalizer.detach()
            self._finalizer = self._collects(other._connection, other._answer)
        self._connection, self._answer, self._unregister = other._connection, other._answer, other._unregister
        self.schema, self.outcome = other.schema, other.outcome
        self._finished, other._finished = other._finished, True
        self._release, other._release = other._release, None

    def __iter__(self) -> Iterator[Row]:
        return self

    def __next__(self) -> Row:
        while True:
            if self._finished:
                raise StopIteration
            answer = self._answer
            try:
                item = row_of(answer, self._connection._next(answer))
                break
            except BaseException as error:
                self._finish(error)
                rows = None
                if self._again is not None and isinstance(error, MnemicError):
                    rows = self._again(answer, error, self._count)
                if rows is None:
                    raise
            self._go_on_as(rows)
        if isinstance(item, ResultEnd):
            self.outcome = self._connection._positioned(self._answer, Outcome.of_rows(item, self._count))
            self._finish()
            raise StopIteration
        self._count += 1
        return item

    def cancel(self) -> None:
        """Cancel the statement, from any thread; the iteration then ends as the statement's answer says.

        Rows a completed write's `RETURNING` sent are still its result; the rows of a query end with a
        `CancellationError`.
        """
        if not self._finished:
            self._connection._cancel(self._answer, CancelReason.REQUESTED)

    def _hold(self, release: Callable[[], None]) -> None:
        """Run `release` once the rows run out or are closed: a pool's lease, held for as long as they are read."""
        if self._finished:
            release()
        else:
            self._release = release

    def _hand_back(self) -> None:
        release, self._release = self._release, None
        if release is not None:
            release()

    def _finish(self, error: BaseException | None = None, *, hand_back: bool = True) -> None:
        if self._finished:
            return
        self._finished = True
        if self._finalizer is not None:
            self._finalizer.detach()
        self._unregister()
        self._connection._settled(self._answer)
        self._connection._end(self._answer, error)
        if hand_back:
            self._hand_back()

    def close(self) -> None:
        """Stop reading: cancel the statement if it is still answering and drop the rows still to come."""
        if self._finished:
            return
        self._finish(hand_back=False)
        try:
            self._connection._abandon(self._answer)
        finally:
            self._hand_back()

    def __enter__(self) -> Self:
        return self

    def __exit__(
        self, kind: type[BaseException] | None, value: BaseException | None, traceback: TracebackType | None
    ) -> None:
        self.close()


class Subscription:
    """A subscription's notifications, in the order they arrived: iterate it, or `get` the next one.

    A change or dependency subscription delivers `ChangeNotification` values, the changed document's collection,
    typed key, change type and time, and for a dependency the source document whose change reached it; a plugin
    subscription delivers `PluginNotification` values. When the application ends it, by closing it or leaving its
    `with` block (which sends `UNSUBSCRIBE`), resetting or rebinding the session, closing the connection or returning
    its lease, the iteration ends quietly and unread notifications are dropped. When the server ends it
    (`User / COLLECTION_NOT_FOUND`: its collection, or a relation its filter reads, was dropped), or the connection
    fails, the notifications that arrived first are delivered and then the end is raised.
    """

    def __init__(self, connection: Connection, feed: Feed, via: Lease | None = None) -> None:
        self._connection = connection
        self._feed = feed
        self._release: Callable[[], None] | None = None
        self._via = via
        """The lease the subscription was made through, whose return ended it."""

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

    def get(self, timeout: float | None = None) -> Notification | None:
        """The next notification, waiting up to `timeout` seconds (forever when `None`) for it.

        Returns `None` once the application ended the subscription, raises the end once the server or a failed
        connection ended it, and raises `TimeoutError` when nothing arrived in time.
        """
        event = self._connection._wait_feed(self._feed, None if timeout is None else time.monotonic() + timeout)
        if event is None:
            self._hand_back()
            if self._feed.end is not None:
                raise self._feed.end
        return event

    def __iter__(self) -> Iterator[Notification]:
        return self

    def __next__(self) -> Notification:
        event = self.get()
        if event is None:
            raise StopIteration
        return event

    def close(self, timeout: float | None = DEFAULT_UNSUBSCRIBE_TIMEOUT) -> None:
        """`UNSUBSCRIBE`, unless the subscription already ended; nothing it was sent is delivered afterwards."""
        feed = self._feed
        try:
            if feed.ended or self._connection.closed or (self._via is not None and self._via.released):
                return
            feed.closing = True
            try:
                self._connection._execute(UNSUBSCRIBE, {"id": feed.id}, timeout=timeout, via=self._via)
            except InterfaceError:
                if self._via is not None and self._via.released:
                    # The lease was given back while the UNSUBSCRIBE was on its way, and its return ended the
                    # subscription; the connection is no longer the lease's, so nothing more of it is touched.
                    return
                raise
            except ServerError as error:
                # An UNSUBSCRIBE that crossed the server's SubscriptionEnded names a subscription already gone.
                if error.code != "UNKNOWN_OBJECT":
                    feed.closing = False
                    raise
            with self._connection._cond:
                self._connection._session.release_feed(feed)
        finally:
            if feed.ended:
                self._hand_back()

    def _hold(self, release: Callable[[], None]) -> None:
        """Run `release` once the subscription ends: a pool's lease, held for as long as it lives."""
        self._release = release

    def _hand_back(self) -> None:
        release, self._release = self._release, None
        if release is not None:
            release()

    def __enter__(self) -> Self:
        return self

    def __exit__(
        self, kind: type[BaseException] | None, value: BaseException | None, traceback: TracebackType | None
    ) -> None:
        self.close()


class Transaction:
    """A transaction on one connection: `with connection.transaction() as transaction:`.

    The block begins it; leaving the block commits it, and leaving it by an exception rolls it back and lets the
    exception go on. `commit()` and `rollback()` end it earlier. Statements of the transaction run on its connection,
    through `transaction.execute` and `transaction.query` or the connection itself, or the lease that made it. A
    lease's transaction ends when the lease is given back, since the pool then resets the session or closes the
    connection: it begins nowhere, refuses its statements and its COMMIT, and sends no ROLLBACK, so nothing of it
    reaches the connection's next holder. An interrupt, such as `KeyboardInterrupt`, while its BEGIN or its COMMIT is
    unanswered closes the connection.
    """

    def __init__(self, connection: Connection, isolation: Isolation | None = None) -> None:
        self._connection = connection
        self.isolation = isolation
        self.tx_id: uuid.UUID | None = None
        """The transaction's identity, once begun."""
        self._open = False
        self._commit_unknown = False
        """Whether the COMMIT was written and the connection ended before its answer, so it may have committed."""
        self._lease: Lease | None = None
        """The lease that made the transaction, whose release ends it."""
        self._settles = False
        """Whether a pool asks what became of its COMMIT when nobody says."""

    @property
    def active(self) -> bool:
        """Whether the transaction began and has not ended, the release of the lease that made it included."""
        return self._open and not self._given_back

    @property
    def _given_back(self) -> bool:
        """Whether the lease that made the transaction was given back: the pool reset its session or closed its
        connection, which rolled the transaction back, and the connection may already be the next holder's."""
        return self._lease is not None and self._lease.released

    def _refuse(self, statement: Statement) -> InterfaceError:
        """The refusal of a statement of a lease given back, recorded as an operation that failed."""
        error = lease_released()
        self._connection._refused(statement, error)
        return error

    def begin(self) -> None:
        if self._open:
            raise InterfaceError("The transaction has begun already.")
        statement = begin_statement(self.isolation)
        if self._given_back:
            raise self._refuse(statement)
        outcome = self._connection._execute(statement, own=True, via=self._lease)
        self.tx_id = outcome.tx_id
        self._open = True

    def execute(
        self,
        statement: Statement,
        parameters: Parameters | None = None,
        *,
        options: RequestOptions | None = None,
        timeout: float | None = None,
        cancel: CancelHandle | None = None,
    ) -> Outcome:
        """Run a statement of the transaction; see `Connection.execute`. Once the transaction is not active, it ended or
        never began, a statement is refused with `InterfaceError` before it is sent."""
        self._check(statement)
        own = self._connection._session.within
        return self._connection._execute(statement, parameters, options, timeout, cancel, own=own, via=self._lease)

    def query(
        self,
        statement: Statement,
        parameters: Parameters | None = None,
        *,
        options: RequestOptions | None = None,
        timeout: float | None = None,
        cancel: CancelHandle | None = None,
    ) -> Rows:
        """Run a statement of the transaction and stream its rows; see `Connection.query` and `execute`."""
        self._check(statement)
        own = self._connection._session.within
        return self._connection._query(statement, parameters, options, timeout, cancel, own=own, via=self._lease)

    def _check(self, statement: Statement) -> None:
        """Refuse a statement once the transaction is not active, an operation that failed all the same."""
        if not self._open:
            error = transaction_not_active()
            self._connection._refused(statement, error)
            raise error
        if self._given_back:
            raise self._refuse(statement)

    def commit(self) -> Outcome:
        """Commit. A refused commit leaves no transaction behind; one whose outcome is unknown raises as such.

        A COMMIT on a connection that had ended, or one the connection's end kept from being written, raises
        `ConnectionClosedError`, or the `SessionTerminatedError` of a session a SessionTerminated notice ended: the
        server rolled the transaction back with the session, so nothing committed. A COMMIT of a lease given back is
        refused with `InterfaceError`: the pool's reset or close rolled the transaction back. So is the COMMIT of a
        transaction that is not active, an operation that failed all the same.

        An unknown outcome names the transaction the COMMIT was sent into: the one `begin` began, unless statements
        ended that and began another, and none when they only ended it.
        """
        if not self._open:
            error = transaction_not_active()
            self._connection._refused(COMMIT, error)
            raise error
        self._open = False
        if self._given_back:
            raise self._refuse(COMMIT)
        connection = self._connection
        held = connection._session.transaction
        # A connection that had ended refuses the COMMIT unwritten, as every statement, by the end it reports.
        answer, unregister = connection._send(
            COMMIT, None, None, None, None, own=True, commits=held, via=self._lease, settles=self._settles
        )
        try:
            return connection._finish(answer, unregister)
        except ServerError as answered:
            failed = commit_failure(answered, held)
            # An Error answered the COMMIT, or a SessionTerminated notice failed it before the session started it:
            # either way nothing committed, and a refused COMMIT already ended the transaction. One of unknown outcome
            # because its answer never came has no connection left to roll back on.
            # What the session holds then may be what another caller began behind the COMMIT.
            if not connection._session.passed_on(held):
                rollback_error = connection._end_transaction(via=self._lease, by_hand=True)
                if rollback_error is not None:
                    raise RollbackFailedError(failed, rollback_error) from None
            if failed is not answered:
                raise failed from None
            raise
        except BaseException:
            # Written, and the connection ended before its answer, it may have committed; kept from being written by
            # the connection's end, it never ran, and the session's end rolled the transaction back.
            self._commit_unknown = not answer.unsent
            raise

    def rollback(self) -> None:
        """Roll back everything the transaction did; of a lease given back, whose pool rolled it back, send nothing."""
        if not self._open:
            return
        self._open = False
        if self._given_back:
            return
        try:
            self._connection._execute(ROLLBACK, own=True, via=self._lease)
        except InterfaceError:
            # Given back while the ROLLBACK was on its way: the pool's reset rolled the transaction back, and the
            # ROLLBACK was refused unsent, as that of a transaction that already ended sends nothing.
            if not self._given_back:
                raise

    def _abandon(self, error: BaseException) -> Exception | None:
        """End the transaction after `error`, rolling back what the session still holds, unless the lease that made it
        was given back: the pool's reset or close rolled it back, and its connection may be the next holder's. Returns
        the failure of a ROLLBACK that was written and failed, after which the connection is closed."""
        self._open = False
        if self._given_back:
            return None
        return self._connection._end_transaction(via=self._lease, by_hand=True)

    def __enter__(self) -> Self:
        self.begin()
        return self

    def __exit__(
        self, kind: type[BaseException] | None, value: BaseException | None, traceback: TracebackType | None
    ) -> None:
        """Commit when the block ends, and roll back when an exception ends it, which goes on; when the ROLLBACK was
        written and failed too, the block raises a `RollbackFailedError` of both, which answers as the exception, or,
        for an exception that is no `Exception`, such as `KeyboardInterrupt`, lets it go on with a note naming the
        rollback's failure."""
        if not self._open:
            return
        if value is None:
            self.commit()
            return
        rollback_error = self._abandon(value)
        if rollback_error is None:
            return
        if isinstance(value, Exception):
            raise RollbackFailedError(value, rollback_error) from None
        note_rollback(value, rollback_error)


class Connection:
    """One session on one connection to a Mnemic server, for blocking code.

    Open one with `mnemic.connect` or `Connection.connect`, and close it, or leave its `with` block, when the work is
    done. Statements run one after another, in the order they were sent, also when several threads send them.
    """

    def __init__(self, transport: _Transport, options: ConnectOptions) -> None:
        address = options.address
        heartbeat_interval = options.heartbeat_interval
        self._transport = transport
        self._address = address
        self._session_parameters = tuple(options.session_parameters)
        self._session = Session(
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
        self._observer: Observer[Connection] | None = None
        self._latest: PendingAnswer | None = None
        """The statement sent last, a `ROLLBACK` of the client's own left out, or the one a batch failed at."""
        self._declares: DeclaredRead | None = None
        """What each statement sent on its own says of its data, on a connection opened to read only."""
        self._reads_since = 0.0
        """When whoever reads now began to, on the monotonic clock: nothing is seen to arrive while nobody reads."""
        self._held: list[Event] = []
        """What was read last and waits for the handler of statement answers, before any caller sees it."""
        self._reporter: int | None = None
        """The thread that runs the handler of statement answers, and may not use the connection meanwhile."""
        self._holder: Lease | None = None
        """The lease the connection is leased to, None while it is not; read and written under `_cond`. A request made
        through a lease is handed to the core only while that lease holds the connection (`_admit`), under the lock it
        is handed over under, and the lease's return revokes it under that lock before the pool looks at the
        connection: a request racing the return is the returning holder's, which the pool sees awaiting its answer, or
        is refused unsent."""
        self._cond = threading.Condition(threading.Lock())
        self._write_lock = threading.Lock()
        self._reading = False
        self._transport_closed = False
        self._closed = False
        self._last_send = time.monotonic()
        self._heartbeat_stop = threading.Event()
        self._heartbeat: threading.Thread | None = None
        if heartbeat_interval is not None and heartbeat_interval > 0:
            self._heartbeat = threading.Thread(
                target=_heartbeat,
                args=(weakref.ref(self), heartbeat_interval, self._heartbeat_stop),
                name=f"mnemic-heartbeat-{address.host}:{address.port}",
                daemon=True,
            )
        follow_forks(self)

    @classmethod
    def connect(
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
    ) -> Connection:
        """Open a connection and its session from a `tcps://` or `tcp://` URL.

        `user` and `password` take the place of the URL's; `tls` says how a `tcps://` connection trusts its server,
        and its `handshake_timeout` bounds the TLS handshake. `connect_timeout` bounds the TCP connection, resolving
        the host and trying each of its addresses in all, and `connect_answer_timeout` the server's answer to the
        Connect, after which the connection closes; `None` waits as long as either takes. `heartbeat_interval` is the
        time without a frame sent after which the connection pings the server to keep the connection open, `None` to
        never ping.
        `cancel_grace` is how long a cancelled request's answer may take to arrive before the connection is closed,
        since what the request did is then unknown, and `cancel_row_bytes` the rows such an answer may hold unread
        until its terminal frame before the connection closes for the same reason. `max_unread_notifications` is how
        many notifications a subscription holds unread before the connection stops reading for it. With OpenTelemetry
        installed, `trace_query_text` records each statement's text on its span as `db.query.text`.

        `session_parameters` are the parameters the session starts with, beside the URL's, `on_statement_answered` is
        called with each statement's answer before its caller sees it, and what it raises is dropped, and
        `report_unknown_commit_outcomes` raises a `COMMIT`, and a statement sent on its own, that was written and never
        answered as a `TransactionOutcomeUnknownError` naming the transaction that may have committed, in place of the
        connection's failure, which is its cause. Every request then asks for its commit's outcome, and a statement
        sent on its own names the transaction it commits in, which servers of the 1.0 releases refuse with
        `MALFORMED_REQUEST`; a read is reported so too, since the client never reads a statement's text.

        `addresses`, `reads`, `staleness`, `direct` and `group` say of several servers what the URL's parameters of
        these names do (see `ConnectionPool`). The connection goes to a server that fits them, found within
        `select_timeout`, and stays there: its statements fail when that server does. With `reads` other than
        `writable` each statement sent on its own is a declared read.
        """
        target = Secret(url), user, None if password is None else Secret(password)
        # The traceback of a failure shows the variables of this frame.
        del url, password
        from mnemic._sync_servers import connect_one  # noqa: PLC0415 - it builds on this module

        return connect_one(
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
    def _open(cls, options: ConnectOptions, opening: Opening | None = None) -> Connection:
        address = options.address
        transport = _open_transport(address, options.tls_options, options.connect_timeout, opening)
        connection = cls(transport, options)
        timeout = options.connect_answer_timeout
        try:
            connection._authenticate(None if timeout is None else time.monotonic() + timeout)
        except BaseException:
            connection.close()
            raise
        if connection._heartbeat is not None:
            connection._heartbeat.start()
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
        with self._cond:
            return self._session.busy

    @property
    def closed(self) -> bool:
        """Whether the connection can no longer send statements."""
        return self._closed or not self._session.usable

    # Statements

    def query(
        self,
        statement: Statement,
        parameters: Parameters | None = None,
        *,
        options: RequestOptions | None = None,
        timeout: float | None = None,
        cancel: CancelHandle | None = None,
    ) -> Rows:
        """Run a statement and stream its rows.

        Returns once the answer began, with the result schema; a statement the server refuses raises here. Values
        bind only as parameters: `@name` in the text with `parameters`, or a t-string's interpolations. `timeout`
        bounds the whole answer, the rows included, and `cancel` cancels it from another thread; either ends the
        rows as the statement's answer says.
        """
        return self._query(statement, parameters, options, timeout, cancel)

    def _query(
        self,
        statement: Statement,
        parameters: Parameters | None,
        options: RequestOptions | None,
        timeout: float | None,
        cancel: CancelHandle | None,
        *,
        own: bool = False,
        via: Lease | None = None,
    ) -> Rows:
        """`query`, made through the lease `via` when one is given, which refuses it unsent once given back."""
        answer, unregister = self._send(statement, parameters, options, timeout, cancel, own=own, via=via)
        try:
            first = first_answer(answer, self._next(answer))
        except BaseException as error:
            self._give_up(answer, unregister, error)
            self._end(answer, error)
            raise
        return Rows(self, answer, first, unregister)

    def execute(
        self,
        statement: Statement,
        parameters: Parameters | None = None,
        *,
        options: RequestOptions | None = None,
        timeout: float | None = None,
        cancel: CancelHandle | None = None,
    ) -> Outcome:
        """Run a statement and return how it ended: its affected count or done, or the count of rows it answered.

        Past its `timeout`, or once `cancel` is cancelled, the statement is cancelled: a `RequestTimeoutError` or a
        `CancellationError` reports it did not complete, and a write whose answer shows it completed returns its
        outcome as if it had not been cancelled.
        """
        return self._execute(statement, parameters, options, timeout, cancel)

    def _refused(self, statement: Statement, error: BaseException) -> None:
        """Record a statement the client refused before it reached the connection, when it is instrumented."""
        if self._telemetry is not None:
            self._telemetry.failed(statement_text(statement), error)

    def _refused_batch(self, statements: Sequence[BatchStatement], error: BaseException) -> None:
        """Record a batch the client refused before it reached the connection, an empty one included."""
        if self._telemetry is not None:
            self._telemetry.failed_batch(batch_texts(statements), error)

    def _execute(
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
        via: Lease | None = None,
    ) -> Outcome:
        """`execute`, made through the lease `via` when one is given, which refuses it unsent once given back."""
        answer, unregister = self._send(
            statement, parameters, options, timeout, cancel, instrument, own=own, commits=commits, via=via
        )
        return self._finish(answer, unregister)

    def _asked(self, options: RequestOptions | None) -> RequestOptions | None:
        """The options of a statement, declared a read on a connection opened to read only, outside a transaction."""
        return declared(options, self._declares, self.session_state)

    def _positioned(self, answer: PendingAnswer, outcome: Outcome) -> Outcome:
        """The outcome with the position its answer told, as text."""
        return positioned(answer, outcome, self.db_name, self._observer, self._group_report)

    def _finish(self, answer: PendingAnswer, unregister: Callable[[], None]) -> Outcome:
        """Read the answer of a statement `_send` sent to its end, and return how it ended."""
        try:
            outcome = self._outcome(answer)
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

    def subscribe(
        self,
        statement: Statement,
        parameters: Parameters | None = None,
        *,
        timeout: float | None = None,
    ) -> Subscription:
        """Run a `SUBSCRIBE` statement and deliver its notifications, until the subscription is closed or ends.

        The statement is MQL as any other: `SUBSCRIBE TO [Shop].[Orders]` for a collection, with `WHERE` for the
        documents a key or a predicate names, `SUBSCRIBE TO DEPENDENCY …` for the documents they reference, and
        `SUBSCRIBE TO PLUGIN … CHANNEL …` for a plugin's events; the kind comes from the server's answer. A
        statement that subscribes to nothing raises `InterfaceError`.
        """
        return self._subscribe(statement, parameters, timeout)

    def _subscribe(
        self,
        statement: Statement,
        parameters: Parameters | None,
        timeout: float | None,
        *,
        via: Lease | None = None,
    ) -> Subscription:
        """`subscribe`, made through the lease `via` when one is given, whose return ends the subscription."""
        answer, _ = self._send(statement, parameters, None, timeout, None, subscribe=True, via=via)
        try:
            outcome = self._outcome(answer)
        except BaseException as error:
            self._give_up(answer, nothing, error)
            self._end(answer, error)
            raise
        self._settled(answer)
        self._end(answer, None)
        with self._cond:
            feed = None if outcome.subscription_id is None else self._session.feeds.get(outcome.subscription_id)
        if feed is None:
            raise InterfaceError("The statement subscribed to nothing: subscribe() runs a SUBSCRIBE statement.")
        return Subscription(self, feed, via)

    def ping(self, timeout: float | None = None) -> float:
        """Prove the connection alive: send a Ping, wait for its Pong, and return the round trip in seconds."""
        return self._ping(timeout)

    def _ping(self, timeout: float | None, *, via: Lease | None = None) -> float:
        """`ping`, made through the lease `via` when one is given, which refuses it unsent once given back."""
        waiter = PendingAnswer(0)
        with self._cond:
            self._admit(via)
            self._session.check_open()
            payload = self._session.ping()
            self._session.wait_for_pong(payload, waiter)
        started = time.monotonic()
        self._flush()
        deadline = None if timeout is None else started + timeout
        try:
            event = self._wait(waiter, deadline)
        except TimeoutError:
            with self._cond:
                self._session.forget_pong(payload)
            raise TimeoutError("The server did not answer the Ping in time.") from None
        if not isinstance(event, Pong) or event.echo != payload:
            raise self._session.failure()
        return time.monotonic() - started

    def reset(self, timeout: float | None = None) -> None:
        """Return the session to the state a Connect leaves, without signing in again.

        ResetSession rolls back the session's transaction or migration, ends its subscriptions and clears what `SET`
        changed. A reset the server refuses, or one not answered within `timeout`, closes the connection.
        """
        self._reset(timeout)

    def _reset(self, timeout: float | None, *, via: Lease | None = None) -> None:
        """`reset`, made through the lease `via` when one is given, which refuses it unsent once given back."""
        with self._cond:
            self._admit(via)
            self._session.check_open()
            answer = self._session.reset_session()
        self._flush()
        deadline = None if timeout is None else time.monotonic() + timeout
        try:
            event = self._wait(answer, deadline)
        except TimeoutError:
            # A reset cannot be cancelled: a client that stops waiting for it must close the connection, for the bound.
            self._close(TimeoutError(RESET_UNANSWERED))
            raise TimeoutError(RESET_UNANSWERED) from None
        if not isinstance(event, ResetOk):
            raise_for(event)

    # Transactions and batches

    def transaction(self, isolation: Isolation | None = None) -> Transaction:
        """A transaction for a `with` block, which begins it, commits it, or rolls it back on an exception."""
        return Transaction(self, isolation)

    def run_transaction(
        self,
        work: Callable[[Transaction], T],
        *,
        isolation: Isolation | None = None,
        retry: RetryPolicy | None = DEFAULT_RETRY,
    ) -> T:
        """Run `work` in a transaction and commit it, running it all again when it fails in a way `retry` retries.

        Each attempt begins a transaction, calls `work(transaction)`, waits for the answer of every statement `work`
        sent, the rows it left unread included, which stay readable, and commits. An exception rolls the attempt back,
        and so does a statement that failed although `work` caught its failure or never read it, which the attempt
        then raises: the first failure of a statement `work` sent, in the order it sent them, decides the attempt. A
        conflict or another failure the policy retries starts the whole function again after a backoff with jitter,
        up to the policy's attempts; a commit whose outcome is unknown is never retried. `work` must be safe to run
        again: it re-reads what it decides on.
        """
        return self._run_transaction(work, isolation, retry or NO_RETRY, 1, [])

    def _run_transaction(
        self,
        work: Callable[[Transaction], T],
        isolation: Isolation | None,
        policy: RetryPolicy,
        attempt: int,
        lost: list[int],
        lease: Lease | None = None,
        ending: Ending | None = None,
    ) -> T:
        """`run_transaction` from attempt `attempt`; when the attempt's deciding failure runs it again on another
        connection, its own having ended, the failed attempt's number goes into `lost` before the failure is raised, so
        a pool can run the work again elsewhere, and a connection that has no other reports the failure. The
        transactions of a `lease` end when it is given back, after which no attempt runs again. With an `ending`, which
        says how the attempt ended, no attempt runs again here whatever the policy allows."""
        while True:
            transaction = Transaction(self, isolation)
            transaction._lease = lease
            record = self._attempt = Attempt()
            if ending is not None:
                ending.began = Began()
                transaction._settles = True
            try:
                transaction.begin()
                record.working = True
                try:
                    result = work(transaction)
                except Exception:
                    record.working = False
                    self._settle(record)
                    raise
                finally:
                    record.working = False
                self._settle(record)
                if ending is not None:
                    ending.result, ending.tx_id = result, transaction.tx_id
                if record.ended_by_work:
                    # The function ended the transaction itself: no COMMIT follows, and what it returned is the result,
                    # whatever became of the connection or of its later statements, whose failures it saw.
                    transaction._open = False
                    return result
                if record.inside is not None:
                    # A statement the function sent failed, though it caught the failure or never read it: the
                    # attempt failed, and ends with ROLLBACK as one the function raised in does.
                    raise record.inside
                if transaction._open:
                    # Refused when the work gave the lease back: the pool's reset rolled the transaction back.
                    transaction.commit()
            except Exception as error:
                if transaction._open:
                    transaction._abandon(error)
                self._leave_attempt(record)
                if record.rollback_error is not None:
                    reported = record.report(error)
                    if reported is error:
                        raise
                    raise reported from None
                if lease is not None and lease.released:
                    # The lease was given back while the work ran, so the pool's reset rolled the transaction back, and
                    # no connection is left to run an attempt on: the failure that decided the attempt is raised.
                    raise
                # A session that ended rolled its transaction back, and a SessionTerminated notice fails only requests
                # the session never started: nothing committed, unless a written COMMIT went unanswered.
                rerun = record.follows(policy, error, ended=self.closed, commit_unknown=transaction._commit_unknown)
                if ending is not None:
                    ending.of(rerun, self._latest, error, record.inside)
                    raise
                if rerun is Rerun.NEW_CONNECTION:
                    lost.append(attempt)
                if rerun is not Rerun.SAME_CONNECTION or attempt >= policy.attempts:
                    raise
                time.sleep(policy.delay(attempt))
                attempt += 1
                continue
            except BaseException as error:
                if ending is not None:
                    ending.stopped(self._latest, error)
                raise
            finally:
                self._leave_attempt(record)
            return result

    def _hold_for(self, lease: Lease) -> None:
        """Make `lease` the connection's holder, as the pool leases it."""
        with self._cond:
            self._holder = lease

    def _revoke(self, lease: Lease) -> None:
        """End `lease`'s hold on the connection, as its return does: from then on no request made through it is handed
        to the core, and every one handed over before awaits its answer, so the pool that takes the connection back
        sees each."""
        with self._cond:
            if self._holder is lease:
                self._holder = None

    def _admits(self, via: Lease | None) -> bool:
        """Under `_cond`: whether a request made through the lease `via`, or through none, may be handed to the core."""
        return via is None or self._holder is via

    def _admit(self, via: Lease | None) -> None:
        """Under `_cond`: refuse a request made through a lease that no longer holds the connection; one made through
        none is the connection's own."""
        self._refuse_reporter()
        if not self._admits(via):
            raise lease_released()

    def _refuse_reporter(self) -> None:
        """Under `_cond`: refuse a call the handler of statement answers makes on the connection that is telling it,
        which would wait for frames nobody reads until the handler returns."""
        if self._reporter == threading.get_ident():
            raise InterfaceError(
                "The handler of statement answers cannot use the connection that calls it: note what the answer says, "
                "return, and use the connection afterwards."
            )

    def _leave_attempt(self, record: Attempt | None = None) -> None:
        """Detach the connection from the attempt of a retried transaction running on it, `record` when given and only
        while it is still the connection's: its function returned or raised, or the lease it runs on was given back,
        after which the statements sent on the connection are the next holder's and none of them the attempt's."""
        if record is None or self._attempt is record:
            self._attempt = None

    def batch(
        self,
        statements: Sequence[BatchStatement],
        *,
        timeout: float | None = None,
        cancel: CancelHandle | None = None,
    ) -> list[Outcome]:
        """Run statements as one transaction, pipelined: all commit, or none does, unless a statement commits by itself,
        as a `COMMIT` or a `GRANT` among them does.

        The batch begins a transaction and reads its answer, sends every statement back to back, reads their answers
        in order, and commits once all succeeded. At the first failure it cancels every statement still unanswered,
        reads their answers, rolls back and raises a `BatchError` naming the statement. Past `timeout`, or once
        `cancel` is cancelled, it stops the same way and raises the cancellation. Rows statements answer with are
        counted and dropped. A `COMMIT` that was never answered raises the connection's failure, whose message says that
        the batch may have committed, or, with `report_unknown_commit_outcomes`, a `TransactionOutcomeUnknownError`,
        which names the transaction that `COMMIT` was sent into: the last one a `BEGIN TRANSACTION` among the statements
        began, if one did.

        The statements may end the transaction with a `COMMIT` or a `ROLLBACK` and begin another, or a migration. Each
        that does waits for the answers of those before it, and those behind it wait for its own. Outside a transaction
        the statements go one at a time, since each commits by itself. A batch whose last such statement ended what the
        session held gets no further `COMMIT`. Once such a `COMMIT` succeeded, or a statement outside a transaction,
        whatever stops the batch raises a `BatchError`, whose `outcomes` show what is saved: a cancellation, the failure
        of the last `COMMIT` and a lease given back too. Nothing retries it, and running the batch again would save
        those statements twice. A `COMMIT` among the statements that was never answered always raises the connection's
        failure, since no transaction stands for the whole batch then, also when `timeout` or `cancel` stopped it.

        An interrupt, such as `KeyboardInterrupt`, is raised as it is, though a `COMMIT` may have succeeded or may be
        unanswered.
        """
        return self._batch_on(statements, timeout, cancel, None)

    def _batch_on(
        self,
        statements: Sequence[BatchStatement],
        timeout: float | None,
        cancel: CancelHandle | None,
        lease: Lease | None,
    ) -> list[Outcome]:
        """`batch`, on the connection of `lease` when one is given: given back while the batch runs, the lease
        refuses the statement or the COMMIT the batch would send next, and leaves its ROLLBACK to the pool's reset."""
        if timeout is not None and not timeout > 0:
            raise ValueError("A timeout is a positive number of seconds.")
        try:
            compiled = compile_batch(statements)
            if cancel is not None and cancel.cancelled:
                raise cancelled_before_sending()
        except BaseException as error:
            self._refused_batch(statements, error)
            raise
        deadline = None if timeout is None else time.monotonic() + timeout

        def remaining() -> float | None:
            return None if deadline is None else max(deadline - time.monotonic(), 0.001)

        operation = None if self._telemetry is None else self._telemetry.start_batch([mql for mql, _ in compiled])
        if not compiled:
            if operation is not None:
                operation.end()
            return []
        try:
            outcomes = self._batch(compiled, remaining, deadline, cancel, lease)
        except BaseException as error:
            if operation is not None:
                operation.end(error)
            raise
        if operation is not None:
            operation.end()
        return outcomes

    def _batch(
        self,
        compiled: list[tuple[str, Mapping[str, object] | None]],
        remaining: Callable[[], float | None],
        deadline: float | None,
        cancel: CancelHandle | None,
        lease: Lease | None,
    ) -> list[Outcome]:
        def given_back() -> bool:
            return lease is not None and lease.released

        run = BatchRun([mql for mql, _ in compiled])
        if lease is not None:
            lease._commits_itself = run.commits_itself
        if given_back():
            raise lease_released()
        begun = self._execute(
            begin_statement(None), timeout=remaining(), cancel=cancel, instrument=False, own=True, via=lease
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
                    if run.parted and deadline is not None and time.monotonic() >= deadline:
                        raise batch_cancelled(run.nothing_saved(), timeout=True)
                if given_back():
                    raise lease_released()
                if not piece:
                    break
                with self._cond:
                    self._admit(lease)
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
                    unregister = cancel.register(lambda: self._cancel_all(run.answers))
                self._batch_answers(run)
        except MnemicError as error:
            unregister()
            # A lease given back meanwhile ended the transaction: the pool's reset rolled it back.
            if not given_back() and run.owns(self._session.transaction):
                self._end_transaction(instrument=False, via=lease, migration=True)
            failure = run.failure(error)
            raise failure from failure.__cause__
        except BaseException:
            unregister()
            if not given_back():
                self._abort_batch(run, lease)
            raise
        unregister()
        run.held = self._session.transaction
        try:
            answer, unregister = self._send(
                COMMIT, None, None, remaining(), None, False, own=True, commits=run.held, via=lease
            )
            run.answers.append(answer)
            self._finish(answer, unregister)
        except MnemicError as error:
            failure = run.failure(error)
            if not given_back() and run.owns(self._session.transaction):
                note_rollback(failure, self._end_transaction(instrument=False, via=lease, migration=True))
            raise failure from failure.__cause__
        return run.outcomes

    def _batch_answers(self, run: BatchRun) -> None:
        """Read the answers of the statements sent last, up to the first failure, which cancels the ones behind it."""
        sent = len(run.outcomes)
        for index, answer in enumerate(run.answers[sent:], sent):
            try:
                outcome = self._outcome(answer)
            except MnemicError:
                # What the client cancels behind it decides nothing.
                self._latest = answer
                self._statement_ended(answer)
                self._stop(run.answers[index + 1 :])
                raise
            run.succeeded(outcome)
            self._statement_ended(answer)

    def _statement_ended(self, answer: PendingAnswer) -> None:
        """A statement of a batch ended, or its caller stopped waiting: a pool hears of one that may have committed by
        itself, whose position no answer to the batch's last `COMMIT` tells when the batch fails."""
        self._settled(answer)
        if self._observer is not None and not answer.own and not answer.unsent:
            self._observer.answered(self, answer)

    def _stop(self, answers: list[PendingAnswer]) -> None:
        """Cancel the statements still unanswered and read each answer to its terminal frame."""
        self._cancel_all(answers)
        for answer in answers:
            with contextlib.suppress(MnemicError):
                self._outcome(answer)
            self._statement_ended(answer)

    def _cancel_all(self, answers: list[PendingAnswer]) -> None:
        with self._cond:
            cancelled = [answer for answer in answers if self._session.cancel(answer, CancelReason.REQUESTED)]
        for answer in cancelled:
            self._arm_grace(answer)
        self._flush()

    def _abort_batch(self, run: BatchRun, lease: Lease | None) -> None:
        """A batch interrupted by something other than an answer: cancel the rest and roll back what it may have open,
        without waiting, unless the batch's `lease` was given back, whose pool's reset rolled back. When the ROLLBACK
        could end another thread's transaction, the connection closes instead."""
        shared = False
        with self._cond:
            cancelled = [answer for answer in run.answers if self._session.abandon(answer)]
            boundary = run.boundary
            open_yet = (boundary is not None and not boundary.done) or run.owns(self._session.transaction)
            if open_yet and self._session.usable and self._admits(lease):
                shared = boundary is not None and not self._session.left_alone(boundary)
                if not shared:
                    # Behind the cancelled statements, so it runs once they settled; its answer is read and dropped.
                    self._session.discard(self._session.execute(ROLLBACK, None, None, own=True))
        for answer in cancelled:
            self._arm_grace(answer)
        if shared:
            self.close()
        self._flush()
        for answer in run.answers:
            self._statement_ended(answer)

    def _end_transaction(
        self,
        *,
        instrument: bool = True,
        via: Lease | None = None,
        by_hand: bool = False,
        migration: bool = False,
    ) -> Exception | None:
        """After a failure, roll back the transaction the session still holds, as the session state of the answer read
        last reports it, and return the failure of a ROLLBACK that was written and failed, or `None`. A batch ends a
        `migration` one of its statements began the same way.

        A session that ended before a ROLLBACK was written, its connection closed or a SessionTerminated notice read,
        rolled the transaction back itself: no ROLLBACK is sent then, and none failed. One lost with its connection is
        no failed one either, but of a transaction the application ran `by_hand`, which hears of it. A ROLLBACK
        answered with an error closes the connection, since the session may still hold the transaction and its end rolls
        it back; inside a retried transaction that error is also kept for the attempt's report, which stops the retries.
        A ROLLBACK made through the lease `via` once it was given back is refused unsent, and the connection, which may
        already be the next holder's, is left as it is: the pool's reset rolled the transaction back.
        """
        if self.closed or not self.session_state & (ROLLED_BACK if migration else SessionState.TRANSACTION):
            return None
        try:
            answer, unregister = self._send(ROLLBACK, None, None, None, None, instrument, own=True, via=via)
        except MnemicError:
            if via is not None and via.released:
                return None
            # Refused unwritten: the connection ended first, which rolled the transaction back, or it cannot send the
            # ROLLBACK, and closing it does.
            self.close()
            return None
        try:
            self._finish(answer, unregister)
        except (MnemicError, TimeoutError) as rollback_error:
            if answer.unsent:
                # The connection ended before the ROLLBACK was written: no ROLLBACK failed.
                self.close()
                return None
            attempt = self._attempt
            self.close()
            if went_with_the_session(rollback_error):
                return rollback_error if by_hand and attempt is None else None
            if attempt is not None:
                attempt.rollback_error = rollback_error
            return rollback_error
        return None

    def close(self) -> None:
        """Close the connection; every request still awaiting its answer fails."""
        self._close(None)

    def _close(self, bound: TimeoutError | None) -> None:
        """Close the connection, for the `bound` of the client's that passed, or as the application's own close."""
        if self._closed:
            return
        self._closed = True
        self._heartbeat_stop.set()
        with self._cond:
            self._dispatch(self._session.protocol.close(bound))
            self._cond.notify_all()
        self._close_transport()

    def __enter__(self) -> Self:
        return self

    def __exit__(
        self, kind: type[BaseException] | None, value: BaseException | None, traceback: TracebackType | None
    ) -> None:
        self.close()

    def __del__(self) -> None:
        if not getattr(self, "_transport_closed", True):
            self._heartbeat_stop.set()
            self._close_transport()

    # Internals

    def _authenticate(self, deadline: float | None) -> None:
        address = self._address
        with self._cond:
            answer = self._session.connect(
                address.db_name, address.user or "", address.password, self._session_parameters, self._features
            )
        self._flush()
        try:
            event = self._wait(answer, deadline)
        except TimeoutError as error:
            raise ConnectionFailedError("The server did not answer the Connect in time.") from error
        if not isinstance(event, ConnectOk):
            raise_for(event)

    def _forked(self) -> None:
        """In a child process: let go of the socket and refuse every call, with locks of its own."""
        self._transport_closed = self._closed = True
        self._cond = threading.Condition(threading.Lock())
        self._write_lock = threading.Lock()
        self._heartbeat_stop = threading.Event()
        self._reading = False
        self._reporter = None
        self._held = []
        self._session = Session.inherited()
        self._transport.let_go()

    def _send(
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
        via: Lease | None = None,
        settles: bool = False,
    ) -> tuple[PendingAnswer, Callable[[], None]]:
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
            with self._cond:
                self._admit(via)
                self._session.check_open()
                abandoned = self._session.release_abandoned()
                if subscribe:
                    answer = self._session.subscribe(mql, bound, options)
                else:
                    answer = self._session.execute(mql, bound, options, own=own, commits=commits)
                now = time.monotonic()
                answer.sent_at = now * 1000
                answer.settled_later = settles
                if timeout is not None:
                    answer.deadline = now + timeout
                if not (own and statement is ROLLBACK):
                    self._latest = answer
                attempt = self._attempt
                if attempt is not None:
                    # Under the lock that numbers requests, so the attempt holds its statements in sending order.
                    attempt.sent(answer)
        except BaseException as error:
            if instrument and self._telemetry is not None:
                self._telemetry.failed(mql, error)
            raise
        finally:
            for earlier in abandoned:
                self._arm_grace(earlier)
        if instrument and self._telemetry is not None:
            answer.operation = self._telemetry.start(mql)
        try:
            self._flush()
        except BaseException as error:
            # Interrupted once some of it may have left.
            self._give_up(answer, nothing, error)
            raise
        if cancel is None:
            return answer, nothing
        return answer, cancel.register(lambda: self._cancel(answer, CancelReason.REQUESTED))

    def _outcome(self, answer: PendingAnswer) -> Outcome:
        first = first_answer(answer, self._next(answer))
        if isinstance(first, MqlOk):
            return Outcome.of_mql_ok(first)
        count = 0
        while True:
            item = row_of(answer, self._next(answer))
            if isinstance(item, ResultEnd):
                return Outcome.of_rows(item, count)
            count += 1

    def _give_up(self, answer: PendingAnswer, unregister: Callable[[], None], error: BaseException) -> None:
        """A caller stopped reading an answer, by an exception: cancel what still runs and drop the rest. An interrupt,
        such as `KeyboardInterrupt`, under a statement that may leave the session holding what nobody was told of closes
        the connection, whose end rolls it back."""
        unregister()
        if not isinstance(error, Exception) and self._session.left_open(answer):
            self.close()
        elif not answer.done:
            self._abandon(answer)
        self._settled(answer)

    def _next(self, answer: PendingAnswer) -> Answer | Pong:
        """The next event of a statement's answer, cancelling the statement once its timeout passes."""
        while True:
            deadline = answer.deadline if answer.reason is None else None
            try:
                return self._wait(answer, deadline)
            except TimeoutError:
                if deadline is None:
                    raise
                self._cancel(answer, CancelReason.TIMEOUT)

    def _cancel(self, answer: PendingAnswer, reason: CancelReason) -> None:
        with self._cond:
            if self._held:
                self._dispatch([])
                self._cond.notify_all()
            cancelled = self._session.cancel(answer, reason)
        if cancelled:
            self._arm_grace(answer)
            self._flush()

    def _abandon(self, answer: PendingAnswer) -> None:
        with self._cond:
            cancelled = self._session.abandon(answer)
        if cancelled:
            self._arm_grace(answer)
        self._flush()

    def _arm_grace(self, answer: PendingAnswer) -> None:
        timer = threading.Timer(self._grace, self._grace_expired, args=(answer,))
        timer.daemon = True
        answer.timer = timer
        timer.start()

    def _settled(self, answer: PendingAnswer) -> None:
        """Stop an answer's grace timer once it reached its terminal frame."""
        timer = answer.timer
        if answer.done and isinstance(timer, threading.Timer):
            timer.cancel()
            answer.timer = None

    def _grace_expired(self, answer: PendingAnswer) -> None:
        with self._cond:
            events = self._session.grace_expired(answer)
            if not events:
                return
            self._dispatch(events)
            self._cond.notify_all()
        self._tell_end()
        self._close_transport()

    def _flush(self) -> None:
        with self._write_lock:
            with self._cond:
                data = self._session.protocol.data_to_send()
            if data:
                self._put(data)

    def _put(self, data: bytes) -> None:
        """Send bytes, under the write lock."""
        try:
            self._transport.send(data)
        except (OSError, ssl.SSLError) as error:
            # Without its frames, one of which holds what was sent, a password when it was the Connect.
            with self._cond:
                self._dispatch(self._session.protocol.connection_lost(error.with_traceback(None)))
                self._cond.notify_all()
            self._tell_end()
            self._close_transport()
            return
        self._last_send = time.monotonic()

    def _tell_end(self) -> None:
        """Tell the observer that the connection ended, unless the application closed it."""
        if self._observer is None or self._closed:
            return
        session = self._session
        error = session.terminated.to_exception() if session.terminated is not None else session.protocol.error
        self._observer.ended(self, error or ConnectionLostError("The server closed the connection."))

    def _wait(self, answer: PendingAnswer, deadline: float | None = None) -> Answer | Pong:
        """The next event of an answer, reading frames until it arrives; past `deadline`, `TimeoutError`."""
        self._read_until(lambda: bool(answer.events), deadline)
        with self._cond:
            if answer.events:
                return answer.take()
        raise ConnectionLostError("The connection is closed.")

    def _read_until(self, ready: Callable[[], bool], deadline: float | None) -> None:
        """Read frames, or wait while another thread reads them, until `ready()` holds or the transport closed, which
        fails every request still unanswered first; past `deadline`, `TimeoutError`. `ready` is checked under the
        condition."""
        while True:
            with self._cond:
                if ready():
                    return
                self._refuse_reporter()
                if self._reading or self._transport_closed:
                    if self._transport_closed and not self._reading:
                        return
                    remaining = None if deadline is None else deadline - time.monotonic()
                    if remaining is not None and remaining <= 0:
                        raise TimeoutError
                    self._cond.wait(remaining)
                    continue
                self._reading = True
                self._reads_since = time.monotonic()
            got = self._read_once(deadline)
            self._receive(got)
            if got is None and deadline is not None and time.monotonic() >= deadline:
                with self._cond:
                    if ready():
                        return
                raise TimeoutError

    def _settle(self, record: Attempt) -> None:
        """Wait until the answer of every statement the attempt's function sent reached its terminal frame, the rows
        it left unread included, which stay readable, so the first of their failures in sending order decides
        (`Attempt.settle`); a statement whose timeout passes meanwhile is cancelled, as reading it would."""
        for answer in list(record.started.values()):
            self._await_terminal(answer)
        record.settle()

    def _await_terminal(self, answer: PendingAnswer) -> None:
        """Wait for an answer's terminal frame, leaving its events to its reader, and cancel its statement once its
        timeout passes."""
        while True:
            deadline = answer.deadline if answer.reason is None else None
            try:
                self._read_until(lambda: answer.done, deadline)
            except TimeoutError:
                self._cancel(answer, CancelReason.TIMEOUT)
            else:
                return

    def _wait_feed(self, feed: Feed, deadline: float | None) -> Notification | None:
        """A subscription's next notification, reading frames until one arrives; `None` once it ended."""
        while True:
            with self._cond:
                if feed.events:
                    return feed.events.popleft()
                if feed.ended:
                    return None
                self._refuse_reporter()
                if self._reading or self._transport_closed:
                    if self._transport_closed and not self._reading:
                        feed.finish(feed.end or ConnectionLostError("The connection is closed."))
                        return None
                    remaining = None if deadline is None else deadline - time.monotonic()
                    if remaining is not None and remaining <= 0:
                        raise TimeoutError("No notification arrived in time.")
                    self._cond.wait(remaining)
                    continue
                self._reading = True
                self._reads_since = time.monotonic()
            got = self._read_once(deadline)
            self._receive(got)
            if got is None and deadline is not None and time.monotonic() >= deadline:
                with self._cond:
                    if not feed.ready():
                        raise TimeoutError("No notification arrived in time.")

    def _read_once(self, deadline: float | None) -> bytes | BaseException | None:
        try:
            if deadline is not None and not self._transport.readable(deadline - time.monotonic()):
                return None
            return self._transport.receive()
        except (OSError, ssl.SSLError, ValueError) as error:
            return error

    def _dispatch(self, events: list[Event]) -> bool:
        """Route events to their answers, under the condition; returns whether the transport is to close. Events still
        held for the handler of statement answers go first, so a caller that stops waiting, or the connection's end,
        never waits for a handler that does not return."""
        held, self._held = self._held, []
        for _, waiter, pong in self._session.receive(held + events):
            assert isinstance(waiter, PendingAnswer)
            waiter.events.append(pong)
        return self._session.closed is not None or self._session.terminated is not None

    def _receive(self, got: bytes | BaseException | None) -> None:
        with self._cond:
            protocol = self._session.protocol
            if got is None:
                events: list[Event] = []
            elif isinstance(got, BaseException):
                events = protocol.connection_lost(got)
            elif got:
                self._session.last_received = time.monotonic()
                events = protocol.receive_data(got)
            else:
                events = protocol.receive_eof()
            reports = [event for event in events if isinstance(event, ServerGroup)]
            answers = self._session.answered(events)
            if answers:
                # The handler runs without the condition, and with nobody else reading: no caller sees its answer end
                # before the handler returned, and one that stops waiting takes it at once (`_dispatch`).
                self._held, events = events, []
                self._reporter = threading.get_ident()
        try:
            if reports and self._observer is not None:
                # Of several that came at once only the newest counts.
                self._observer.told(self, reports[-1])
            if answers:
                self._session.report(answers)
        finally:
            self._deliver(events)

    def _deliver(self, events: list[Event]) -> None:
        """Route what was read last to its answers, and let another thread read."""
        with self._cond:
            self._reading = False
            self._reporter = None
            close = self._dispatch(events)
            # A result collected unread is abandoned by whichever thread reads next, so its answer is read to its
            # terminal frame within the grace without waiting for the next statement (the conventions page's
            # cancellation).
            dropped = [] if close else self._session.release_abandoned()
            if not close:
                self._cond.notify_all()
        if close:
            # Whoever keeps the connection knows of its end before the callers do, who may turn to another server.
            self._tell_end()
            with self._cond:
                self._cond.notify_all()
            self._close_transport()
        else:
            for answer in dropped:
                self._arm_grace(answer)
            self._flush()

    def _close_transport(self) -> None:
        with self._cond:
            if self._transport_closed:
                return
            self._transport_closed = True
            self._cond.notify_all()
        with contextlib.suppress(OSError):
            self._transport.close()

    # What a pool asks of a connection

    @property
    def _last_received(self) -> float:
        """When bytes last arrived from the server, on the monotonic clock."""
        return self._session.last_received

    @property
    def _way_out(self) -> float:
        """A mark that grows when bytes leave for the server."""
        return self._transport.way_out

    def _unread(self) -> bool:
        """Whether something waits that nobody reads now: an answer the caller has not taken, or bytes that arrived.
        Never waits, and reads nothing itself, since what it read would wait in memory."""
        with self._cond:
            if self._reading or self._transport_closed:
                return False
            if any(answer.events for answer in self._session.answers.values()):
                return True
        try:
            return self._transport.readable(0)
        except (OSError, ValueError):
            return False

    @property
    def _group_report(self) -> ServerGroup | None:
        """The newest report the server told of its group on this connection, `None` when it told of none."""
        return self._session.protocol.server_group

    def _probe(self, waiter: PendingAnswer, *, behind: bool) -> bool:
        """Send a Ping whose Pong `waiter` will hold, without ever waiting: returns `False` and sends nothing while
        other bytes are on their way out, nor, unless it may go `behind` them, while the server has not confirmed all of
        them, which show by themselves whether it is there."""
        if not self._write_lock.acquire(blocking=False):
            return False
        try:
            with self._cond:
                session = self._session
                if not session.usable or session.protocol.unsent or not self._transport.writable():
                    return False
                if not behind and not self._transport.confirmed():
                    return False
                session.wait_for_pong(session.ping(), waiter)
                data = session.protocol.data_to_send()
            self._put(data)
        finally:
            self._write_lock.release()
        return True

    @property
    def _reusable(self) -> bool:
        """Whether the connection can serve another lease: open, and with request identifiers left."""
        return not self.closed and not self._session.protocol.exhausted

    def _poll(self) -> None:
        """Read what already arrived, without waiting, unless another thread is reading."""
        with self._cond:
            # Notifications piling up unread stop the reading here, so the server waits for the application.
            idle = not self._reading and not self._transport_closed and not self._session.backed_up
            if idle:
                self._reading = True
        if idle:
            got: bytes | BaseException | None = None
            try:
                if self._transport.readable(0):
                    got = self._transport.receive()
            except (OSError, ssl.SSLError, ValueError) as error:
                got = error
            self._receive(got)

    def _beat(self, interval: float) -> None:
        """One heartbeat tick: read what arrived while nothing read, and ping when nothing was sent for a while."""
        self._poll()
        if time.monotonic() - self._last_send >= interval:
            with self._cond:
                if not self._session.usable:
                    return
                self._session.ping()
            self._flush()


def _heartbeat(reference: weakref.ref[Connection], interval: float, stop: threading.Event) -> None:
    tick = max(interval / 2, 1.0)
    while not stop.wait(tick):
        connection = reference()
        if connection is None:
            return
        try:
            connection._beat(interval)
        except (MnemicError, OSError, ssl.SSLError):
            return
        finally:
            del connection


def _resolve(host: str, port: int, timeout: float | None, opening: Opening | None = None) -> list[tuple[Any, ...]]:
    """The addresses a host resolves to, in the resolver's order, within `timeout`.

    `getaddrinfo` takes no timeout, so a name is resolved on a thread of its own that the caller stops waiting for
    once the bound passes; an address needs no resolver.
    """

    def lookup() -> list[tuple[Any, ...]]:
        return list(socket.getaddrinfo(host, port, type=socket.SOCK_STREAM))

    try:
        ipaddress.ip_address(host)
    except ValueError:
        pass
    else:
        return lookup()
    if timeout is None and opening is None:
        return lookup()
    found: list[list[tuple[Any, ...]]] = []
    failed: list[BaseException] = []

    def run() -> None:
        # Whatever the lookup raises is the caller's to raise, as it would be without the thread: one of
        # `OPEN_FAILURES`, which the connection reports as `ConnectionFailedError`, or any other failure as itself.
        try:
            found.append(lookup())
        except BaseException as error:
            failed.append(error)

    resolver = threading.Thread(target=run, name=f"mnemic-resolve-{host}", daemon=True)
    resolver.start()
    if opening is None:
        resolver.join(timeout)
    else:
        deadline = math.inf if timeout is None else time.monotonic() + timeout
        while resolver.is_alive() and time.monotonic() < deadline:
            opening.check()
            resolver.join(_LOOKS_EVERY)
    if resolver.is_alive():
        raise TimeoutError(f"Resolving {host} took longer than the connect timeout.")
    if failed:
        raise failed[0]
    return found[0]


_LOOKS_EVERY: Final = 0.02
"""Seconds after which an opening another thread may end looks whether it did, while it has no socket."""

# How long an attempt that has neither connected nor failed holds the next one back (RFC 8305, section 5).
_ATTEMPT_DELAY: Final = 0.25

# What a non-blocking connect answers while it is under way, on POSIX and on Windows (WSAEWOULDBLOCK).
_CONNECTING: Final = frozenset({errno.EINPROGRESS, errno.EWOULDBLOCK, errno.EALREADY, 10035})


def _interleave(addresses: list[Any]) -> list[Any]:
    """The addresses in the order they are tried (RFC 8305, section 4): the resolver's first address's family first,
    then the families taking turns, each in the resolver's order."""
    if len(addresses) < 2:
        return addresses
    first = [entry for entry in addresses if entry[0] == addresses[0][0]]
    second = [entry for entry in addresses if entry[0] != addresses[0][0]]
    ordered: list[Any] = []
    for index in range(max(len(first), len(second))):
        ordered.extend(group[index] for group in (first, second) if index < len(group))
    return ordered


def _tcp_connect(address: Address, timeout: float | None, opening: Opening | None = None) -> socket.socket:
    """Open the TCP connection: resolve the host and race the addresses it resolves to, IPv6 and IPv4 alike, as RFC 8305
    (Happy Eyeballs v2) has it: the families interleaved, the next attempt started 250 milliseconds after the last or as
    soon as it fails, the first connection kept and every other attempt closed, all within `timeout` together (the
    conventions page's defaults)."""
    deadline = None if timeout is None else time.monotonic() + timeout
    if opening is None:
        resolved = _resolve(address.host, address.port, timeout)
    else:
        resolved = _resolve(address.host, address.port, timeout, opening)
    candidates = _interleave(list(resolved))
    failure: OSError | None = None
    attempts = selectors.DefaultSelector()
    connecting: list[socket.socket] = []
    winner: socket.socket | None = None
    started = 0
    next_start = time.monotonic()
    try:
        while True:
            now = time.monotonic()
            if deadline is not None and now >= deadline:
                raise TimeoutError(f"Connecting to {address.host}:{address.port} took longer than the connect timeout.")
            if started < len(candidates) and (not connecting or now >= next_start):
                family, kind, proto, _, where = candidates[started]
                started += 1
                sock = socket.socket(family, kind, proto)
                sock.setblocking(False)
                code = sock.connect_ex(where)
                if code == 0:
                    winner = sock
                    break
                if code not in _CONNECTING:
                    sock.close()
                    failure = OSError(code, os.strerror(code))
                    next_start = now
                    continue
                attempts.register(sock, selectors.EVENT_WRITE)
                connecting.append(sock)
                next_start = now + _ATTEMPT_DELAY
                continue
            if not connecting:
                break
            bounds = [deadline - now] if deadline is not None else []
            if started < len(candidates):
                bounds.append(next_start - now)
            if opening is not None:
                opening.check()
                bounds.append(_LOOKS_EVERY)
            for key, _ in attempts.select(max(0.0, min(bounds)) if bounds else None):
                ready = key.fileobj
                assert isinstance(ready, socket.socket)
                sock = ready
                attempts.unregister(sock)
                connecting.remove(sock)
                code = sock.getsockopt(socket.SOL_SOCKET, socket.SO_ERROR)
                if code == 0:
                    winner = sock
                    break
                sock.close()
                failure = OSError(code, os.strerror(code))
                # A failed attempt starts the next at once.
                next_start = time.monotonic()
            if winner is not None:
                break
    finally:
        for sock in connecting:
            sock.close()
        attempts.close()
    if winner is None:
        raise failure or OSError(f"{address.host} resolves to no address.")
    winner.setblocking(True)
    return winner


def _open_transport(
    address: Address, tls: TlsOptions, connect_timeout: float | None, opening: Opening | None = None
) -> _Transport:
    """Open the TCP connection within `connect_timeout`, then, for `tcps://`, the TLS handshake within its own bound."""
    context = build_context(tls) if address.tls else None
    try:
        if opening is None:
            sock = _tcp_connect(address, connect_timeout)
        else:
            sock = _tcp_connect(address, opening.left(connect_timeout), opening)
    except OPEN_FAILURES as error:
        raise ConnectionFailedError(f"Could not connect to {address.host}:{address.port}: {error}") from error
    try:
        _configure(sock)
        if opening is not None:
            opening.goes_on(sock)
        if context is None:
            sock.settimeout(None)
            return _SocketTransport(sock)
        transport = _TlsTransport(sock, context, tls.server_name or address.host)
        bound = tls.handshake_timeout if opening is None else opening.left(tls.handshake_timeout)
        transport.handshake(time.monotonic() + (bound or tls.handshake_timeout))
        verify_peer(transport.peer_certificate(), tls)
        sock.settimeout(None)
        return transport
    except (OSError, ssl.SSLError) as error:
        sock.close()
        failed = ConnectionFailedError(f"The TLS handshake with {address.host}:{address.port} failed: {error}")
        failed.untrusted_certificate = isinstance(error, ssl.SSLCertVerificationError)
        raise failed from error
    except BaseException:
        sock.close()
        raise


def _configure(sock: socket.socket) -> None:
    sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    sock.setsockopt(socket.SOL_SOCKET, socket.SO_KEEPALIVE, 1)


connect = Connection.connect
"""Open a `Connection` from a `tcps://` or `tcp://` URL."""
