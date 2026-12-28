# SPDX-License-Identifier: Apache-2.0
"""OpenTelemetry instrumentation, active only when `opentelemetry-api` is installed (the `mnemic[otel]` extra).

Each statement, and each batch as one operation, is a client span and a `db.client.operation.duration` measurement,
named and attributed as the conventions page's telemetry section lists, by the database client semantic conventions
1.45.0: `db.system.name` is `mnemic`, `db.namespace` the bound database, `db.operation.name` the statement's leading
keyword as written, and `server.address` and `server.port` the server. `db.query.text` is recorded only when a
connection asks for it. A failure sets `error.type` to the server's error class and code, `Conflict/TX_CONFLICT_FWW`,
or to one of the page's client values, and `db.response.status_code` to the code of an error the server answered. A
pool records the `db.client.connection.*` metrics, and the `mnemic.client.*` ones of its servers. The instrumentation
scope is the package, `mnemic`, at its release.

Without the API nothing here is imported or called: a connection holds `None` and checks it once per statement.
"""

from __future__ import annotations

import asyncio
import re
import time
from collections.abc import Sequence
from functools import cache
from typing import Any, Final

from mnemic._client import GraceExpired
from mnemic._lexer import leading_word
from mnemic._url import Address
from mnemic._version import __version__
from mnemic.errors import (
    BatchError,
    ConnectionClosedError,
    ConnectionLostError,
    InterfaceError,
    NoServerError,
    PoolExhaustedError,
    ProtocolError,
    ServerError,
    TransactionOutcomeUnknownError,
    TransportError,
)
from mnemic.protocol.schema import is_blank

try:
    from opentelemetry import metrics as _metrics
    from opentelemetry import trace as _trace
except ImportError:
    AVAILABLE = False
else:
    AVAILABLE = True

__all__ = ["AVAILABLE", "Instrumentation", "Operation", "PoolInstrumentation"]

_NAME: Final = "mnemic"
"""The instrumentation scope: the package's name as PyPI lists it, with `__version__` as the scope's version."""
_WORD: Final = re.compile(r"[A-Za-z_]+")
DURATION_BUCKETS: Final = (0.001, 0.005, 0.01, 0.05, 0.1, 0.5, 1.0, 5.0, 10.0)
"""The bucket boundaries the conventions advise for database operation durations, in seconds."""


def operation_name(mql: str) -> str | None:
    """The statement's leading keyword as the statement writes it, in its own case: the run of ASCII letters and `_`
    its leading word begins with, as the lexer reads that word, or `None` when it begins with no such word."""
    word = leading_word(mql)
    match = None if word is None else _WORD.match(word)
    return match.group() if match else None


BATCH_OPERATION: Final = "BATCH"
"""The operation name of an empty batch, and of a batch whose statements begin with different keywords."""


def batch_operation_name(statements: Sequence[str]) -> str:
    """`BATCH` and the keyword every statement of the batch begins with, matched in case too, or `BATCH` alone when
    their keywords differ, one has none, or the batch is empty."""
    names = {operation_name(mql) for mql in statements}
    if len(names) == 1:
        (name,) = names
        if name is not None:
            return f"{BATCH_OPERATION} {name}"
    return BATCH_OPERATION


def batch_text(statements: Sequence[str]) -> str | None:
    """A batch's `db.query.text`: the text all its statements have, or their texts joined by `; `; none when empty."""
    if not statements:
        return None
    if all(mql == statements[0] for mql in statements):
        return statements[0]
    return "; ".join(statements)


def error_type(error: BaseException, *, sent: bool = True) -> str:
    """A failure's `error.type`: `<Class>/<CODE>` for an error the server answered, otherwise the conventions page's
    client value for it, the same in every language.

    A statement the client refused before sending it, one that was not `sent`, is `Refused` when it was refused for what
    it holds, for a limit or on a handle the application finished, such as a pool it closed. One refused because its
    connection had already ended, one the end kept from being written included, reports that end, as the
    `ConnectionClosedError` it failed with carries it (`ended_as`), and so does a sent one its connection's close cut
    short, and one of unknown outcome because its answer never came; the SessionTerminated error of a terminated session
    is the notice's class and code.
    """
    if isinstance(error, BatchError):
        return error_type(error.error, sent=sent)
    if isinstance(error, TransactionOutcomeUnknownError) and not error.answered and error.__cause__ is not None:
        # The server answered nothing: the failure is the connection's.
        return error_type(error.__cause__, sent=sent)
    if isinstance(error, ServerError):
        if isinstance(error.__cause__, ServerError) and error.__cause__.answered:
            # A cancellation the server answered with another class, such as a drain's `Transient`, is that error here.
            return error_type(error.__cause__, sent=sent)
        if error.answered:
            return f"{error.error_class.mql_name}/{error.code}"
        return "Timeout" if isinstance(error, TimeoutError) else "Cancelled"
    if isinstance(error, asyncio.CancelledError):
        return "Cancelled"
    if isinstance(error, ConnectionLostError):
        return "Timeout" if isinstance(error.__cause__, GraceExpired) else "ConnectionFailed"
    if isinstance(error, TransportError):
        return "Timeout" if isinstance(error.__cause__, TimeoutError) else "ConnectionFailed"
    if isinstance(error, TimeoutError):
        return "Timeout"
    if isinstance(error, ProtocolError):
        return "ProtocolFault"
    if isinstance(error, PoolExhaustedError):
        return "PoolExhausted"
    if isinstance(error, NoServerError):
        return "NoServer"
    if isinstance(error, ConnectionClosedError):
        return ended_as(error.__cause__)
    if isinstance(error, InterfaceError):
        return "_OTHER" if sent else "Refused"
    if isinstance(error, (TypeError, ValueError)):
        return "Refused"
    return "_OTHER"


def ended_as(end: BaseException | None) -> str:
    """The `error.type` of a request a connection's end failed or kept from being sent, by that end, which caused its
    `ConnectionClosedError`: `ProtocolFault` after a fault, `Timeout` after the client closed the connection because one
    of its bounds passed, the cancellation grace included, and `ConnectionFailed` after any other end, the server's
    stream ending, the transport failing, a reset the server refused, the rows a cancelled request held passing their
    bound or the application's close."""
    if isinstance(end, ProtocolError):
        return "ProtocolFault"
    if isinstance(end, ConnectionLostError):
        return "Timeout" if isinstance(end.__cause__, GraceExpired) else "ConnectionFailed"
    if isinstance(end, TimeoutError):
        return "Timeout"
    return "ConnectionFailed"


def _server_attributes(address: Address) -> dict[str, Any]:
    attributes: dict[str, Any] = {"db.system.name": "mnemic"}
    if not is_blank(address.db_name):
        attributes["db.namespace"] = address.db_name
    attributes["server.address"] = address.host
    attributes["server.port"] = address.port
    return attributes


@cache
def _operation_instruments() -> Any:
    meter = _metrics.get_meter(_NAME, __version__)
    return meter.create_histogram(
        "db.client.operation.duration",
        unit="s",
        description="Duration of database client operations.",
        explicit_bucket_boundaries_advisory=list(DURATION_BUCKETS),
    )


class Operation:
    """One operation in flight: its span, and its duration when it ends."""

    __slots__ = ("_attributes", "_ended", "_span", "_started")

    def __init__(self, span: Any, attributes: dict[str, Any]) -> None:
        self._span = span
        self._attributes = attributes
        self._started = time.perf_counter()
        self._ended = False

    def end(self, error: BaseException | None = None, *, sent: bool = True) -> None:
        """End the operation, which failed with `error` unless it is `None`, of a statement that was `sent` or not."""
        if self._ended:
            return
        self._ended = True
        attributes = dict(self._attributes)
        if error is not None:
            kind = error_type(error, sent=sent)
            attributes["error.type"] = kind
            self._span.set_attribute("error.type", kind)
            answered = error.error if isinstance(error, BatchError) else error
            if isinstance(answered, ServerError) and answered.answered:
                attributes["db.response.status_code"] = answered.code
                self._span.set_attribute("db.response.status_code", answered.code)
            self._span.set_status(_trace.Status(_trace.StatusCode.ERROR, str(error)))
        self._span.end()
        _operation_instruments().record(time.perf_counter() - self._started, attributes)


class Instrumentation:
    """The instrumentation of one connection's operations."""

    __slots__ = ("_base", "_capture_text", "_target", "_tracer")

    def __init__(self, address: Address, capture_text: bool) -> None:
        self._tracer = _trace.get_tracer(_NAME, __version__)
        self._capture_text = capture_text
        self._base = _server_attributes(address)
        # On a server-level connection the target is the server as a URL's authority writes it, an IPv6 address in
        # brackets, while `server.address` keeps the host without them.
        host = f"[{address.host}]" if ":" in address.host else address.host
        self._target = address.db_name if not is_blank(address.db_name) else f"{host}:{address.port}"

    def start(self, mql: str | None) -> Operation:
        """The operation of one statement; `None` for a statement refused before its text could be built."""
        return self._start(None if mql is None else operation_name(mql), None, mql)

    def start_batch(self, statements: Sequence[str]) -> Operation:
        """The operation of a batch: one operation of its size, or the statement itself when it holds one."""
        if len(statements) == 1:
            return self.start(statements[0])
        return self._start(batch_operation_name(statements), len(statements), batch_text(statements))

    def failed(self, mql: str | None, error: BaseException) -> None:
        """Record a statement that failed before it was sent, refused, withdrawn or never given a connection."""
        self.start(mql).end(error, sent=False)

    def failed_batch(self, statements: Sequence[str], error: BaseException) -> None:
        """Record a batch that failed before any of it was sent."""
        self.start_batch(statements).end(error, sent=False)

    def _start(self, operation: str | None, batch_size: int | None, text: str | None) -> Operation:
        attributes = dict(self._base)
        if operation is not None:
            attributes["db.operation.name"] = operation
        span_attributes = dict(attributes)
        if batch_size is not None:
            span_attributes["db.operation.batch.size"] = batch_size
        if self._capture_text and text is not None:
            span_attributes["db.query.text"] = text
        name = f"{operation} {self._target}" if operation else self._target
        span = self._tracer.start_span(name, kind=_trace.SpanKind.CLIENT, attributes=span_attributes)
        return Operation(span, attributes)


@cache
def _pool_instruments() -> dict[str, Any]:
    meter = _metrics.get_meter(_NAME, __version__)
    buckets = list(DURATION_BUCKETS)
    return {
        "count": meter.create_up_down_counter(
            "db.client.connection.count", unit="{connection}", description="Connections in each state."
        ),
        "limit": meter.create_up_down_counter(
            "db.client.connection.limit", unit="{connection}", description="The most connections the pool allows."
        ),
        "pending": meter.create_up_down_counter(
            "db.client.connection.pending_requests",
            unit="{request}",
            description="Acquires waiting for a connection.",
        ),
        "timeouts": meter.create_counter(
            "db.client.connection.timeouts", unit="{timeout}", description="Acquires that timed out."
        ),
        "create_time": meter.create_histogram(
            "db.client.connection.create_time",
            unit="s",
            description="Time to open a connection.",
            explicit_bucket_boundaries_advisory=buckets,
        ),
        "wait_time": meter.create_histogram(
            "db.client.connection.wait_time",
            unit="s",
            description="Time an acquire took.",
            explicit_bucket_boundaries_advisory=buckets,
        ),
        "use_time": meter.create_histogram(
            "db.client.connection.use_time",
            unit="s",
            description="Time a lease held its connection.",
            explicit_bucket_boundaries_advisory=buckets,
        ),
        "server_wait_time": meter.create_histogram(
            "mnemic.client.server.wait_time",
            unit="s",
            description="Time a call waited until a server fitted it.",
            explicit_bucket_boundaries_advisory=buckets,
        ),
        "moves": meter.create_counter(
            "mnemic.client.server.moves",
            unit="{move}",
            description="Times a call went on at another server than its attempt before.",
        ),
        "writable_changes": meter.create_counter(
            "mnemic.client.server.writable_changes",
            unit="{change}",
            description="Times a pool saw another server take over the writes.",
        ),
        "unknown_outcomes": meter.create_counter(
            "mnemic.client.unknown_outcomes",
            unit="{call}",
            description="Calls that failed without anybody knowing whether their work took effect.",
        ),
    }


_SYSTEM: Final = {"db.system.name": "mnemic"}
"""What every metric of a pool's servers carries. None names a server or a database: a group's servers come and go, and
each address would be a series of its own."""


class PoolInstrumentation:
    """The metrics of one pool: of its connections, and of its servers."""

    __slots__ = ("_idle", "_instruments", "_pool", "_used")

    def __init__(self, name: str, max_size: int, address: Address) -> None:
        self._instruments = _pool_instruments()
        self._pool = {"db.client.connection.pool.name": name, **_server_attributes(address)}
        self._idle = {**self._pool, "db.client.connection.state": "idle"}
        self._used = {**self._pool, "db.client.connection.state": "used"}
        self._instruments["limit"].add(max_size, self._pool)
        self._instruments["count"].add(0, self._idle)
        self._instruments["count"].add(0, self._used)

    def idle(self, delta: int) -> None:
        self._instruments["count"].add(delta, self._idle)

    def used(self, delta: int) -> None:
        self._instruments["count"].add(delta, self._used)

    def pending(self, delta: int) -> None:
        self._instruments["pending"].add(delta, self._pool)

    def timed_out(self) -> None:
        self._instruments["timeouts"].add(1, self._pool)

    def created(self, seconds: float) -> None:
        self._instruments["create_time"].record(seconds, self._pool)

    def waited(self, seconds: float) -> None:
        self._instruments["wait_time"].record(seconds, self._pool)

    def held(self, seconds: float) -> None:
        self._instruments["use_time"].record(seconds, self._pool)

    def closed(self, max_size: int) -> None:
        self._instruments["limit"].add(-max_size, self._pool)

    def chose(self, seconds: float, reads: bool, error: NoServerError | None = None) -> None:
        """A call that `reads` or writes waited so long until a server fitted it, or until it failed since none did."""
        attributes = {**_SYSTEM, "mnemic.client.access": "read" if reads else "write"}
        if error is not None:
            attributes["error.type"] = error_type(error)
        self._instruments["server_wait_time"].record(seconds, attributes)

    def moved(self) -> None:
        self._instruments["moves"].add(1, _SYSTEM)

    def writable_changed(self) -> None:
        self._instruments["writable_changes"].add(1, _SYSTEM)

    def failed(self, error: BaseException) -> None:
        """A call of the pool failed with `error`."""
        if isinstance(error, BatchError):
            error = error.error
        if isinstance(error, TransactionOutcomeUnknownError):
            self._instruments["unknown_outcomes"].add(1, _SYSTEM)
