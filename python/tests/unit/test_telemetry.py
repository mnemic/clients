# SPDX-License-Identifier: Apache-2.0
"""OpenTelemetry: client spans and the operation-duration metric of the database semantic conventions, the pool's
connection metrics, `db.query.text` only when asked for, and nothing at all when `opentelemetry-api` is absent."""

from __future__ import annotations

import asyncio
import subprocess
import sys
from collections.abc import Awaitable, Callable, Iterator
from typing import Any, Final

import pytest
from opentelemetry import metrics, trace
from opentelemetry.sdk.metrics import MeterProvider
from opentelemetry.sdk.metrics.export import InMemoryMetricReader
from opentelemetry.sdk.trace import ReadableSpan, TracerProvider
from opentelemetry.sdk.trace.export import SimpleSpanProcessor
from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter

import mnemic
from mnemic import _telemetry
from mnemic._client import GraceExpired
from mnemic._transaction import reports_the_end
from mnemic._url import parse_url
from mnemic.protocol.frames import frame
from support import harness
from support.fake_engine import FakeEngine
from support.harness import Scenario

_SPANS = InMemorySpanExporter()
_METRICS = InMemoryMetricReader()


def _install() -> None:
    provider = TracerProvider()
    provider.add_span_processor(SimpleSpanProcessor(_SPANS))
    trace.set_tracer_provider(provider)
    metrics.set_meter_provider(MeterProvider(metric_readers=[_METRICS]))


_install()


@pytest.fixture
def engine() -> Iterator[FakeEngine]:
    with FakeEngine() as running:
        _SPANS.clear()
        _METRICS.collect()
        yield running


def _spans() -> list[ReadableSpan]:
    return [span for span in _SPANS.get_finished_spans() if span.attributes and "db.system.name" in span.attributes]


def _points(name: str) -> list[Any]:
    data = _METRICS.get_metrics_data()
    found: list[Any] = []
    for resource in data.resource_metrics if data else []:
        for scope in resource.scope_metrics:
            for metric in scope.metrics:
                if metric.name == name:
                    found.extend(metric.data.data_points)
    return found


def test_a_statement_is_a_client_span_with_the_database_attributes(engine: FakeEngine) -> None:
    with mnemic.connect(engine.url, heartbeat_interval=None) as connection:
        connection.execute("INSERT INTO [Shop].[Orders] ([Id]: @id)", {"id": 1})
    (span,) = _spans()
    assert span.kind is trace.SpanKind.CLIENT
    assert span.name == "INSERT shop"
    attributes = dict(span.attributes or {})
    assert attributes == {
        "db.system.name": "mnemic",
        "db.namespace": "shop",
        "db.operation.name": "INSERT",
        "server.address": "127.0.0.1",
        "server.port": engine.port,
    }


def test_query_text_is_recorded_only_when_asked_for(engine: FakeEngine) -> None:
    with mnemic.connect(engine.url, heartbeat_interval=None, trace_query_text=True) as connection:
        connection.execute("FROM [Shop].[Orders] WHERE [Id] = @id", {"id": 1})
    (span,) = _spans()
    assert (span.attributes or {})["db.query.text"] == "FROM [Shop].[Orders] WHERE [Id] = @id"


def test_a_failed_statement_records_its_error(engine: FakeEngine) -> None:
    with mnemic.connect(engine.url, heartbeat_interval=None) as connection, pytest.raises(mnemic.UserError):
        connection.execute("FAIL USER UNIQUE_VIOLATION")
    (span,) = _spans()
    assert span.status.status_code is trace.StatusCode.ERROR
    attributes = span.attributes or {}
    assert attributes["error.type"] == "User/UNIQUE_VIOLATION"
    assert attributes["db.response.status_code"] == "UNIQUE_VIOLATION"


def test_a_query_span_lasts_until_its_rows_ran_out(engine: FakeEngine) -> None:
    with mnemic.connect(engine.url, heartbeat_interval=None) as connection:
        rows = connection.query("ROWS 3")
        next(rows)
        assert _spans() == []
        assert len(list(rows)) == 2
    (span,) = _spans()
    assert (span.attributes or {})["db.operation.name"] == "ROWS"


def _attributes(span: ReadableSpan) -> dict[str, Any]:
    return dict(span.attributes or {})


def test_a_batch_of_one_keyword_is_that_keywords_batch(engine: FakeEngine) -> None:
    with mnemic.connect(engine.url, heartbeat_interval=None, trace_query_text=True) as connection:
        connection.batch(["INSERT A", "INSERT B", "INSERT C"])
    (span,) = _spans()
    assert span.name == "BATCH INSERT shop"
    attributes = _attributes(span)
    assert attributes["db.operation.name"] == "BATCH INSERT"
    assert attributes["db.operation.batch.size"] == 3
    assert attributes["db.query.text"] == "INSERT A; INSERT B; INSERT C"


@pytest.mark.parametrize(
    "statements",
    [
        pytest.param(["UPDATE A", "INSERT B"], id="different-keywords"),
        pytest.param(["insert A", "INSERT B"], id="different-case"),
        pytest.param(["INSERT A", "(1)"], id="one-without-a-keyword"),
    ],
)
def test_a_batch_of_mixed_keywords_is_a_batch(engine: FakeEngine, statements: list[str]) -> None:
    with mnemic.connect(engine.url, heartbeat_interval=None) as connection:
        connection.batch(statements)
    (span,) = _spans()
    assert (span.name, _attributes(span)["db.operation.name"]) == ("BATCH shop", "BATCH")
    assert _attributes(span)["db.operation.batch.size"] == 2


def test_a_batch_of_one_statement_is_reported_as_that_statement(engine: FakeEngine) -> None:
    with mnemic.connect(engine.url, heartbeat_interval=None) as connection:
        connection.batch(["UPDATE A"])
    (span,) = _spans()
    assert (span.name, _attributes(span)["db.operation.name"]) == ("UPDATE shop", "UPDATE")
    assert "db.operation.batch.size" not in _attributes(span)


def test_a_batch_of_one_text_records_that_text(engine: FakeEngine) -> None:
    with mnemic.connect(engine.url, heartbeat_interval=None, trace_query_text=True) as connection:
        connection.batch([("INSERT @x", {"x": 1}), ("INSERT @x", {"x": 2})])
    (span,) = _spans()
    assert _attributes(span)["db.query.text"] == "INSERT @x"


def test_an_empty_batch_sends_nothing_and_is_a_batch_of_size_zero(engine: FakeEngine) -> None:
    with mnemic.connect(engine.url, heartbeat_interval=None, trace_query_text=True) as connection:
        assert connection.batch([]) == []
    assert engine.log.texts() == []
    (span,) = _spans()
    assert span.name == "BATCH shop"
    attributes = _attributes(span)
    assert attributes["db.operation.name"] == "BATCH"
    assert attributes["db.operation.batch.size"] == 0
    assert "db.query.text" not in attributes


def test_the_batch_size_is_on_the_span_only(engine: FakeEngine) -> None:
    with mnemic.connect(engine.url, heartbeat_interval=None) as connection:
        connection.batch(["INSERT A", "INSERT B"])
        connection.batch([])
    points = [
        point
        for point in _points("db.client.operation.duration")
        if str(point.attributes.get("db.operation.name")).startswith("BATCH")
    ]
    assert {"BATCH INSERT", "BATCH"} <= {point.attributes["db.operation.name"] for point in points}
    assert all("db.operation.batch.size" not in point.attributes for point in points)


def test_a_server_level_connection_names_its_spans_by_the_server(engine: FakeEngine) -> None:
    with mnemic.connect(engine.url.rsplit("/", 1)[0] + "/", heartbeat_interval=None) as connection:
        connection.execute("LIST DATABASE")
        connection.execute("(1)")
    first, second = _spans()
    assert first.name == f"LIST 127.0.0.1:{engine.port}"
    assert second.name == f"127.0.0.1:{engine.port}"
    assert "db.namespace" not in _attributes(first)


def test_a_server_level_span_writes_an_ipv6_server_in_brackets() -> None:
    _SPANS.clear()
    instrumentation = _telemetry.Instrumentation(parse_url("tcp://sa:pw@[::1]:5150/"), capture_text=False)
    instrumentation.start("LIST DATABASE").end()
    (span,) = _spans()
    assert span.name == "LIST [::1]:5150"
    assert _attributes(span)["server.address"] == "::1"


@pytest.mark.parametrize(
    ("mql", "name"),
    [
        ("insert A", "insert"),
        ("  Rows 3", "Rows"),
        ("FROM[A].[B]", "FROM"),
        ("from1", "from"),
        ("CREATE_INDEX x", "CREATE_INDEX"),
        ("_x", "_x"),
        ("-- a note\nFROM [A].[B]", "FROM"),
        ("--\r\n  BEGIN", "BEGIN"),
        ("/* a /* nested */ comment */ UPDATE x", "UPDATE"),
        ("/**/-- x\n/* y */DELETE", "DELETE"),
        pytest.param(" \t\n\v\f\rSET x", "SET", id="past the six characters MQL skips"),
        pytest.param("\u3000\u2028\u0085\u00a0SET x", None, id="other white space begins no word"),
        pytest.param("\u00a0SET x", None, id="a no-break space begins no word"),
        pytest.param("-- a\n\u3000SET x", None, id="an ideographic space after a comment begins no word"),
        pytest.param("SUBSCRIBE1 TO x", "SUBSCRIBE", id="the letters and underscores of the word"),
        pytest.param("1FROM", None, id="a digit begins no word"),
        ("(1)", None),
        ("", None),
        ("   ", None),
        ("-- only a comment", None),
        ("/* never closed FROM", None),
        ("/* a /* b */ FROM", None),
        ("\u001cFROM", None),
        ("\u200bFROM", None),
        ("\ufeffFROM", None),
        ("\u00e9t\u00e9", None),
        ("[x] FROM", None),
    ],
)
def test_the_operation_name_is_the_leading_keyword_as_written(mql: str, name: str | None) -> None:
    assert _telemetry.operation_name(mql) == name


def _client_made(kind: type[mnemic.ServerError]) -> mnemic.ServerError:
    return kind("Settled by the client.", error_class=mnemic.ErrorClass.CANCELLATION, code="CANCELLED", answered=False)


def _lost_by(cause: BaseException) -> mnemic.ConnectionLostError:
    lost = mnemic.ConnectionLostError("The connection ended.")
    lost.__cause__ = cause
    return lost


def _failed_by(cause: BaseException) -> mnemic.ConnectionFailedError:
    failed = mnemic.ConnectionFailedError("The connection could not be opened.")
    failed.__cause__ = cause
    return failed


def _conflict() -> mnemic.ConflictError:
    return mnemic.ConflictError("Another wrote first.", error_class=mnemic.ErrorClass.CONFLICT, code="TX_CONFLICT_FWW")


@pytest.mark.parametrize(
    ("error", "kind"),
    [
        pytest.param(_conflict(), "Conflict/TX_CONFLICT_FWW", id="server-error"),
        pytest.param(
            mnemic.CancellationError("Cancelled.", error_class=mnemic.ErrorClass.CANCELLATION, code="CANCELLED"),
            "Cancellation/CANCELLED",
            id="server-cancellation",
        ),
        pytest.param(
            mnemic.RequestTimeoutError("Cancelled.", error_class=mnemic.ErrorClass.CANCELLATION, code="CANCELLED"),
            "Cancellation/CANCELLED",
            id="server-cancellation-of-a-timeout",
        ),
        pytest.param(
            mnemic.SessionTerminatedError(
                "Ended.", error_class=mnemic.ErrorClass.CANCELLATION, code="SESSION_TERMINATED"
            ),
            "Cancellation/SESSION_TERMINATED",
            id="session-terminated",
        ),
        pytest.param(_client_made(mnemic.CancellationError), "Cancelled", id="client-cancellation"),
        pytest.param(_client_made(mnemic.RequestTimeoutError), "Timeout", id="client-timeout"),
        pytest.param(asyncio.CancelledError(), "Cancelled", id="task-cancelled"),
        pytest.param(TimeoutError("No Pong."), "Timeout", id="probe-or-reset"),
        pytest.param(_failed_by(TimeoutError("timed out")), "Timeout", id="opening-timed-out"),
        pytest.param(_lost_by(GraceExpired("The grace ran out.")), "Timeout", id="grace"),
        pytest.param(_failed_by(OSError("refused")), "ConnectionFailed", id="opening-failed"),
        pytest.param(mnemic.ConnectionFailedError("No certificate."), "ConnectionFailed", id="tls-failed"),
        pytest.param(_lost_by(OSError("reset")), "ConnectionFailed", id="lost"),
        pytest.param(_lost_by(TimeoutError("read timed out")), "ConnectionFailed", id="lost-by-a-socket-timeout"),
        pytest.param(mnemic.ConnectionLostError("Closed."), "ConnectionFailed", id="end-of-stream"),
        pytest.param(mnemic.ProtocolError("Malformed."), "ProtocolFault", id="protocol-fault"),
        pytest.param(
            mnemic.PoolExhaustedError("Exhausted.", host="h", port=1, db_name="d", max_size=1, waited=0.1),
            "PoolExhausted",
            id="pool-exhausted",
        ),
        pytest.param(ValueError("A lone surrogate."), "Refused", id="value"),
        pytest.param(TypeError("Not a mapping."), "Refused", id="type"),
        pytest.param(
            mnemic.BatchError("Statement 1 failed.", index=1, outcomes=(), error=_conflict()),
            "Conflict/TX_CONFLICT_FWW",
            id="batch-statement",
        ),
        pytest.param(mnemic.InterfaceError("The connection is closed."), "_OTHER", id="interface"),
        pytest.param(RuntimeError("Something else."), "_OTHER", id="other"),
    ],
)
def test_error_type_uses_the_conventions_vocabulary(error: BaseException, kind: str) -> None:
    assert _telemetry.error_type(error) == kind


def _core_end_of_stream(scenario: Scenario) -> None:
    scenario.events.extend(scenario.protocol.receive_eof())


def _core_transport_failed(scenario: Scenario) -> None:
    scenario.events.extend(scenario.protocol.connection_lost(ConnectionResetError("reset")))


def _core_rows_past_their_bound(scenario: Scenario) -> None:
    scenario.events.extend(scenario.protocol.connection_lost(ConnectionAbortedError("too many rows held")))


def _core_grace(scenario: Scenario) -> None:
    scenario.events.extend(scenario.protocol.connection_lost(GraceExpired("The grace ran out.")))


def _core_fault(scenario: Scenario) -> None:
    scenario.events.extend(scenario.protocol.receive_data(frame(0x99, b"")))


def _core_terminated_and_its_stream_ended(scenario: Scenario) -> None:
    scenario.events.extend(scenario.protocol.receive_data(harness.session_terminated()))
    scenario.events.extend(scenario.protocol.receive_eof())


def _core_terminated_and_transport_failed(scenario: Scenario) -> None:
    scenario.events.extend(scenario.protocol.receive_data(harness.session_terminated()))
    scenario.events.extend(scenario.protocol.connection_lost(ConnectionResetError("reset")))


def _core_terminated_and_a_frame_after(scenario: Scenario) -> None:
    scenario.events.extend(scenario.protocol.receive_data(harness.session_terminated() + harness.schema_changed(1)))


def _core_terminated_and_closed(scenario: Scenario) -> None:
    scenario.events.extend(scenario.protocol.receive_data(harness.session_terminated()))
    scenario.events.extend(scenario.protocol.close())


def _core_closed(scenario: Scenario) -> None:
    scenario.events.extend(scenario.protocol.close())


def _core_closed_for_a_bound(scenario: Scenario) -> None:
    scenario.events.extend(scenario.protocol.close(TimeoutError("The reset was not answered in time.")))


def _core_reset_refused(scenario: Scenario) -> int:
    reset = scenario.protocol.reset_session()
    scenario.written()
    queued = scenario.execute()
    refusal = harness.error(reset, "RESET_FAILED", error_class=mnemic.ErrorClass.INTERNAL)
    scenario.events.extend(scenario.protocol.receive_data(refusal))
    return queued


def _queued(end: Callable[[Scenario], None]) -> Callable[[Scenario], int]:
    """The end, after a request was queued and before it was written; returns that request."""

    def run(scenario: Scenario) -> int:
        queued = scenario.execute()
        end(scenario)
        return queued

    return run


_ENDS: Final = [
    pytest.param(_queued(_core_closed), "ConnectionFailed", id="application-close"),
    pytest.param(_queued(_core_end_of_stream), "ConnectionFailed", id="server-stream-end"),
    pytest.param(_queued(_core_transport_failed), "ConnectionFailed", id="transport-failed"),
    pytest.param(_queued(_core_rows_past_their_bound), "ConnectionFailed", id="rows-held-past-their-bound"),
    pytest.param(_core_reset_refused, "ConnectionFailed", id="reset-refused"),
    pytest.param(_queued(_core_fault), "ProtocolFault", id="protocol-fault"),
    pytest.param(
        _queued(_core_terminated_and_its_stream_ended), "Cancellation/SESSION_TERMINATED", id="terminated-stream-end"
    ),
    pytest.param(_queued(_core_terminated_and_closed), "Cancellation/SESSION_TERMINATED", id="terminated-then-closed"),
    pytest.param(
        _queued(_core_terminated_and_transport_failed), "Cancellation/SESSION_TERMINATED", id="terminated-then-lost"
    ),
    pytest.param(
        _queued(_core_terminated_and_a_frame_after), "Cancellation/SESSION_TERMINATED", id="terminated-then-a-frame"
    ),
    pytest.param(_queued(_core_grace), "Timeout", id="cancellation-grace"),
    pytest.param(_queued(_core_closed_for_a_bound), "Timeout", id="closed-for-a-bound"),
]


@pytest.mark.parametrize(("end", "kind"), _ENDS)
def test_a_request_the_connections_end_refused_reports_that_end(end: Callable[[Scenario], int], kind: str) -> None:
    """A request refused because the connection had ended, one the end kept from being written and one sent after it
    alike, reports that end, as the conventions page's telemetry says: whatever the client refused it with carries the
    end it refused it for."""
    scenario = Scenario()
    scenario.connected()
    queued = end(scenario)
    unwritten = scenario.failures()[queued]
    assert not unwritten.written
    with pytest.raises(mnemic.MnemicError) as later:
        scenario.execute()
    for error in (unwritten.error, later.value):
        assert _telemetry.error_type(error, sent=False) == kind
        assert reports_the_end(error)


@pytest.mark.parametrize(
    ("error", "sent", "kind"),
    [
        pytest.param(mnemic.InterfaceError("The pool is closed."), False, "Refused", id="pool-closed"),
        pytest.param(mnemic.InterfaceError("The transaction is not active."), False, "Refused", id="transaction-ended"),
        pytest.param(ValueError("A lone surrogate."), False, "Refused", id="value-refused"),
        pytest.param(TypeError("Not a mapping."), False, "Refused", id="type-refused"),
        pytest.param(
            mnemic.ConnectionClosedError("The connection was closed before the request was answered."),
            True,
            "ConnectionFailed",
            id="closed-under-a-sent-request",
        ),
        pytest.param(mnemic.InterfaceError("An answer out of place."), True, "_OTHER", id="interface-after-sending"),
        pytest.param(_failed_by(OSError("refused")), False, "ConnectionFailed", id="no-connection-for-it"),
    ],
)
def test_a_statement_refused_for_what_it_holds_or_on_a_finished_handle_is_refused(
    error: BaseException, sent: bool, kind: str
) -> None:
    """A statement the client refuses for what it holds, for a limit or on a handle the application finished is
    `Refused`, while a sent one the connection's close cut short ended before its answer: `ConnectionFailed`."""
    assert _telemetry.error_type(error, sent=sent) == kind


def test_a_connection_that_used_every_request_identifier_refuses_for_a_limit() -> None:
    """A connection that used every request identifier has not ended but takes no further request: `Refused`."""
    scenario = Scenario()
    scenario.connected()
    scenario.protocol._next_id = 0xFFFFFFFF + 1
    with pytest.raises(mnemic.InterfaceError) as refused:
        scenario.execute()
    assert _telemetry.error_type(refused.value, sent=False) == "Refused"
    assert not reports_the_end(refused.value)


def _application_close(connection: mnemic.Connection, engine: FakeEngine) -> None:
    connection.close()


def _server_stream_end(connection: mnemic.Connection, engine: FakeEngine) -> None:
    with pytest.raises(mnemic.ConnectionLostError):
        connection.execute("CLOSE")


def _protocol_fault(connection: mnemic.Connection, engine: FakeEngine) -> None:
    with pytest.raises(mnemic.ProtocolError):
        connection.execute("FAULT")


def _session_terminated(connection: mnemic.Connection, engine: FakeEngine) -> None:
    with pytest.raises(mnemic.SessionTerminatedError):
        connection.execute("TERMINATE")
    # The server ends the stream behind its notice, and the application closes its connection.
    connection.close()


def _cancellation_grace(connection: mnemic.Connection, engine: FakeEngine) -> None:
    with pytest.raises(mnemic.ConnectionLostError):
        connection.execute("HANG", timeout=0.05)


def _reset_timeout(connection: mnemic.Connection, engine: FakeEngine) -> None:
    engine.hang_resets = True
    with pytest.raises(TimeoutError):
        connection.reset(timeout=0.05)


def _reset_refused(connection: mnemic.Connection, engine: FakeEngine) -> None:
    engine.refuse_resets = True
    with pytest.raises(mnemic.MnemicError):
        connection.reset()


def _rollback_refused(connection: mnemic.Connection, engine: FakeEngine) -> None:
    engine.fail_rollbacks = "INTERNAL_ERROR"
    with pytest.raises(mnemic.RollbackFailedError) as failed, connection.transaction():
        raise RuntimeError("The application's own failure.")
    assert isinstance(failed.value.failure, RuntimeError)
    # A written ROLLBACK the server answered with an error leaves the session holding the transaction: the client
    # closes the connection, which rolls it back.
    assert connection.closed


async def _async_application_close(connection: mnemic.AsyncConnection, engine: FakeEngine) -> None:
    await connection.close()


async def _async_server_stream_end(connection: mnemic.AsyncConnection, engine: FakeEngine) -> None:
    with pytest.raises(mnemic.ConnectionLostError):
        await connection.execute("CLOSE")


async def _async_protocol_fault(connection: mnemic.AsyncConnection, engine: FakeEngine) -> None:
    with pytest.raises(mnemic.ProtocolError):
        await connection.execute("FAULT")


async def _async_session_terminated(connection: mnemic.AsyncConnection, engine: FakeEngine) -> None:
    with pytest.raises(mnemic.SessionTerminatedError):
        await connection.execute("TERMINATE")
    # The stream ends behind the notice, which the transport reads as the stream's end once it closed its side.
    await connection.close()


async def _async_cancellation_grace(connection: mnemic.AsyncConnection, engine: FakeEngine) -> None:
    with pytest.raises(mnemic.ConnectionLostError):
        await connection.execute("HANG", timeout=0.05)


async def _async_reset_refused(connection: mnemic.AsyncConnection, engine: FakeEngine) -> None:
    engine.refuse_resets = True
    with pytest.raises(mnemic.MnemicError):
        await connection.reset()


async def _async_rollback_refused(connection: mnemic.AsyncConnection, engine: FakeEngine) -> None:
    engine.fail_rollbacks = "INTERNAL_ERROR"
    with pytest.raises(mnemic.RollbackFailedError) as failed:
        async with connection.transaction():
            raise RuntimeError("The application's own failure.")
    assert isinstance(failed.value.failure, RuntimeError)
    assert connection.closed


async def _async_reset_timeout(connection: mnemic.AsyncConnection, engine: FakeEngine) -> None:
    engine.hang_resets = True
    with pytest.raises(TimeoutError):
        await connection.reset(timeout=0.05)


async def _async_reset_cancelled(connection: mnemic.AsyncConnection, engine: FakeEngine) -> None:
    engine.hang_resets = True
    resetting = asyncio.create_task(connection.reset())
    await asyncio.sleep(0.05)
    resetting.cancel()
    with pytest.raises(asyncio.CancelledError):
        await resetting


_TERMINATED: Final = "Cancellation/SESSION_TERMINATED"


@pytest.mark.parametrize(
    ("end", "kind"),
    [
        pytest.param(_application_close, "ConnectionFailed", id="application-close"),
        pytest.param(_server_stream_end, "ConnectionFailed", id="server-stream-end"),
        pytest.param(_reset_refused, "ConnectionFailed", id="reset-refused"),
        pytest.param(_rollback_refused, "ConnectionFailed", id="rollback-refused"),
        pytest.param(_protocol_fault, "ProtocolFault", id="protocol-fault"),
        pytest.param(_session_terminated, _TERMINATED, id="session-terminated"),
        pytest.param(_cancellation_grace, "Timeout", id="cancellation-grace"),
        pytest.param(_reset_timeout, "Timeout", id="reset-timeout"),
    ],
)
def test_a_statement_after_its_connection_ended_reports_that_end(
    engine: FakeEngine, end: Callable[[mnemic.Connection, FakeEngine], None], kind: str
) -> None:
    """A statement run on a connection that had ended is refused before it is sent, and its operation's `error.type`
    is how the connection ended, with `SESSION_TERMINATED` as its status code after a SessionTerminated notice."""
    connection = mnemic.connect(engine.url, heartbeat_interval=None, cancel_grace=0.1)
    try:
        end(connection, engine)
        before = len(engine.log.texts())
        with pytest.raises(mnemic.MnemicError) as refused:
            connection.execute("INSERT A")
    finally:
        connection.close()
    assert reports_the_end(refused.value)
    assert len(engine.log.texts()) == before
    span = _spans()[-1]
    status = "SESSION_TERMINATED" if kind == _TERMINATED else None
    assert (span.name, _attributes(span)["error.type"], _attributes(span).get("db.response.status_code")) == (
        "INSERT shop",
        kind,
        status,
    )


@pytest.mark.parametrize(
    ("end", "kind"),
    [
        pytest.param(_async_application_close, "ConnectionFailed", id="application-close"),
        pytest.param(_async_server_stream_end, "ConnectionFailed", id="server-stream-end"),
        pytest.param(_async_reset_refused, "ConnectionFailed", id="reset-refused"),
        pytest.param(_async_rollback_refused, "ConnectionFailed", id="rollback-refused"),
        pytest.param(_async_reset_cancelled, "ConnectionFailed", id="reset-cancelled"),
        pytest.param(_async_protocol_fault, "ProtocolFault", id="protocol-fault"),
        pytest.param(_async_session_terminated, _TERMINATED, id="session-terminated"),
        pytest.param(_async_cancellation_grace, "Timeout", id="cancellation-grace"),
        pytest.param(_async_reset_timeout, "Timeout", id="reset-timeout"),
    ],
)
def test_an_async_statement_after_its_connection_ended_reports_that_end(
    engine: FakeEngine, end: Callable[[mnemic.AsyncConnection, FakeEngine], Awaitable[None]], kind: str
) -> None:
    """The asyncio transport reports a statement refused because its connection had ended as the blocking one does."""

    async def run() -> BaseException:
        connection = await mnemic.AsyncConnection.connect(engine.url, heartbeat_interval=None, cancel_grace=0.1)
        try:
            await end(connection, engine)
            with pytest.raises(mnemic.MnemicError) as refused:
                await connection.execute("INSERT A")
            return refused.value
        finally:
            await connection.close()

    error = asyncio.run(run())
    assert reports_the_end(error)
    assert "INSERT A" not in engine.log.texts()
    span = _spans()[-1]
    status = "SESSION_TERMINATED" if kind == _TERMINATED else None
    assert (span.name, _attributes(span)["error.type"], _attributes(span).get("db.response.status_code")) == (
        "INSERT shop",
        kind,
        status,
    )


def test_a_statement_the_connections_end_kept_from_being_written_reports_that_end(engine: FakeEngine) -> None:
    """The connection's end, read after the statement was queued and before it was written, failed it on the client's
    side: it never ran, and it reports the end that kept it from being written, the server's stream ending."""
    with mnemic.connect(engine.url, heartbeat_interval=None) as connection:
        engine.drop_before_the_next_write(connection)
        with pytest.raises(mnemic.ConnectionClosedError):
            connection.execute("INSERT A")
    (span,) = _spans()
    assert (span.name, _attributes(span)["error.type"]) == ("INSERT shop", "ConnectionFailed")
    assert engine.log.texts() == []


@pytest.mark.parametrize("asynchronous", [False, True], ids=["sync", "async"])
def test_a_statement_on_a_transaction_that_ended_is_refused(engine: FakeEngine, asynchronous: bool) -> None:
    """A transaction runs statements only while it is active: one on a transaction that committed, its COMMIT
    included, is refused before it is sent, an operation on a handle the application finished, `Refused`, which does
    not report the connection's end, and the connection runs statements on as before."""

    def run() -> BaseException:
        with mnemic.connect(engine.url, heartbeat_interval=None) as connection:
            with connection.transaction() as transaction:
                transaction.execute("INSERT A")
            with pytest.raises(mnemic.InterfaceError) as refused:
                transaction.execute("INSERT B")
            with pytest.raises(mnemic.InterfaceError):
                transaction.query("ROWS 1")
            with pytest.raises(mnemic.InterfaceError):
                transaction.commit()
            connection.execute("INSERT C")
            return refused.value

    async def run_async() -> BaseException:
        async with await mnemic.AsyncConnection.connect(engine.url, heartbeat_interval=None) as connection:
            async with connection.transaction() as transaction:
                await transaction.execute("INSERT A")
            with pytest.raises(mnemic.InterfaceError) as refused:
                await transaction.execute("INSERT B")
            with pytest.raises(mnemic.InterfaceError):
                await transaction.query("ROWS 1")
            with pytest.raises(mnemic.InterfaceError):
                await transaction.commit()
            await connection.execute("INSERT C")
            return refused.value

    error = asyncio.run(run_async()) if asynchronous else run()
    assert not reports_the_end(error)
    assert [text for text in engine.log.texts() if not text.startswith("BEGIN")] == ["INSERT A", "COMMIT", "INSERT C"]
    assert [(span.name, _attributes(span).get("error.type")) for span in _spans()[-4:]] == [
        ("INSERT shop", "Refused"),
        ("ROWS shop", "Refused"),
        ("COMMIT shop", "Refused"),
        ("INSERT shop", None),
    ]


@pytest.mark.parametrize("asynchronous", [False, True], ids=["sync", "async"])
@pytest.mark.parametrize(
    ("ending", "refused", "kind"),
    [
        pytest.param("CLOSE", mnemic.ConnectionClosedError, "ConnectionFailed", id="server-stream-end"),
        pytest.param("TERMINATE", mnemic.SessionTerminatedError, _TERMINATED, id="session-terminated"),
    ],
)
def test_a_commit_after_its_connection_ended_is_refused_as_any_statement_is(
    engine: FakeEngine, ending: str, refused: type[mnemic.MnemicError], kind: str, asynchronous: bool
) -> None:
    """A transaction's COMMIT on a connection that had ended is refused unwritten as every statement is: an operation
    that reports the end, and the SessionTerminated error of a terminated session, which committed nothing."""

    def run() -> BaseException:
        with mnemic.connect(engine.url, heartbeat_interval=None) as connection:
            transaction = connection.transaction()
            transaction.begin()
            with pytest.raises(mnemic.MnemicError):
                connection.execute(ending)
            with pytest.raises(mnemic.MnemicError) as failed:
                transaction.commit()
            return failed.value

    async def run_async() -> BaseException:
        async with await mnemic.AsyncConnection.connect(engine.url, heartbeat_interval=None) as connection:
            transaction = connection.transaction()
            await transaction.begin()
            with pytest.raises(mnemic.MnemicError):
                await connection.execute(ending)
            with pytest.raises(mnemic.MnemicError) as failed:
                await transaction.commit()
            return failed.value

    error = asyncio.run(run_async()) if asynchronous else run()
    assert type(error) is refused
    assert reports_the_end(error)
    assert "COMMIT" not in engine.log.texts()
    span = _spans()[-1]
    assert (span.name, _attributes(span)["error.type"]) == ("COMMIT shop", kind)


def test_a_statement_its_connections_close_cut_short_failed_its_connection(engine: FakeEngine) -> None:
    async def run() -> None:
        connection = await mnemic.AsyncConnection.connect(engine.url, heartbeat_interval=None)
        hanging = asyncio.create_task(connection.execute("HANG"))
        # One turn of the loop sends the statement, and the task then awaits its answer.
        await asyncio.sleep(0)
        assert connection.busy
        await connection.close()
        with pytest.raises(mnemic.ConnectionClosedError):
            await hanging

    asyncio.run(run())
    (span,) = _spans()
    assert (span.name, _attributes(span)["error.type"]) == ("HANG shop", "ConnectionFailed")


def test_a_statement_cancelled_before_sending_is_cancelled(engine: FakeEngine) -> None:
    handle = mnemic.CancelHandle()
    handle.cancel()
    with mnemic.connect(engine.url, heartbeat_interval=None) as connection, pytest.raises(mnemic.CancellationError):
        connection.execute("SLEEP 5000", cancel=handle)
    (span,) = _spans()
    assert _attributes(span)["error.type"] == "Cancelled"
    assert "db.response.status_code" not in _attributes(span)


def test_a_cancellation_the_server_answered_is_its_class_and_code(engine: FakeEngine) -> None:
    with mnemic.connect(engine.url, heartbeat_interval=None) as connection, pytest.raises(mnemic.RequestTimeoutError):
        connection.execute("SLEEP 5000", timeout=0.05)
    (span,) = _spans()
    assert _attributes(span)["error.type"] == "Cancellation/CANCELLED"
    assert _attributes(span)["db.response.status_code"] == "CANCELLED"


def test_a_grace_that_ran_out_is_a_timeout(engine: FakeEngine) -> None:
    with (
        mnemic.connect(engine.url, heartbeat_interval=None, cancel_grace=0.1) as connection,
        pytest.raises(mnemic.ConnectionLostError),
    ):
        connection.execute("HANG", timeout=0.05)
    (span,) = _spans()
    assert _attributes(span)["error.type"] == "Timeout"


def test_a_connection_that_ended_is_a_failed_connection(engine: FakeEngine) -> None:
    with mnemic.connect(engine.url, heartbeat_interval=None) as connection, pytest.raises(mnemic.ConnectionLostError):
        connection.execute("CLOSE")
    (span,) = _spans()
    assert _attributes(span)["error.type"] == "ConnectionFailed"


def test_a_value_refused_before_sending_is_refused(engine: FakeEngine) -> None:
    with mnemic.connect(engine.url, heartbeat_interval=None) as connection, pytest.raises(ValueError, match="UTF-8"):
        connection.execute("INSERT @x", {"x": "\ud800"})
    (span,) = _spans()
    assert (span.name, _attributes(span)["error.type"]) == ("INSERT shop", "Refused")
    assert engine.log.texts() == []


def test_a_subscription_refused_before_sending_is_refused_without_a_lease(engine: FakeEngine) -> None:
    with (
        mnemic.connect(engine.url, heartbeat_interval=None) as connection,
        pytest.raises(ValueError, match="SUBSCRIBE statement"),
    ):
        connection.subscribe("SUBSCRIBED TO [Shop].[Orders]")
    with (
        mnemic.ConnectionPool(engine.url, heartbeat_interval=None) as pool,
        pytest.raises(ValueError, match="SUBSCRIBE statement"),
    ):
        pool.subscribe("-- note\rUNSUBSCRIBE @id")

    async def run() -> None:
        async with mnemic.AsyncConnectionPool(engine.url, heartbeat_interval=None) as pool:
            with pytest.raises(ValueError, match="SUBSCRIBE statement"):
                await pool.subscribe("subscribe1")

    asyncio.run(run())
    assert [(span.name, _attributes(span)["error.type"]) for span in _spans()] == [
        ("SUBSCRIBED shop", "Refused"),
        ("UNSUBSCRIBE shop", "Refused"),
        ("subscribe shop", "Refused"),
    ]
    assert (engine.log.texts(), engine.log.connects) == ([], 1)


def _in_a_transaction(pool: mnemic.ConnectionPool) -> None:
    with pool.transaction():
        pass


async def _in_an_async_transaction(pool: mnemic.AsyncConnectionPool) -> None:
    async with pool.transaction():
        pass


async def _nothing(transaction: mnemic.AsyncTransaction) -> None:
    return None


_POOL_CALLS: Final[dict[str, tuple[str, Callable[[Any], object], Callable[[Any], Awaitable[object]]]]] = {
    "execute": ("INSERT shop", lambda pool: pool.execute("INSERT A"), lambda pool: pool.execute("INSERT A")),
    "query": ("ROWS shop", lambda pool: pool.query("ROWS 1"), lambda pool: pool.query("ROWS 1")),
    "subscribe": (
        "SUBSCRIBE shop",
        lambda pool: pool.subscribe("SUBSCRIBE TO [Shop].[Orders]"),
        lambda pool: pool.subscribe("SUBSCRIBE TO [Shop].[Orders]"),
    ),
    "batch": (
        "BATCH DELETE shop",
        lambda pool: pool.batch(["DELETE A", "DELETE B"]),
        lambda pool: pool.batch(["DELETE A", "DELETE B"]),
    ),
    "run_transaction": (
        "BEGIN shop",
        lambda pool: pool.run_transaction(lambda transaction: None),
        lambda pool: pool.run_transaction(_nothing),
    ),
    "transaction": ("BEGIN shop", _in_a_transaction, _in_an_async_transaction),
}
"""Each call a pool runs on a lease: the operation it is when no lease comes, and the call in each API."""


@pytest.mark.parametrize("asynchronous", [False, True], ids=["sync", "async"])
@pytest.mark.parametrize(
    ("state", "raised", "kind"),
    [
        pytest.param("closed", mnemic.InterfaceError, "Refused", id="closed"),
        pytest.param("exhausted", mnemic.PoolExhaustedError, "PoolExhausted", id="exhausted"),
    ],
)
@pytest.mark.parametrize("call", list(_POOL_CALLS))
def test_a_call_on_a_pool_that_leases_no_connection_is_an_operation(
    engine: FakeEngine, call: str, state: str, raised: type[Exception], kind: str, asynchronous: bool
) -> None:
    """A statement, a batch or a transaction run on a pool is an operation also when the pool leases it no connection,
    with the pool's failure: `Refused` for a pool the application closed, `PoolExhausted` for one that leased none
    within its wait. A transaction's operation is then its `BEGIN TRANSACTION`, which it never sent."""
    name, run, run_async = _POOL_CALLS[call]
    options: dict[str, Any] = {"heartbeat_interval": None, "max_size": 1, "acquire_timeout": 0.05}

    def sync() -> None:
        pool = mnemic.ConnectionPool(engine.url, **options)
        try:
            if state == "closed":
                pool.close()
                run(pool)
            else:
                with pool.connection():
                    run(pool)
        finally:
            pool.close()

    async def asynchronously() -> None:
        pool = mnemic.AsyncConnectionPool(engine.url, **options)
        try:
            if state == "closed":
                await pool.close()
                await run_async(pool)
            else:
                async with pool.connection():
                    await run_async(pool)
        finally:
            await pool.close()

    with pytest.raises(raised):
        if asynchronous:
            asyncio.run(asynchronously())
        else:
            sync()
    assert engine.log.texts() == []
    span = _spans()[-1]
    assert (span.name, _attributes(span)["error.type"]) == (name, kind)


@pytest.mark.parametrize("asynchronous", [False, True], ids=["sync", "async"])
@pytest.mark.parametrize("state", ["closed", "exhausted"])
def test_an_empty_batch_on_a_pool_that_leases_no_connection_succeeds(
    engine: FakeEngine, state: str, asynchronous: bool
) -> None:
    """A pool leases no connection for an empty batch, so it returns the empty list, a batch of size 0 without an
    error, also when the application closed it or no connection would come within its wait."""
    options: dict[str, Any] = {"heartbeat_interval": None, "max_size": 1, "acquire_timeout": 0.05}

    def sync() -> list[mnemic.Outcome]:
        with mnemic.ConnectionPool(engine.url, **options) as pool:
            if state == "closed":
                pool.close()
                return pool.batch([])
            with pool.connection():
                return pool.batch([])

    async def asynchronously() -> list[mnemic.Outcome]:
        async with mnemic.AsyncConnectionPool(engine.url, **options) as pool:
            if state == "closed":
                await pool.close()
                return await pool.batch([])
            async with pool.connection():
                return await pool.batch([])

    assert (asyncio.run(asynchronously()) if asynchronous else sync()) == []
    span = _spans()[-1]
    assert (span.name, (span.attributes or {}).get("db.operation.batch.size"), _attributes(span).get("error.type")) == (
        "BATCH shop",
        0,
        None,
    )


_LEASE_CALLS: Final[dict[str, tuple[str, Callable[[Any], object], Callable[[Any], Awaitable[object]]]]] = {
    **_POOL_CALLS,
    "empty batch": ("BATCH shop", lambda lease: lease.batch([]), lambda lease: lease.batch([])),
}
"""Each call a lease runs, the pool's and an empty batch, which a lease given back refuses as any other."""


@pytest.mark.parametrize("asynchronous", [False, True], ids=["sync", "async"])
@pytest.mark.parametrize("call", list(_LEASE_CALLS))
def test_a_call_on_a_lease_given_back_is_a_refused_operation(engine: FakeEngine, call: str, asynchronous: bool) -> None:
    """A lease the application gave back refuses a statement, a batch, an empty one included, a transaction or a
    subscription before anything is sent, an operation that failed as `Refused` on a handle the application finished,
    a transaction's being its `BEGIN TRANSACTION`, which it never sent."""
    name, run, run_async = _LEASE_CALLS[call]

    def sync() -> None:
        with mnemic.ConnectionPool(engine.url, heartbeat_interval=None) as pool:
            with pool.connection() as lease:
                pass
            run(lease)

    async def asynchronously() -> None:
        async with mnemic.AsyncConnectionPool(engine.url, heartbeat_interval=None) as pool:
            async with pool.connection() as lease:
                pass
            await run_async(lease)

    with pytest.raises(mnemic.InterfaceError, match="lease was released"):
        if asynchronous:
            asyncio.run(asynchronously())
        else:
            sync()
    assert engine.log.texts() == []
    (span,) = _spans()
    assert (span.name, _attributes(span)["error.type"]) == (name, "Refused")
    if call == "empty batch":
        assert (span.attributes or {})["db.operation.batch.size"] == 0


def test_operation_duration_is_recorded_with_its_attributes(engine: FakeEngine) -> None:
    with mnemic.connect(engine.url, heartbeat_interval=None) as connection:
        connection.execute("INSERT A")
        with pytest.raises(mnemic.ConflictError):
            connection.execute("FAIL CONFLICT TX_CONFLICT_FWW")
    points = _points("db.client.operation.duration")
    by_error = {point.attributes.get("error.type"): point for point in points}
    assert by_error[None].count >= 1
    assert by_error["Conflict/TX_CONFLICT_FWW"].attributes["db.response.status_code"] == "TX_CONFLICT_FWW"
    assert by_error[None].attributes["db.system.name"] == "mnemic"


def test_pool_records_its_connection_metrics(engine: FakeEngine) -> None:
    with mnemic.ConnectionPool(engine.url, heartbeat_interval=None, max_size=1, acquire_timeout=0.05) as pool:
        with pool.connection():
            counts = {
                point.attributes["db.client.connection.state"]: point.value
                for point in _points("db.client.connection.count")
                if point.attributes["db.client.connection.pool.name"] == pool.name
            }
            assert counts == {"used": 1, "idle": 0}
            with pytest.raises(mnemic.PoolExhaustedError):
                pool.acquire()

        def mine(name: str) -> list[Any]:
            return [point for point in _points(name) if point.attributes["db.client.connection.pool.name"] == pool.name]

        assert [point.value for point in mine("db.client.connection.timeouts")] == [1]
        assert [point.count for point in mine("db.client.connection.create_time")] == [1]
        assert [point.count for point in mine("db.client.connection.use_time")] == [1]
        assert [point.count for point in mine("db.client.connection.wait_time")] == [1]
        assert [point.value for point in mine("db.client.connection.limit")] == [1]
        (limit,) = mine("db.client.connection.limit")
        assert dict(limit.attributes) == {
            "db.client.connection.pool.name": pool.name,
            "db.system.name": "mnemic",
            "db.namespace": "shop",
            "server.address": "127.0.0.1",
            "server.port": engine.port,
        }
        for name in ("db.client.connection.count", "db.client.connection.timeouts", "db.client.connection.wait_time"):
            for point in mine(name):
                assert {"db.system.name", "db.namespace", "server.address", "server.port"} <= set(point.attributes)
        assert [point.value for point in mine("db.client.connection.pending_requests")] == [0]


def test_async_statements_are_spans_too(engine: FakeEngine) -> None:
    async def run() -> None:
        async with await mnemic.AsyncConnection.connect(engine.url, heartbeat_interval=None) as connection:
            await connection.execute("DELETE FROM [Shop].[Orders]")
            async with await connection.query("ROWS 2") as rows:
                assert len([row async for row in rows]) == 2

    asyncio.run(run())
    assert [(span.attributes or {})["db.operation.name"] for span in _spans()] == ["DELETE", "ROWS"]


def test_async_batches_refusals_and_exhausted_pools_follow_the_same_names(engine: FakeEngine) -> None:
    async def run() -> None:
        async with await mnemic.AsyncConnection.connect(engine.url, heartbeat_interval=None) as connection:
            assert await connection.batch([]) == []
            await connection.batch(["DELETE A", "DELETE B"])
            with pytest.raises(ValueError, match="UTF-8"):
                await connection.execute("INSERT @x", {"x": "\ud800"})
        async with mnemic.AsyncConnectionPool(
            engine.url, heartbeat_interval=None, max_size=1, acquire_timeout=0.05
        ) as pool:
            assert await pool.batch([]) == []
            async with pool.connection():
                with pytest.raises(mnemic.PoolExhaustedError):
                    await pool.execute("UPDATE A")

    asyncio.run(run())
    assert [(span.name, _attributes(span).get("error.type")) for span in _spans()] == [
        ("BATCH shop", None),
        ("BATCH DELETE shop", None),
        ("INSERT shop", "Refused"),
        ("BATCH shop", None),
        ("UPDATE shop", "PoolExhausted"),
    ]
    assert engine.log.texts() == ["BEGIN TRANSACTION", "DELETE A", "DELETE B", "COMMIT"]


def test_without_opentelemetry_the_client_records_nothing(engine: FakeEngine) -> None:
    script = (
        "import sys\n"
        "sys.modules['opentelemetry'] = None\n"
        "import mnemic\n"
        "from mnemic import _telemetry\n"
        "assert not _telemetry.AVAILABLE\n"
        f"connection = mnemic.connect({engine.url!r}, heartbeat_interval=None)\n"
        "assert connection._telemetry is None\n"
        "assert connection.execute('INSERT A').affected_count == 0\n"
        "connection.close()\n"
    )
    result = subprocess.run(
        [sys.executable, "-I", "-c", script], capture_output=True, text=True, timeout=60, check=False
    )
    assert result.returncode == 0, result.stderr
