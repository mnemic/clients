# SPDX-License-Identifier: Apache-2.0
"""Cancelling one request: a timeout, a cancel handle from another thread, or an asyncio task's cancellation.

The client sends CancelRequest and reads the request's answer to its terminal frame: a write whose answer shows it
completed is reported as completed, never as cancelled; a request whose answer does not come within the cancellation
grace closes its connection, since what it did is unknown.
"""

from __future__ import annotations

import asyncio
import contextlib
import gc
import threading
import time
from collections.abc import AsyncIterator, Awaitable, Callable, Iterator
from typing import Any, Final

import pytest

import mnemic
from mnemic._client import CancelReason, PendingAnswer, Session
from mnemic._secret import Secret
from mnemic.protocol.events import RequestFailed, RowReceived
from support import harness
from support.both import eventually
from support.fake_engine import FakeEngine


@pytest.fixture
def engine() -> Iterator[FakeEngine]:
    with FakeEngine() as running:
        yield running


ENDED: Final = (mnemic.ConnectionClosedError, mnemic.ConnectionLostError)
"""What a statement raises whose connection ended before it was written, or before it was answered."""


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


def _in_a_blocking_block(session: Any) -> None:
    with session.transaction() as transaction:
        transaction.execute("INSERT A")


BEGINS: Final[dict[str, Callable[[Any], Any]]] = {
    "a batch": lambda session: session.batch(["INSERT A"]),
    "a transaction by hand": _in_a_blocking_block,
    "a transaction function": lambda session: session.run_transaction(lambda own: own.execute("INSERT A")),
    "its text": lambda session: session.execute("BEGIN TRANSACTION"),
    "the text of a migration": lambda session: session.query("BEGIN MIGRATION 1"),
    "a joined one": lambda session: session.execute("JOIN TRANSACTION '00000000-0000-0000-0000-000000000001'"),
}
"""The blocking calls of a session that open a transaction or a migration."""


@contextlib.contextmanager
def _blocking_session(engine: FakeEngine, where: str, **options: Any) -> Iterator[Any]:
    """A connection, or a lease of a pool."""
    options = {"heartbeat_interval": None, **options}
    if where == "connection":
        with mnemic.connect(engine.url, **options) as connection:
            yield connection
    else:
        with mnemic.ConnectionPool(engine.url, **options) as pool:
            with pool.connection() as lease:
                yield lease
            assert pool.execute("OK").session_state == mnemic.SessionState.NONE


@pytest.mark.parametrize("where", ["connection", "lease"])
@pytest.mark.parametrize("what", BEGINS)
@pytest.mark.parametrize("moment", ["sent", "awaited", "answered"])
def test_an_interrupt_under_a_begin_leaves_nothing_open(
    engine: FakeEngine, what: str, where: str, moment: str, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Ctrl-C once the BEGIN was written, while its answer is awaited, or as it is read: nobody is told that it
    succeeded, so the next statement must not be answered from inside its transaction."""
    engine.delays["BEGIN"] = engine.delays["JOIN"] = 0.1

    def opens(text: str) -> bool:
        return text.startswith(("BEGIN", "JOIN"))

    def answered(answer: mnemic.StatementAnswer) -> None:
        if moment == "answered" and opens(answer.mql):
            raise KeyboardInterrupt

    wait, put = mnemic.Connection._wait, mnemic.Connection._put

    def awaited(self: mnemic.Connection, answer: PendingAnswer, deadline: float | None = None) -> Any:
        if moment == "awaited" and opens(answer.mql or ""):
            assert eventually(lambda: any(map(opens, engine.log.texts())))
            raise KeyboardInterrupt
        return wait(self, answer, deadline)

    def sent(self: mnemic.Connection, data: bytes) -> None:
        put(self, data)
        if moment == "sent" and (b"BEGIN" in data or b"JOIN" in data):
            raise KeyboardInterrupt

    monkeypatch.setattr(mnemic.Connection, "_wait", awaited)
    monkeypatch.setattr(mnemic.Connection, "_put", sent)
    with _blocking_session(engine, where, on_statement_answered=answered) as session:
        with pytest.raises(KeyboardInterrupt):
            BEGINS[what](session)
        with pytest.raises(mnemic.ConnectionClosedError):
            session.execute("INSERT B")
    assert "INSERT B" not in engine.log.texts()


def test_an_interrupted_begin_leaves_the_transaction_the_session_held_before_it(
    engine: FakeEngine, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The server refuses a second BEGIN, so nothing of it is open."""

    def interrupted(self: mnemic.Connection, answer: PendingAnswer, deadline: float | None = None) -> Any:
        raise KeyboardInterrupt

    with _connect(engine) as connection:
        connection.execute("BEGIN TRANSACTION")
        monkeypatch.setattr(mnemic.Connection, "_wait", interrupted)
        with pytest.raises(KeyboardInterrupt):
            connection.execute("BEGIN TRANSACTION")
        assert not connection.closed


@pytest.mark.parametrize("held", ["its transaction", "a joined transaction"])
def test_an_interrupted_batch_whose_rollback_is_refused_closes_the_connection(
    engine: FakeEngine, held: str, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Nobody waits for that ROLLBACK, and behind its refusal the next statement would run in the transaction."""
    batch = ["INSERT A"]
    if held == "its transaction":
        engine.fail_rollbacks = "ROLLBACK_REFUSED"
    else:
        batch = ["COMMIT", "JOIN TRANSACTION '00000000-0000-0000-0000-000000000001'", "INSERT A"]
    answers = mnemic.Connection._batch_answers

    def interrupted(self: mnemic.Connection, run: Any) -> None:
        if len(run.answers) < len(batch):
            answers(self, run)
            return
        assert eventually(lambda: "INSERT A" in engine.log.texts())
        raise KeyboardInterrupt

    monkeypatch.setattr(mnemic.Connection, "_batch_answers", interrupted)
    with _connect(engine) as connection:
        with pytest.raises(KeyboardInterrupt):
            connection.batch(batch)
        with pytest.raises(ENDED):
            connection.execute("INSERT B")
        assert connection.closed


def _rolled_back_unheard() -> tuple[Session, PendingAnswer]:
    """A session in a transaction whose ROLLBACK is sent and nobody waits for."""
    session = Session()
    opened = session.connect("shop", "app", Secret("secret"))
    session.protocol.data_to_send()
    session.receive(session.protocol.receive_data(harness.connect_ok(opened.request_id)))
    began = session.execute("BEGIN TRANSACTION", None, None, own=True)
    session.protocol.data_to_send()
    session.receive(session.protocol.receive_data(harness.mql_ok(began.request_id, state=1)))
    rollback = session.execute("ROLLBACK", None, None, own=True)
    session.discard(rollback)
    return session, rollback


def test_what_ran_behind_a_refused_rollback_nobody_waits_for_is_no_success() -> None:
    """The refusal and the answers behind it often come in one read. The end of the connection rolls back the
    transaction those statements ran in, unless the session only joined it, so nothing says what became of them."""
    session, rollback = _rolled_back_unheard()
    write = session.execute("INSERT B", None, None)
    later = session.execute("INSERT C", None, None)
    session.protocol.data_to_send()
    frames = harness.error(rollback.request_id, "ROLLBACK_REFUSED", state=1)
    frames += harness.mql_ok(write.request_id, state=1, kind=1, count=1)
    session.receive(session.protocol.receive_data(frames))
    assert not session.usable
    for answer in (write, later):
        assert isinstance(answer.terminal, RequestFailed)
        assert answer.terminal.written
        assert "ROLLBACK" in str(answer.terminal.error)
    assert isinstance(write.terminal, RequestFailed)
    assert "so what the request did is unknown" in str(write.terminal.error)
    with pytest.raises(mnemic.ConnectionClosedError):
        session.check_open()


def test_a_refused_rollback_with_nothing_left_to_roll_back_keeps_the_connection() -> None:
    session, rollback = _rolled_back_unheard()
    write = session.execute("INSERT B", None, None)
    session.protocol.data_to_send()
    frames = harness.error(rollback.request_id, "INVALID_TRANSACTION_STATE", state=0)
    frames += harness.mql_ok(write.request_id, state=0, kind=1, count=1)
    session.receive(session.protocol.receive_data(frames))
    assert session.usable
    assert not isinstance(write.terminal, RequestFailed)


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


async def _in_a_block(session: Any) -> None:
    async with session.transaction() as transaction:
        await transaction.execute("INSERT A")


async def _in_a_function(session: Any) -> None:
    await session.run_transaction(lambda transaction: transaction.execute("INSERT A"))


OPENS: Final[dict[str, Callable[[Any], Awaitable[Any]]]] = {
    "a batch": lambda session: session.batch(["INSERT A"]),
    "a transaction by hand": _in_a_block,
    "a transaction function": _in_a_function,
    "its text": lambda session: session.execute("BEGIN TRANSACTION"),
    "the text of a migration": lambda session: session.query("BEGIN MIGRATION 1"),
}
"""The calls of a session that begin a transaction or a migration."""


@contextlib.asynccontextmanager
async def _session_of(engine: FakeEngine, where: str, **options: Any) -> AsyncIterator[Any]:
    """A connection, or a lease of a pool."""
    options = {"heartbeat_interval": None, **options}
    if where == "connection":
        async with await mnemic.AsyncConnection.connect(engine.url, **options) as connection:
            yield connection
    else:
        async with mnemic.AsyncConnectionPool(engine.url, **options) as pool, pool.connection() as lease:
            yield lease


@contextlib.asynccontextmanager
async def _cancelled(engine: FakeEngine, what: Awaitable[Any], word: str) -> AsyncIterator[None]:
    """Cancel the task of a call once the engine read the statement `word` of it."""
    before = engine.log.texts().count(word)
    task = asyncio.ensure_future(what)
    await asyncio.to_thread(eventually, lambda: engine.log.texts().count(word) > before)
    yield
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task


@pytest.mark.parametrize("where", ["connection", "lease"])
@pytest.mark.parametrize("what", OPENS)
def test_a_task_cancelled_before_its_begin_is_answered_leaves_nothing_open(
    engine: FakeEngine, what: str, where: str
) -> None:
    """The BEGIN succeeds all the same, and the next statement would run in a transaction nobody commits."""
    engine.delays["BEGIN"] = 0.1
    begin = "BEGIN MIGRATION 1" if "migration" in what else "BEGIN TRANSACTION"

    async def run() -> None:
        async with _session_of(engine, where) as session:
            async with _cancelled(engine, OPENS[what](session), begin):
                pass
            outcome = await session.execute("INSERT B")
            assert outcome.session_state == mnemic.SessionState.NONE

    asyncio.run(run())
    texts = engine.log.texts()
    assert texts[:3] == [begin, "ROLLBACK", "INSERT B"]


@pytest.mark.parametrize("what", OPENS)
def test_a_task_cancelled_as_its_begin_is_answered_leaves_nothing_open(engine: FakeEngine, what: str) -> None:
    """Its answer was read, and the task that waits for it is cancelled before it goes on."""
    tasks: list[asyncio.Task[Any]] = []

    def answered(answer: mnemic.StatementAnswer) -> None:
        if answer.mql.startswith("BEGIN"):
            tasks[0].cancel()

    async def run() -> None:
        async with _session_of(engine, "connection", on_statement_answered=answered) as session:
            tasks.append(asyncio.ensure_future(OPENS[what](session)))
            with pytest.raises(asyncio.CancelledError):
                await tasks[0]
            assert (await session.execute("INSERT B")).session_state == mnemic.SessionState.NONE

    asyncio.run(run())
    assert engine.log.texts()[1:] == ["ROLLBACK", "INSERT B"]


def test_a_cancelled_begin_leaves_the_transaction_the_session_held_before_it(engine: FakeEngine) -> None:
    """The server refuses a second BEGIN, so there is nothing of it to roll back."""
    engine.delays["BEGIN"] = 0.1

    async def run() -> None:
        async with _session_of(engine, "connection") as session:
            await session.execute("BEGIN TRANSACTION")
            async with _cancelled(engine, session.batch(["INSERT A"]), "BEGIN TRANSACTION"):
                pass
            await session.execute("INSERT B")

    asyncio.run(run())
    assert "ROLLBACK" not in engine.log.texts()


@pytest.mark.parametrize("batch", [False, True])
def test_a_task_cancelled_while_a_join_is_unanswered_closes_the_connection(engine: FakeEngine, batch: bool) -> None:
    """No ROLLBACK ends a transaction the session joined, which only its creator ends."""
    engine.delays["JOIN"] = 0.1
    join = "JOIN TRANSACTION '00000000-0000-0000-0000-000000000001'"

    async def run() -> None:
        async with _session_of(engine, "connection") as session:
            async with _cancelled(engine, session.batch(["COMMIT", join]) if batch else session.execute(join), join):
                pass
            with pytest.raises(mnemic.ConnectionClosedError):
                await session.execute("INSERT B")

    asyncio.run(run())
    assert "INSERT B" not in engine.log.texts()


@pytest.mark.parametrize("ends", ["COMMIT", "ROLLBACK"])
def test_a_task_cancelled_before_the_end_of_its_transaction_ran_leaves_nothing_open(
    engine: FakeEngine, ends: str
) -> None:
    """The end waits behind another task's statement. Cancelled there, it would never run, and the transaction would
    refuse every statement of the connection."""

    async def run() -> None:
        async with _session_of(engine, "connection") as session:
            transaction = session.transaction()
            await transaction.begin()
            busy = asyncio.ensure_future(transaction.execute("SLEEP 200"))
            await asyncio.to_thread(eventually, lambda: "SLEEP 200" in engine.log.texts())
            task = asyncio.ensure_future(transaction.commit() if ends == "COMMIT" else transaction.rollback())
            await asyncio.sleep(0.05)
            task.cancel()
            with pytest.raises(asyncio.CancelledError):
                await task
            await busy
            assert (await session.execute("INSERT B")).session_state == mnemic.SessionState.NONE

    asyncio.run(run())


@pytest.mark.parametrize("at_once", [True, False])
@pytest.mark.parametrize("what", ["a batch", "a transaction by hand", "a transaction function"])
def test_a_cancelled_task_whose_rollback_is_refused_closes_the_connection(
    engine: FakeEngine, what: str, at_once: bool
) -> None:
    """Nobody waits for that ROLLBACK, and behind its refusal the next statement would run in the transaction."""
    engine.delays["BEGIN"] = 0.1
    engine.fail_rollbacks = "ROLLBACK_REFUSED"

    async def run() -> None:
        async with _session_of(engine, "connection") as session:
            async with _cancelled(engine, OPENS[what](session), "BEGIN TRANSACTION"):
                pass
            if not at_once:
                await asyncio.to_thread(eventually, lambda: session.closed)
            with pytest.raises(ENDED):
                await session.execute("INSERT B")
            assert session.closed

    asyncio.run(run())


def test_a_task_cancelled_as_its_rollback_is_refused_leaves_nothing_open(engine: FakeEngine) -> None:
    """The refusal was read, and the task that waits for it is cancelled before it hears of it."""
    engine.fail_rollbacks = "ROLLBACK_REFUSED"
    tasks: list[asyncio.Task[Any]] = []

    def answered(answer: mnemic.StatementAnswer) -> None:
        if answer.mql == "ROLLBACK" and not tasks[0].cancelling():
            tasks[0].cancel()

    async def run() -> None:
        async with _session_of(engine, "connection", on_statement_answered=answered) as session:
            transaction = session.transaction()
            await transaction.begin()
            tasks.append(asyncio.ensure_future(transaction.rollback()))
            with pytest.raises(asyncio.CancelledError):
                await tasks[0]
            with pytest.raises(ENDED):
                await session.execute("INSERT B")

    asyncio.run(run())


async def _runs(engine: FakeEngine, word: str) -> None:
    """Wait until the engine runs a statement."""
    assert await asyncio.to_thread(eventually, lambda: word in engine.log.texts())


async def _sent(what: Awaitable[Any]) -> asyncio.Future[Any]:
    """The task of a call whose statement was sent and waits behind the one the engine runs."""
    task = asyncio.ensure_future(what)
    await asyncio.sleep(0.05)
    assert not task.done()
    return task


async def _cancelled_behind(what: Awaitable[Any]) -> None:
    """Cancel the task of a call whose statement waits behind the one the engine runs."""
    task = await _sent(what)
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task


async def _hears_of_the_end(engine: FakeEngine, session: Any, *pending: Awaitable[Any]) -> None:
    """Every other task on the connection is told that it ended, and no ROLLBACK was sent into what it holds."""
    for call in pending:
        with pytest.raises(mnemic.ConnectionLostError):
            await call
    with pytest.raises(ENDED):
        await session.execute("INSERT C")
    assert session.closed
    assert "ROLLBACK" not in engine.log.texts()
    assert "INSERT C" not in engine.log.texts()


@pytest.mark.parametrize("where", ["connection", "lease"])
@pytest.mark.parametrize("what", ["a transaction", "a batch"])
def test_a_cancelled_commit_leaves_alone_what_another_task_began_behind_it(
    engine: FakeEngine, what: str, where: str
) -> None:
    """The server lets a BEGIN run behind a COMMIT, so a ROLLBACK behind both would end the other task's transaction."""
    engine.delays["COMMIT"] = 0.3

    async def run() -> None:
        async with _session_of(engine, where) as session:
            one, two = session.transaction(), session.transaction()
            if what == "a transaction":
                await one.begin()
            commits = one.commit() if what == "a transaction" else session.batch(["INSERT A", "COMMIT", "INSERT A"])
            async with _cancelled(engine, commits, "COMMIT"):
                begun = await _sent(two.begin())
            await _hears_of_the_end(engine, session, begun)

    asyncio.run(run())


@pytest.mark.parametrize("where", ["connection", "lease"])
def test_a_cancelled_begin_leaves_alone_what_another_task_began_before_it(engine: FakeEngine, where: str) -> None:
    """The server refuses the second BEGIN, so a ROLLBACK behind it would end the first one's transaction."""
    engine.delays["BEGIN"] = 0.3

    async def run() -> None:
        async with _session_of(engine, where) as session:
            begun = asyncio.ensure_future(session.transaction().begin())
            await _runs(engine, "BEGIN TRANSACTION")
            await _cancelled_behind(session.batch(["INSERT B"]))
            await _hears_of_the_end(engine, session, begun)

    asyncio.run(run())


@pytest.mark.parametrize("where", ["connection", "lease"])
def test_a_cancelled_begin_leaves_alone_the_transaction_a_statement_is_running_in(
    engine: FakeEngine, where: str
) -> None:
    """Only a COMMIT or a ROLLBACK ends that transaction, so the server refuses the BEGIN: nothing is sent behind."""

    async def run() -> None:
        async with _session_of(engine, where) as session:
            transaction = session.transaction()
            await transaction.begin()
            busy = asyncio.ensure_future(transaction.execute("WRITE 300"))
            await _runs(engine, "WRITE 300")
            await _cancelled_behind(session.batch(["INSERT B"]))
            assert (await busy).session_state == mnemic.SessionState.TRANSACTION
            assert not session.closed
            assert "ROLLBACK" not in engine.log.texts()
            await transaction.rollback()

    asyncio.run(run())


def test_a_cancelled_begin_leaves_alone_what_another_task_began_behind_it(engine: FakeEngine) -> None:
    """The first BEGIN may fail, and then the second one's transaction is what a ROLLBACK would end."""
    engine.delays["BEGIN"] = 0.3

    async def run() -> None:
        async with _session_of(engine, "connection") as session:
            async with _cancelled(engine, session.batch(["INSERT A"]), "BEGIN TRANSACTION"):
                begun = await _sent(session.transaction().begin())
            await _hears_of_the_end(engine, session, begun)

    asyncio.run(run())


def test_a_begin_the_server_surely_refuses_does_not_count_as_one_behind(engine: FakeEngine) -> None:
    """Another task's BEGIN inside the transaction that a COMMIT ends later costs nobody the connection."""
    engine.delays["COMMIT"] = 0.3

    async def run() -> None:
        async with _session_of(engine, "connection") as session:
            transaction = session.transaction()
            await transaction.begin()
            busy = asyncio.ensure_future(transaction.execute("WRITE 100"))
            await _runs(engine, "WRITE 100")
            await _cancelled_behind(session.execute("BEGIN TRANSACTION"))
            await busy
            async with _cancelled(engine, session.execute("COMMIT"), "COMMIT"):
                pass
            assert (await session.execute("INSERT B")).session_state == mnemic.SessionState.NONE

    asyncio.run(run())


def _other_begins(engine: FakeEngine, begin: Callable[[], None]) -> threading.Thread:
    """A thread that begins a transaction behind the COMMIT that runs."""

    def run() -> None:
        assert eventually(lambda: "COMMIT" in engine.log.texts())
        begin()

    thread = threading.Thread(target=run)
    thread.start()
    return thread


COMMITS: Final = ["a transaction", "a batch", "a batch that commits itself", "a batch given up"]
"""What fails once another caller began a transaction behind its COMMIT."""


@pytest.mark.parametrize("what", COMMITS)
def test_what_fails_behind_its_commit_leaves_alone_what_another_thread_began(engine: FakeEngine, what: str) -> None:
    """A COMMIT the server refuses ended its transaction, as one that succeeded did, so what the session holds by the
    last answer is another caller's."""
    engine.delays["COMMIT"] = 0.3
    engine.refuse_commits = engine.refusals_wait = what in ("a transaction", "a batch")

    def interrupted(answer: mnemic.StatementAnswer) -> None:
        if answer.mql == "COMMIT":
            handle.cancel()

    handle = mnemic.CancelHandle()
    with _connect(engine, on_statement_answered=interrupted) as connection:
        other = connection.transaction()
        thread = _other_begins(engine, other.begin)
        if what == "a transaction":
            mine = connection.transaction()
            mine.begin()
            with pytest.raises(mnemic.ConflictError):
                mine.commit()
        elif what == "a batch":
            with pytest.raises(mnemic.ConflictError):
                connection.batch(["INSERT A"])
        elif what == "a batch that commits itself":
            with pytest.raises(mnemic.BatchError):
                connection.batch(["INSERT A", "COMMIT", "READ_FAIL USER NOT_FOUND"])
        else:
            with pytest.raises(mnemic.BatchError):
                connection.batch(["INSERT A", "COMMIT", "INSERT A"], cancel=handle)
        thread.join()
        engine.refuse_commits = engine.refusals_wait = False
        assert other.execute("INSERT B").session_state == mnemic.SessionState.TRANSACTION
        other.commit()
    assert "ROLLBACK" not in engine.log.texts()


def test_an_interrupt_under_a_commit_of_a_batch_leaves_alone_what_another_thread_began_behind_it(
    engine: FakeEngine, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The COMMIT is unanswered, so nobody knows whose transaction a ROLLBACK would end, and the connection closes."""
    engine.delays["COMMIT"] = 0.5
    answers = mnemic.Connection._batch_answers
    ended: list[BaseException] = []

    def interrupted(self: mnemic.Connection, run: Any) -> None:
        if len(run.answers) < 2:
            answers(self, run)
            return
        assert eventually(
            lambda: any(answer.mql == "BEGIN TRANSACTION" for answer in list(self._session.answers.values()))
        )
        raise KeyboardInterrupt

    monkeypatch.setattr(mnemic.Connection, "_batch_answers", interrupted)
    with _connect(engine) as connection:

        def begin() -> None:
            try:
                connection.transaction().begin()
            except ENDED as error:
                ended.append(error)

        thread = _other_begins(engine, begin)
        with pytest.raises(KeyboardInterrupt):
            connection.batch(["INSERT A", "COMMIT", "INSERT A"])
        thread.join()
        assert connection.closed
    assert len(ended) == 1
    assert "ROLLBACK" not in engine.log.texts()


@pytest.mark.parametrize("what", COMMITS)
def test_what_fails_behind_its_commit_leaves_alone_what_another_task_began(engine: FakeEngine, what: str) -> None:
    engine.delays["COMMIT"] = 0.3
    engine.refuse_commits = engine.refusals_wait = what in ("a transaction", "a batch")

    async def fails(connection: mnemic.AsyncConnection) -> None:
        if what == "a transaction":
            mine = connection.transaction()
            await mine.begin()
            await mine.commit()
        elif what == "a batch":
            await connection.batch(["INSERT A"])
        elif what == "a batch that commits itself":
            await connection.batch(["INSERT A", "COMMIT", "READ_FAIL USER NOT_FOUND"])
        else:
            await connection.batch(["INSERT A", "COMMIT", "WRITE 300"])

    async def run() -> None:
        async with _session_of(engine, "connection") as connection:
            task = asyncio.ensure_future(fails(connection))
            await _runs(engine, "COMMIT")
            other = connection.transaction()
            await other.begin()
            if what == "a batch given up":
                await _runs(engine, "WRITE 300")
                task.cancel()
            with pytest.raises((mnemic.ConflictError, mnemic.BatchError, asyncio.CancelledError)):
                await task
            engine.refuse_commits = engine.refusals_wait = False
            assert "ROLLBACK" not in engine.log.texts()
            assert not connection.closed
            await other.rollback()

    asyncio.run(run())


ENDS_ITSELF: Final = {
    "a COMMIT": ["INSERT A", "COMMIT"],
    "a COMMIT and a statement behind it": ["INSERT A", "COMMIT", "INSERT A"],
}
"""Batches whose last boundary ends their transaction."""


@pytest.mark.parametrize("last", ENDS_ITSELF)
def test_a_batch_that_ended_itself_sends_no_commit_into_what_another_thread_began(
    engine: FakeEngine, last: str
) -> None:
    """The answers of its COMMIT and of the other's BEGIN come in one read, so the session holds a transaction as the
    batch goes on: the other caller's, of which a COMMIT would save half."""
    engine.delays["COMMIT"] = 0.3
    engine.commits_wait = True
    with _connect(engine) as connection:
        other = connection.transaction()
        thread = _other_begins(engine, other.begin)
        assert len(connection.batch(ENDS_ITSELF[last])) == len(ENDS_ITSELF[last])
        thread.join()
        assert engine.log.texts().count("COMMIT") == 1
        assert other.execute("INSERT B").session_state == mnemic.SessionState.TRANSACTION
        other.commit()
    assert "ROLLBACK" not in engine.log.texts()


@pytest.mark.parametrize("last", ENDS_ITSELF)
def test_a_batch_that_ended_itself_sends_no_commit_into_what_another_task_began(engine: FakeEngine, last: str) -> None:
    engine.delays["COMMIT"] = 0.3
    engine.commits_wait = True

    async def run() -> None:
        async with _session_of(engine, "connection") as connection:
            task = asyncio.ensure_future(connection.batch(ENDS_ITSELF[last]))
            await _runs(engine, "COMMIT")
            other = connection.transaction()
            await other.begin()
            assert len(await task) == len(ENDS_ITSELF[last])
            assert engine.log.texts().count("COMMIT") == 1
            assert (await other.execute("INSERT B")).session_state == mnemic.SessionState.TRANSACTION
            await other.commit()

    asyncio.run(run())
    assert "ROLLBACK" not in engine.log.texts()


GOES_ON: Final = {
    "refused": ["INSERT A", "COMMIT", "INSERT B", "READ_FAIL USER NOT_FOUND", "INSERT C"],
    "never answered": ["INSERT A", "COMMIT", "INSERT B", "HANG", "INSERT C"],
}
"""Batches that go on behind their COMMIT and stop at their fourth statement: the server refuses it, or the caller
cancels it and no answer comes."""


def _stopped_in_what_another_began(engine: FakeEngine, stopped: mnemic.BatchError, how: str) -> None:
    """Nothing went out behind the statement that failed, and one without an answer may be saved."""
    assert stopped.index == 3
    before = stopped.outcomes[2]
    assert isinstance(before, mnemic.Outcome)
    assert before.session_state == mnemic.SessionState.TRANSACTION, "it ran in the other's transaction"
    assert "INSERT C" not in engine.log.texts()
    if how == "refused":
        assert isinstance(stopped.error, mnemic.ServerError)
    else:
        assert type(stopped.error) is mnemic.ConnectionLostError
        assert "so it may have been saved though its answer was lost" in str(stopped)


@pytest.mark.parametrize("how", GOES_ON)
def test_in_what_another_thread_began_a_batch_sends_nothing_behind_a_statement_that_failed(
    engine: FakeEngine, how: str
) -> None:
    """The other caller may end its transaction at any time, and what stands behind the failure would then be saved."""
    engine.delays["COMMIT"] = 0.3
    engine.commits_wait = True
    handle = mnemic.CancelHandle()

    def cancel() -> None:
        assert eventually(lambda: "HANG" in engine.log.texts())
        handle.cancel()

    with _connect(engine, cancel_grace=0.2) as connection:
        other = connection.transaction()
        thread = _other_begins(engine, other.begin)
        if how == "never answered":
            threading.Thread(target=cancel, daemon=True).start()
        with pytest.raises(mnemic.BatchError) as raised:
            connection.batch(GOES_ON[how], cancel=handle)
        thread.join()
        _stopped_in_what_another_began(engine, raised.value, how)
        if how == "refused":
            other.commit()


@pytest.mark.parametrize("how", GOES_ON)
def test_in_what_another_task_began_a_batch_sends_nothing_behind_a_statement_that_failed(
    engine: FakeEngine, how: str
) -> None:
    engine.delays["COMMIT"] = 0.3
    engine.commits_wait = True
    handle = mnemic.CancelHandle()

    async def run() -> None:
        async with _session_of(engine, "connection", cancel_grace=0.2) as connection:
            task = asyncio.ensure_future(connection.batch(GOES_ON[how], cancel=handle))
            await _runs(engine, "COMMIT")
            other = connection.transaction()
            await other.begin()
            if how == "never answered":
                await _runs(engine, "HANG")
                handle.cancel()
            with pytest.raises(mnemic.BatchError) as raised:
                await task
            _stopped_in_what_another_began(engine, raised.value, how)
            if how == "refused":
                await other.commit()

    asyncio.run(run())


BEGINS_AGAIN: Final = ["INSERT A", "COMMIT", "BEGIN TRANSACTION", "INSERT A"]


def _begins(engine: FakeEngine) -> int:
    return engine.log.texts().count("BEGIN TRANSACTION")


def test_a_batch_interrupted_at_a_begin_that_is_refused_leaves_alone_what_another_thread_began(
    engine: FakeEngine, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The other's transaction is in the way of the batch's second one, and the batch holds nothing to roll back."""
    engine.delays["COMMIT"] = engine.delays["BEGIN"] = 0.3
    engine.commits_wait = True
    answers = mnemic.Connection._batch_answers

    def interrupted(self: mnemic.Connection, run: Any) -> None:
        if len(run.answers) == 3:
            assert eventually(lambda: _begins(engine) == 3)
            raise KeyboardInterrupt
        answers(self, run)

    monkeypatch.setattr(mnemic.Connection, "_batch_answers", interrupted)
    with _connect(engine) as connection:
        other = connection.transaction()
        thread = _other_begins(engine, other.begin)
        with pytest.raises(KeyboardInterrupt):
            connection.batch(BEGINS_AGAIN)
        thread.join()
        assert other.execute("INSERT B").session_state == mnemic.SessionState.TRANSACTION
        other.commit()
    assert "ROLLBACK" not in engine.log.texts()


def test_a_batch_cancelled_at_a_begin_that_is_refused_leaves_alone_what_another_task_began(engine: FakeEngine) -> None:
    engine.delays["COMMIT"] = engine.delays["BEGIN"] = 0.3
    engine.commits_wait = True

    async def run() -> None:
        async with _session_of(engine, "connection") as connection:
            task = asyncio.ensure_future(connection.batch(BEGINS_AGAIN))
            await _runs(engine, "COMMIT")
            other = connection.transaction()
            await other.begin()
            assert await asyncio.to_thread(eventually, lambda: _begins(engine) == 3)
            task.cancel()
            with pytest.raises(asyncio.CancelledError):
                await task
            assert (await other.execute("INSERT B")).session_state == mnemic.SessionState.TRANSACTION
            await other.commit()

    asyncio.run(run())
    assert "ROLLBACK" not in engine.log.texts()


def test_a_begin_behind_a_statement_of_a_migration_is_not_surely_refused() -> None:
    """That statement may fail, which ends the migration, and then the BEGIN begins a transaction."""
    session = Session()
    opened = session.connect("shop", "app", Secret("secret"))
    session.protocol.data_to_send()
    session.receive(session.protocol.receive_data(harness.connect_ok(opened.request_id)))
    began = session.execute("BEGIN MIGRATION 1", None, None)
    session.protocol.data_to_send()
    session.receive(session.protocol.receive_data(harness.mql_ok(began.request_id, state=4)))
    assert session.execute("BEGIN TRANSACTION", None, None, own=True).refused
    session.execute("CREATE COLLECTION A", None, None)
    begin = session.execute("BEGIN TRANSACTION", None, None, own=True)
    assert not begin.refused
    assert not session.left_alone(begin)


def test_a_pool_gives_no_connection_on_whose_cancelled_begin_met_another_tasks(engine: FakeEngine) -> None:
    engine.delays["BEGIN"] = 0.3

    async def run() -> None:
        async with mnemic.AsyncConnectionPool(engine.url, max_size=1, heartbeat_interval=None) as pool:
            async with pool.connection() as lease:
                begun = asyncio.ensure_future(lease.transaction().begin())
                await _runs(engine, "BEGIN TRANSACTION")
                await _cancelled_behind(lease.batch(["INSERT B"]))
            with pytest.raises(ENDED):
                await begun
            assert (await pool.execute("INSERT C")).session_state == mnemic.SessionState.NONE

    asyncio.run(run())


@pytest.mark.parametrize("first", ["a batch", "a commit"])
def test_a_task_that_gives_up_again_and_again_keeps_its_connection(engine: FakeEngine, first: str) -> None:
    """Behind a ROLLBACK nobody waits for the session holds nothing, so the next one meets only what began last."""
    engine.delays["BEGIN"] = engine.delays["COMMIT"] = 0.2

    async def run() -> None:
        async with _session_of(engine, "connection") as session:
            if first == "a commit":
                transaction = session.transaction()
                await transaction.begin()
                async with _cancelled(engine, transaction.commit(), "COMMIT"):
                    pass
            for _ in range(3):
                async with _cancelled(engine, session.batch(["INSERT A"]), "BEGIN TRANSACTION"):
                    pass
            assert (await session.execute("INSERT B")).session_state == mnemic.SessionState.NONE

    asyncio.run(run())
    assert engine.log.texts()[-3:] == ["BEGIN TRANSACTION", "ROLLBACK", "INSERT B"]


@pytest.mark.parametrize("waits", [True, False])
def test_a_begin_cancelled_behind_another_statement_keeps_the_connection_when_nobody_waits_for_that(
    engine: FakeEngine, waits: bool
) -> None:
    """Cancelled before it ran, it began nothing, and the ROLLBACK behind it is refused."""

    async def run() -> None:
        async with _session_of(engine, "connection") as session:
            busy = asyncio.ensure_future(session.execute("WRITE 300"))
            await _runs(engine, "WRITE 300")
            if not waits:
                busy.cancel()
                with pytest.raises(asyncio.CancelledError):
                    await busy
            await _cancelled_behind(session.batch(["INSERT A"]))
            if waits:
                await _hears_of_the_end(engine, session, busy)
            else:
                assert (await session.execute("INSERT B")).session_state == mnemic.SessionState.NONE

    asyncio.run(run())
    if not waits:
        assert engine.log.texts() == ["WRITE 300", "BEGIN TRANSACTION", "ROLLBACK", "INSERT B"]


@pytest.mark.parametrize("early", [True, False])
def test_a_task_cancelled_while_its_subscribe_is_unanswered_leaves_no_subscription(
    engine: FakeEngine, early: bool
) -> None:
    engine.delays["SUBSCRIBE"] = 0.1
    tasks: list[asyncio.Task[Any]] = []

    def answered(answer: mnemic.StatementAnswer) -> None:
        if answer.mql.startswith("SUBSCRIBE") and not early:
            tasks[0].cancel()

    async def run() -> None:
        async with _session_of(engine, "connection", on_statement_answered=answered) as session:
            tasks.append(asyncio.ensure_future(session.subscribe("SUBSCRIBE TO Orders")))
            if early:
                await asyncio.to_thread(eventually, lambda: "SUBSCRIBE TO Orders" in engine.log.texts())
                tasks[0].cancel()
            with pytest.raises(asyncio.CancelledError):
                await tasks[0]
            await session.execute("OK")
            assert (await session.execute("OK")).session_state == mnemic.SessionState.NONE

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
