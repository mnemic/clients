# SPDX-License-Identifier: Apache-2.0
"""Cancelling one request: a timeout, a cancel handle from another thread, or an asyncio task's cancellation.

The client sends CancelRequest and reads the request's answer to its terminal frame: a write whose answer shows it
completed is reported as completed, never as cancelled; a request whose answer does not come within the cancellation
grace closes its connection, since what it did is unknown.
"""

from __future__ import annotations

import asyncio
import gc
import threading
import time
from collections.abc import Iterator

import pytest

import mnemic
from mnemic._client import CancelReason, PendingAnswer, Session
from mnemic._secret import Secret
from mnemic.protocol.events import RequestFailed, RowReceived
from support import harness
from support.fake_engine import FakeEngine


@pytest.fixture
def engine() -> Iterator[FakeEngine]:
    with FakeEngine() as running:
        yield running


def _connect(engine: FakeEngine, **options: object) -> mnemic.Connection:
    options.setdefault("heartbeat_interval", None)
    return mnemic.connect(engine.url, **options)  # type: ignore[arg-type]


# Synchronous


def test_timeout_cancels_the_statement_and_the_connection_continues(engine: FakeEngine) -> None:
    with _connect(engine) as connection:
        started = time.monotonic()
        with pytest.raises(mnemic.RequestTimeoutError) as timed_out:
            connection.execute("SLEEP 5000", timeout=0.1)
        assert time.monotonic() - started < 2
        assert isinstance(timed_out.value, TimeoutError)
        assert isinstance(timed_out.value, mnemic.CancellationError)
        assert timed_out.value.code == "CANCELLED"
        assert engine.log.cancels
        assert connection.execute("OK").kind is mnemic.OutcomeKind.AFFECTED


def test_completed_write_is_reported_not_cancelled(engine: FakeEngine) -> None:
    with _connect(engine) as connection:
        outcome = connection.execute("WRITE 300", timeout=0.05)
        assert (outcome.kind, outcome.affected_count) == (mnemic.OutcomeKind.AFFECTED, 1)
        assert engine.log.cancels


def test_completed_returning_rows_are_reported(engine: FakeEngine) -> None:
    with _connect(engine) as connection, connection.query("RETURNING 3 300", timeout=0.05) as rows:
        assert [row["Id"] for row in rows] == [1, 2, 3]
        assert rows.outcome is not None
        assert rows.outcome.statement_outcome


def test_timeout_while_rows_stream_ends_the_rows_with_the_timeout(engine: FakeEngine) -> None:
    with _connect(engine) as connection:
        rows = connection.query("ROWS 1000 10", timeout=0.15)
        read = 0
        with pytest.raises(mnemic.RequestTimeoutError):
            for _ in rows:
                read += 1
        assert 0 < read < 1000
        assert connection.execute("OK").affected_count == 0


def test_cancel_handle_cancels_from_another_thread(engine: FakeEngine) -> None:
    with _connect(engine) as connection:
        handle = mnemic.CancelHandle()
        timer = threading.Timer(0.1, handle.cancel)
        timer.start()
        with pytest.raises(mnemic.CancellationError) as cancelled:
            connection.execute("SLEEP 5000", cancel=handle)
        assert not isinstance(cancelled.value, TimeoutError)
        assert handle.cancelled
        timer.join()


def test_cancelled_handle_sends_nothing(engine: FakeEngine) -> None:
    with _connect(engine) as connection:
        handle = mnemic.CancelHandle()
        handle.cancel()
        with pytest.raises(mnemic.CancellationError):
            connection.execute("SLEEP 5000", cancel=handle)
        connection.execute("OK")
        assert engine.log.texts() == ["OK"]


def test_rows_cancel_from_another_thread(engine: FakeEngine) -> None:
    with _connect(engine) as connection:
        rows = connection.query("ROWS 1000 10")
        threading.Timer(0.1, rows.cancel).start()
        with pytest.raises(mnemic.CancellationError):
            for _ in rows:
                pass
        assert connection.execute("OK").affected_count == 0


def test_answer_missing_past_the_grace_closes_the_connection(engine: FakeEngine) -> None:
    with _connect(engine, cancel_grace=0.2) as connection:
        started = time.monotonic()
        with pytest.raises(mnemic.ConnectionLostError, match="grace"):
            connection.execute("HANG", timeout=0.05)
        assert time.monotonic() - started < 2
        assert connection.closed


def test_a_cancelled_request_holds_1_mib_of_rows_by_default(engine: FakeEngine) -> None:
    with _connect(engine) as connection:
        assert connection._session.cancel_row_bytes == 1024 * 1024


def test_rows_a_cancelled_request_holds_past_its_bound_close_the_connection(engine: FakeEngine) -> None:
    with _connect(engine, cancel_row_bytes=2000) as connection:
        rows = connection.query("FLOOD 100000 0")
        next(rows)
        rows.cancel()
        # The next request reads the connection, so the cancelled answer's rows pile up while nothing takes them.
        with pytest.raises(mnemic.ConnectionLostError, match="bytes of rows"):
            connection.execute("OK")
        with pytest.raises(mnemic.ConnectionLostError):
            for _ in rows:
                pass
        assert connection.closed


def _cancelled_answer(rows_before: int) -> tuple[Session, PendingAnswer]:
    """A session bound by 2000 bytes of held rows, and a query's answer cancelled once its schema and `rows_before`
    rows arrived unread: the rows held at its cancel."""
    session = Session(cancel_row_bytes=2000)
    opened = session.connect("shop", "app", Secret("secret"))
    session.protocol.data_to_send()
    session.receive(session.protocol.receive_data(harness.connect_ok(opened.request_id)))
    answer = session.execute("FROM [Kit].[Ids]", None, None)
    # Written, as a transport writes what the core queued.
    session.protocol.data_to_send()
    request = answer.request_id
    frames = harness.result_schema(request, harness.INT32_ID_SCHEMA)
    frames += b"".join(harness.row(request, harness.int32_row(value)) for value in range(rows_before))
    session.receive(session.protocol.receive_data(frames))
    assert session.cancel(answer, CancelReason.REQUESTED)
    return session, answer


def test_rows_a_cancelled_request_hands_over_are_not_held() -> None:
    """The rows the application takes leave the bound: a cancelled answer read row by row as its rows arrive passes far
    more rows than the bound holds, and the connection stays open. The session receives the frames one at a time, as
    the application's reads take them, since over a socket how many rows one read brings depends on timing alone."""
    session, answer = _cancelled_answer(0)
    request = answer.request_id
    taken = 0
    for value in range(500):
        session.receive(session.protocol.receive_data(harness.row(request, harness.int32_row(value))))
        while answer.events:
            taken += isinstance(answer.take(), RowReceived)
    session.receive(session.protocol.receive_data(harness.result_end(request, outcome=1)))
    assert (taken, answer.done, session.usable) == (500, True, True)


def test_rows_a_cancelled_request_received_and_left_unread_count_toward_its_bound() -> None:
    """Rows that arrived before the cancel and that the application had not taken count toward the bound with those
    that arrive after it, since none of them was delivered: past the bound together, they close the connection."""
    # 250 rows of 5 bytes each before the cancel and 250 after it: neither half alone passes 2000 bytes.
    session, answer = _cancelled_answer(250)
    request = answer.request_id
    open_at_the_cancel = session.usable
    rest = b"".join(harness.row(request, harness.int32_row(value)) for value in range(250, 500))
    session.receive(session.protocol.receive_data(rest))
    assert (open_at_the_cancel, session.usable) == (True, False)
    assert isinstance(answer.terminal, RequestFailed)
    assert "bytes of rows" in str(answer.terminal.error)


def test_timeout_must_be_positive(engine: FakeEngine) -> None:
    with _connect(engine) as connection, pytest.raises(ValueError, match="timeout"):
        connection.execute("OK", timeout=0)


def test_a_dropped_result_is_read_to_its_end_in_the_background(engine: FakeEngine) -> None:
    with _connect(engine, heartbeat_interval=0.05) as connection:
        rows = connection.query("ROWS 100000 5")
        next(rows)
        del rows
        gc.collect()
        deadline = time.monotonic() + 3
        while not engine.log.cancels and time.monotonic() < deadline:
            time.sleep(0.02)
        assert engine.log.cancels
        assert not connection._session.answers or time.monotonic() < deadline
        assert connection.execute("OK").affected_count == 0


# Asynchronous


def test_async_a_dropped_result_is_read_to_its_end_in_the_background(engine: FakeEngine) -> None:
    async def run() -> None:
        async with await _async_connect(engine) as connection:
            rows = await connection.query("ROWS 100000 5")
            await anext(rows)
            del rows
            gc.collect()
            for _ in range(150):
                if engine.log.cancels:
                    break
                await asyncio.sleep(0.02)
            assert engine.log.cancels
            for _ in range(150):
                if not connection._session.answers:
                    break
                await asyncio.sleep(0.02)
            assert not connection._session.answers
            assert (await connection.execute("OK")).affected_count == 0

    asyncio.run(run())


def test_async_rows_a_cancelled_request_holds_past_its_bound_close_the_connection(engine: FakeEngine) -> None:
    async def run() -> None:
        async with await _async_connect(engine, cancel_row_bytes=2000) as connection:
            rows = await connection.query("FLOOD 100000 1", timeout=0.1)
            # Read until the timeout cancelled the request, then stop reading while its rows keep coming.
            while rows._answer.reason is None:
                await anext(rows)
            for _ in range(6000):
                if connection.closed:
                    break
                await asyncio.sleep(0.01)
            with pytest.raises(mnemic.ConnectionLostError, match="bytes of rows"):
                async for _ in rows:
                    pass

    asyncio.run(run())


async def _async_connect(engine: FakeEngine, **options: object) -> mnemic.AsyncConnection:
    return await mnemic.AsyncConnection.connect(engine.url, heartbeat_interval=None, **options)  # type: ignore[arg-type]


def test_async_timeout_cancels_and_the_connection_continues(engine: FakeEngine) -> None:
    async def run() -> None:
        async with await _async_connect(engine) as connection:
            with pytest.raises(mnemic.RequestTimeoutError):
                await connection.execute("SLEEP 5000", timeout=0.1)
            assert engine.log.cancels
            assert (await connection.execute("OK")).affected_count == 0

    asyncio.run(run())


def test_async_completed_write_is_reported(engine: FakeEngine) -> None:
    async def run() -> mnemic.Outcome:
        async with await _async_connect(engine) as connection:
            return await connection.execute("WRITE 300", timeout=0.05)

    assert asyncio.run(run()).affected_count == 1


def test_task_cancellation_cancels_the_request_and_propagates(engine: FakeEngine) -> None:
    async def run() -> None:
        async with await _async_connect(engine) as connection:
            task = asyncio.create_task(connection.execute("SLEEP 5000"))
            await asyncio.sleep(0.1)
            task.cancel()
            started = time.monotonic()
            with pytest.raises(asyncio.CancelledError):
                await task
            assert time.monotonic() - started < 1
            assert (await connection.execute("OK")).affected_count == 0
            assert engine.log.cancels

    asyncio.run(run())


def test_asyncio_timeout_around_a_request_cancels_it(engine: FakeEngine) -> None:
    async def run() -> None:
        async with await _async_connect(engine) as connection:
            with pytest.raises(TimeoutError):
                async with asyncio.timeout(0.1):
                    await connection.execute("SLEEP 5000")
            assert (await connection.execute("OK")).affected_count == 0
            assert engine.log.cancels

    asyncio.run(run())


def test_async_answer_missing_past_the_grace_closes_the_connection(engine: FakeEngine) -> None:
    async def run() -> bool:
        async with await _async_connect(engine, cancel_grace=0.2) as connection:
            with pytest.raises(mnemic.ConnectionLostError, match="grace"):
                await connection.execute("HANG", timeout=0.05)
            return connection.closed

    assert asyncio.run(run())


def test_async_rows_timeout(engine: FakeEngine) -> None:
    async def run() -> int:
        async with await _async_connect(engine) as connection:
            rows = await connection.query("ROWS 1000 10", timeout=0.15)
            read = 0
            with pytest.raises(mnemic.RequestTimeoutError):
                async for _ in rows:
                    read += 1
            return read

    assert 0 < asyncio.run(run()) < 1000


# A cancel handle, the rows' cancel and a ping's timeout, in both APIs


def test_async_cancel_handle_cancels_from_another_thread(engine: FakeEngine) -> None:
    async def run() -> None:
        async with await _async_connect(engine) as connection:
            handle = mnemic.CancelHandle()
            timer = threading.Timer(0.1, handle.cancel)
            timer.start()
            with pytest.raises(mnemic.CancellationError) as cancelled:
                await connection.execute("SLEEP 5000", cancel=handle)
            assert not isinstance(cancelled.value, TimeoutError)
            assert cancelled.value.answered
            timer.join()
            assert engine.log.cancels
            assert (await connection.execute("OK")).affected_count == 0

    asyncio.run(run())


def test_async_cancel_handle_cancels_from_another_task(engine: FakeEngine) -> None:
    async def run() -> None:
        async with await _async_connect(engine) as connection:
            handle = mnemic.CancelHandle()
            asyncio.get_running_loop().call_later(0.1, handle.cancel)
            with pytest.raises(mnemic.CancellationError) as cancelled:
                await connection.query("SLEEP 5000", cancel=handle)
            assert not isinstance(cancelled.value, TimeoutError)
            assert (await connection.execute("OK")).affected_count == 0

    asyncio.run(run())


def test_async_cancelled_handle_sends_nothing(engine: FakeEngine) -> None:
    async def run() -> None:
        async with await _async_connect(engine) as connection:
            handle = mnemic.CancelHandle()
            handle.cancel()
            with pytest.raises(mnemic.CancellationError) as cancelled:
                await connection.execute("SLEEP 5000", cancel=handle)
            assert not cancelled.value.answered
            await connection.execute("OK")

    asyncio.run(run())
    assert engine.log.texts() == ["OK"]


@pytest.mark.parametrize("asynchronous", [False, True], ids=["sync", "async"])
def test_a_completed_write_whose_handle_cancels_it_is_reported_completed(
    engine: FakeEngine, asynchronous: bool
) -> None:
    """A cancel handle, unlike a cancelled task, reports a write that completed as completed."""
    handle = mnemic.CancelHandle()

    def sync() -> mnemic.Outcome:
        with _connect(engine) as connection:
            threading.Timer(0.05, handle.cancel).start()
            return connection.execute("WRITE 300", cancel=handle)

    async def asynchronously() -> mnemic.Outcome:
        async with await _async_connect(engine) as connection:
            asyncio.get_running_loop().call_later(0.05, handle.cancel)
            return await connection.execute("WRITE 300", cancel=handle)

    outcome = asyncio.run(asynchronously()) if asynchronous else sync()
    assert (outcome.kind, outcome.affected_count) == (mnemic.OutcomeKind.AFFECTED, 1)
    assert engine.log.cancels


@pytest.mark.parametrize("from_thread", [False, True], ids=["task", "thread"])
def test_async_rows_cancel(engine: FakeEngine, from_thread: bool) -> None:
    async def run() -> int:
        async with await _async_connect(engine) as connection:
            rows = await connection.query("ROWS 1000 10")
            if from_thread:
                threading.Timer(0.1, rows.cancel).start()
            else:
                asyncio.get_running_loop().call_later(0.1, rows.cancel)
            read = 0
            with pytest.raises(mnemic.CancellationError) as cancelled:
                async for _ in rows:
                    read += 1
            assert not isinstance(cancelled.value, TimeoutError)
            assert (await connection.execute("OK")).affected_count == 0
            return read

    assert 0 < asyncio.run(run()) < 1000
    assert engine.log.cancels


def test_async_rows_cancel_keeps_a_completed_writes_rows(engine: FakeEngine) -> None:
    """The schema arrives at once and the rows 300 ms later, so the cancel reaches the engine before the write's rows,
    which are still its result."""

    async def run() -> list[int]:
        async with await _async_connect(engine) as connection:
            rows = await connection.query("RETURNING 3 0 300")
            rows.cancel()
            return [row["Id"] async for row in rows]

    assert asyncio.run(run()) == [1, 2, 3]
    assert engine.log.cancels


@pytest.mark.parametrize("asynchronous", [False, True], ids=["sync", "async"])
def test_a_batch_whose_handle_cancels_it_rolls_back_and_raises_the_cancellation(
    engine: FakeEngine, asynchronous: bool
) -> None:
    handle = mnemic.CancelHandle()
    statements = ["INSERT A", "SLEEP 5000", "INSERT B"]

    def sync() -> int:
        with _connect(engine) as connection:
            threading.Timer(0.2, handle.cancel).start()
            with pytest.raises(mnemic.CancellationError) as cancelled:
                connection.batch(statements, cancel=handle)
            assert not isinstance(cancelled.value, TimeoutError)
            connection.execute("OK")
            return int(connection.session_state)

    async def asynchronously() -> int:
        async with await _async_connect(engine) as connection:
            threading.Timer(0.2, handle.cancel).start()
            with pytest.raises(mnemic.CancellationError) as cancelled:
                await connection.batch(statements, cancel=handle)
            assert not isinstance(cancelled.value, TimeoutError)
            await connection.execute("OK")
            return int(connection.session_state)

    assert (asyncio.run(asynchronously()) if asynchronous else sync()) == 0
    texts = engine.log.texts()
    assert "COMMIT" not in texts
    assert "ROLLBACK" in texts
    assert engine.log.cancels


@pytest.mark.parametrize("asynchronous", [False, True], ids=["sync", "async"])
def test_a_batch_given_a_cancelled_handle_sends_nothing(engine: FakeEngine, asynchronous: bool) -> None:
    handle = mnemic.CancelHandle()
    handle.cancel()

    def sync() -> None:
        with _connect(engine) as connection, pytest.raises(mnemic.CancellationError):
            connection.batch(["INSERT A"], cancel=handle)

    async def asynchronously() -> None:
        async with await _async_connect(engine) as connection:
            with pytest.raises(mnemic.CancellationError):
                await connection.batch(["INSERT A"], cancel=handle)

    if asynchronous:
        asyncio.run(asynchronously())
    else:
        sync()
    assert engine.log.texts() == []


def test_async_pool_lease_and_transaction_statements_take_a_cancel_handle(engine: FakeEngine) -> None:
    async def cancelled_soon() -> mnemic.CancelHandle:
        handle = mnemic.CancelHandle()
        asyncio.get_running_loop().call_later(0.05, handle.cancel)
        return handle

    async def run() -> None:
        async with mnemic.AsyncConnectionPool(engine.url, heartbeat_interval=None) as pool:
            with pytest.raises(mnemic.CancellationError):
                await pool.execute("SLEEP 5000", cancel=await cancelled_soon())
            with pytest.raises(mnemic.CancellationError):
                await pool.query("SLEEP 5000", cancel=await cancelled_soon())
            with pytest.raises(mnemic.CancellationError):
                await pool.batch(["SLEEP 5000"], cancel=await cancelled_soon())
            async with pool.connection() as lease:
                with pytest.raises(mnemic.CancellationError):
                    await lease.execute("SLEEP 5000", cancel=await cancelled_soon())
                with pytest.raises(mnemic.CancellationError):
                    await lease.query("SLEEP 5000", cancel=await cancelled_soon())
                with pytest.raises(mnemic.CancellationError):
                    await lease.batch(["SLEEP 5000"], cancel=await cancelled_soon())
                async with lease.transaction() as transaction:
                    written = await transaction.execute("WRITE 300", cancel=await cancelled_soon())
                    assert written.affected_count == 1
                    rows = await transaction.query("RETURNING 2 300", cancel=await cancelled_soon())
                    assert [row["Id"] async for row in rows] == [1, 2]
            assert pool.leased_count == 0

    asyncio.run(run())
    assert len(engine.log.cancels) >= 8


@pytest.mark.parametrize("asynchronous", [False, True], ids=["sync", "async"])
@pytest.mark.parametrize("leased", [False, True], ids=["connection", "lease"])
def test_a_ping_unanswered_within_its_timeout_raises_and_leaves_the_connection_open(
    engine: FakeEngine, asynchronous: bool, leased: bool
) -> None:
    """A ping given up on leaves its connection as it was, running statements on; its Pong, which a server sends in
    turn, is still checked against it when it comes."""

    def sync() -> None:
        with (
            mnemic.ConnectionPool(engine.url, heartbeat_interval=None, health_check=False) as pool,
            pool.connection() as lease,
            _connect(engine) as connection,
        ):
            target: mnemic.Lease | mnemic.Connection = lease if leased else connection
            engine.hang_pings = True
            started = time.monotonic()
            with pytest.raises(TimeoutError, match="Ping"):
                target.ping(0.1)
            assert time.monotonic() - started < 2
            assert not target.closed
            assert target.execute("OK").affected_count == 0

    async def asynchronously() -> None:
        async with (
            mnemic.AsyncConnectionPool(engine.url, heartbeat_interval=None, health_check=False) as pool,
            pool.connection() as lease,
            await _async_connect(engine) as connection,
        ):
            target: mnemic.AsyncLease | mnemic.AsyncConnection = lease if leased else connection
            engine.hang_pings = True
            started = time.monotonic()
            with pytest.raises(TimeoutError, match="Ping"):
                await target.ping(0.1)
            assert time.monotonic() - started < 2
            assert not target.closed
            assert (await target.execute("OK")).affected_count == 0

    if asynchronous:
        asyncio.run(asynchronously())
    else:
        sync()
