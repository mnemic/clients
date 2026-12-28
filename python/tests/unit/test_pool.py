# SPDX-License-Identifier: Apache-2.0
"""Connection pools, synchronous and asynchronous, against the fake engine.

A pool holds connections of one URL and one set of options: a lease is exclusive, a session that holds state is reset
before it is leased again, a reused connection is probed unless the server spoke on it moments ago, a connection that
failed or that the server ended is never leased again, an acquire waits its turn up to its timeout, idle connections
are evicted, and closing the pool drains its leases.
"""

from __future__ import annotations

import asyncio
import contextlib
import os
import sys
import threading
import time
from collections.abc import Awaitable, Callable, Iterator, Mapping
from dataclasses import dataclass
from typing import Any

import pytest

import mnemic
from mnemic import _sync_servers
from mnemic._client import PendingAnswer
from mnemic._telemetry import error_type
from mnemic.protocol.connection import MAX_PENDING_REQUESTS
from support.fake_engine import FakeEngine


@pytest.fixture
def engine() -> Iterator[FakeEngine]:
    with FakeEngine() as running:
        yield running


def _pool(engine: FakeEngine, **options: object) -> mnemic.ConnectionPool:
    return mnemic.ConnectionPool(engine.url, heartbeat_interval=None, **options)  # type: ignore[arg-type]


def _until(condition: object, seconds: float = 2.0) -> None:
    deadline = time.monotonic() + seconds
    while not condition():  # type: ignore[operator]
        if time.monotonic() > deadline:
            raise AssertionError("The condition did not come true in time.")
        time.sleep(0.01)


# Synchronous


def test_leases_reuse_one_connection(engine: FakeEngine) -> None:
    with _pool(engine) as pool:
        with pool.connection() as first:
            first.execute("OK")
        with pool.connection() as second:
            assert second._connection is first._connection
        assert engine.log.connects == 1
        assert (pool.size, pool.idle_count, pool.leased_count) == (1, 1, 0)


def test_session_holding_state_is_reset_before_its_next_lease(engine: FakeEngine) -> None:
    with _pool(engine) as pool:
        with pool.connection() as connection:
            connection.execute("SET STATEMENT TIMEOUT '5s'")
            assert connection.needs_reset
        assert engine.log.resets == 1
        with pool.connection() as connection:
            assert not connection.needs_reset
            assert connection.session_state is mnemic.SessionState.NONE
            connection.execute("OK")
        assert engine.log.resets == 1


def test_connection_resets_its_session_when_asked(engine: FakeEngine) -> None:
    with mnemic.connect(engine.url, heartbeat_interval=None) as connection:
        connection.execute("BEGIN TRANSACTION")
        before = connection.needs_reset
        connection.reset()
        assert (before, connection.needs_reset, engine.log.resets) == (True, False, 1)


def test_reused_connection_is_probed_unless_the_server_spoke_moments_ago(engine: FakeEngine) -> None:
    with _pool(engine, health_check_bypass=0.0) as pool:
        for _ in range(3):
            with pool.connection() as connection:
                connection.execute("OK")
        assert engine.log.pings == 2
    with FakeEngine() as quiet, _pool(quiet, health_check_bypass=60.0) as pool:
        for _ in range(3):
            with pool.connection() as connection:
                connection.execute("OK")
        assert quiet.log.pings == 0


@pytest.mark.parametrize("asynchronous", [False, True], ids=["sync", "async"])
@pytest.mark.parametrize("bound", ["probe", "reset"])
def test_a_connection_the_pool_closes_for_a_bound_ends_for_that_bound(
    engine: FakeEngine, bound: str, asynchronous: bool
) -> None:
    """A probe or a reset that is not answered within its bound closes its connection for that bound, which every later
    refusal on it reports as its cause, so telemetry reports a statement there as a `Timeout`."""
    options = {"health_check_bypass": 0.0, "health_check_timeout": 0.05, "reset_timeout": 0.05}
    statement = "OK" if bound == "probe" else "SET STATEMENT TIMEOUT '5s'"

    def run() -> object:
        with _pool(engine, **options) as pool:
            with pool.connection() as first:
                first.execute(statement)
                engine.hang_pings = engine.hang_resets = True
            with pool.connection() as second:
                assert second._connection is not first._connection
            return first._connection

    async def run_async() -> object:
        async with _async_pool(engine, **options) as pool:
            async with pool.connection() as first:
                await first.execute(statement)
                engine.hang_pings = engine.hang_resets = True
            async with pool.connection() as second:
                assert second._connection is not first._connection
            return first._connection

    closed = asyncio.run(run_async()) if asynchronous else run()
    assert isinstance(closed, (mnemic.Connection, mnemic.AsyncConnection))
    with pytest.raises(mnemic.ConnectionClosedError) as refused:
        closed._session.check_open()
    assert isinstance(refused.value.__cause__, TimeoutError)
    assert error_type(refused.value, sent=False) == "Timeout"


def test_failed_connection_is_never_leased_again(engine: FakeEngine) -> None:
    with _pool(engine) as pool:
        with pool.connection() as broken:
            engine.drop_all()
            with pytest.raises(mnemic.MnemicError):
                broken.execute("OK")
        with pool.connection() as fresh:
            assert fresh._connection is not broken._connection
            fresh.execute("OK")
        assert engine.log.connects == 2


def test_idle_connection_the_server_ended_is_discarded_at_acquire(engine: FakeEngine) -> None:
    with _pool(engine, health_check_bypass=60.0) as pool:
        with pool.connection() as first:
            first.execute("OK")
        engine.drop_all()
        time.sleep(0.1)
        with pool.connection() as second:
            assert second._connection is not first._connection
            second.execute("OK")


def test_acquire_waits_up_to_its_timeout(engine: FakeEngine) -> None:
    with _pool(engine, max_size=1, acquire_timeout=0.1) as pool, pool.connection():
        started = time.monotonic()
        with pytest.raises(mnemic.PoolExhaustedError) as exhausted:
            pool.acquire()
        assert 0.09 < time.monotonic() - started < 2
        assert (exhausted.value.port, exhausted.value.db_name, exhausted.value.max_size) == (engine.port, "shop", 1)


def test_waiters_are_served_in_the_order_they_came(engine: FakeEngine) -> None:
    order: list[int] = []
    with _pool(engine, max_size=1, acquire_timeout=10) as pool:
        held = pool.acquire()

        def wait(index: int) -> None:
            with pool.connection():
                order.append(index)

        threads = []
        for index in range(4):
            thread = threading.Thread(target=wait, args=(index,))
            thread.start()
            threads.append(thread)
            _until(lambda count=index + 1: pool.waiting == count)
        held.release()
        for thread in threads:
            thread.join(5)
    assert order == [0, 1, 2, 3]


def test_idle_connections_are_evicted(engine: FakeEngine) -> None:
    with _pool(engine, idle_timeout=0.1, eviction_interval=0.05) as pool:
        with pool.connection() as connection:
            connection.execute("OK")
        _until(lambda: pool.size == 0)
        assert connection._connection.closed


def test_close_waits_for_leases_to_return(engine: FakeEngine) -> None:
    pool = _pool(engine)
    leased = pool.acquire()
    closing = threading.Thread(target=pool.close, kwargs={"timeout": 5})
    closing.start()
    time.sleep(0.2)
    assert closing.is_alive()
    with pytest.raises(mnemic.InterfaceError, match="closed"):
        pool.acquire()
    leased.release()
    closing.join(5)
    assert not closing.is_alive()
    assert leased._connection.closed


def test_close_closes_leases_past_its_timeout(engine: FakeEngine) -> None:
    pool = _pool(engine)
    leased = pool.acquire()
    pool.close(timeout=0.1)
    assert leased._connection.closed
    leased.release()


def test_close_leaves_no_thread_of_the_pool(engine: FakeEngine, monkeypatch: pytest.MonkeyPatch) -> None:
    evict = _sync_servers._evict

    def ends_late(*given: Any) -> None:
        evict(*given)
        time.sleep(0.3)

    monkeypatch.setattr(_sync_servers, "_evict", ends_late)
    before = set(threading.enumerate())

    def threads() -> list[str]:
        """The client's threads this test started; the engine's, which it started too, have other names."""
        return [each.name for each in set(threading.enumerate()) - before if each.name.startswith("mnemic-")]

    pool = _pool(engine)
    pool.execute("WRITE 1")
    assert "mnemic-pool-eviction" in threads()
    pool.close()
    assert threads() == []


def test_connection_returned_mid_answer_is_closed(engine: FakeEngine) -> None:
    with _pool(engine) as pool:
        with pool.connection() as connection:
            rows = connection.query("ROWS 1000 5")
            next(rows)
        assert connection._connection.closed
        with pool.connection() as again:
            assert again._connection is not connection._connection
            assert again.execute("OK").affected_count == 0
        assert engine.log.connects == 2


def test_pool_runs_a_statement_on_a_lease(engine: FakeEngine) -> None:
    with _pool(engine) as pool:
        assert pool.execute("OK").affected_count == 0
        assert pool.leased_count == 0


def test_pool_query_holds_its_lease_until_the_rows_end(engine: FakeEngine) -> None:
    with _pool(engine, max_size=1) as pool:
        rows = pool.query("ROWS 3")
        assert pool.leased_count == 1
        assert len(list(rows)) == 3
        assert (pool.leased_count, pool.idle_count) == (0, 1)
        with pool.query("ROWS 1000 5") as early:
            next(early)
        assert pool.leased_count == 0
        with pytest.raises(mnemic.UserError):
            pool.query("FAIL USER UNKNOWN_FIELD")
        assert pool.leased_count == 0


def test_pool_runs_a_transaction_again_on_a_fresh_connection_when_its_connection_failed(engine: FakeEngine) -> None:
    attempts: list[int] = []

    def work(transaction: mnemic.Transaction) -> str:
        attempts.append(len(attempts) + 1)
        transaction.execute("INSERT A")
        if len(attempts) == 1:
            engine.drop_all()
            transaction.execute("INSERT B")
        return "done"

    with _pool(engine) as pool:
        assert pool.run_transaction(work, retry=mnemic.RetryPolicy(initial_delay=0, max_delay=0)) == "done"
    assert attempts == [1, 2]
    assert engine.log.connects == 2


def test_pool_runs_a_transaction_again_when_its_connection_ended_before_commit_was_written(engine: FakeEngine) -> None:
    attempts: list[int] = []

    def work(transaction: mnemic.Transaction) -> None:
        attempts.append(len(attempts) + 1)
        transaction.execute("INSERT A")
        if len(attempts) == 1:
            engine.drop_all()
            connection = transaction._connection

            def ended() -> bool:
                connection._poll()
                return connection.closed

            _until(ended)

    with _pool(engine) as pool:
        pool.run_transaction(work, retry=mnemic.RetryPolicy(initial_delay=0, max_delay=0))
    assert attempts == [1, 2]
    assert engine.log.texts().count("COMMIT") == 1


@pytest.mark.parametrize("asynchronous", [False, True], ids=["sync", "async"])
def test_pool_runs_a_transaction_again_when_session_termination_failed_its_commit(
    engine: FakeEngine, asynchronous: bool
) -> None:
    engine.terminate_commits = 1
    attempts = []

    def work(transaction: mnemic.Transaction) -> None:
        attempts.append(1)
        transaction.execute("INSERT A")

    async def work_async(transaction: mnemic.AsyncTransaction) -> None:
        attempts.append(1)
        await transaction.execute("INSERT A")

    async def run_async() -> None:
        async with _async_pool(engine) as pool:
            await pool.run_transaction(work_async)

    if asynchronous:
        asyncio.run(run_async())
    else:
        with _pool(engine) as pool:
            pool.run_transaction(work)
    assert len(attempts) == 2
    assert engine.log.texts().count("COMMIT") == 2
    assert engine.log.connects == 2


class _OwnFailure(Exception):
    """The work's own failure, which no retry policy retries."""


_Steps = tuple[tuple[str, ...], ...]


@dataclass(frozen=True)
class _Case:
    """What the first attempt of a work does, step by step, and what follows: the attempts that run, every later one
    writing and returning, the ROLLBACKs written, the class of the failed ROLLBACK's error the attempt reports with
    its own, when one failed, the COMMITs written, by default one when an attempt succeeds and none otherwise, and the
    code of the server's error the transaction raises, when it raises one the work caught."""

    steps: _Steps
    attempts: int
    rollbacks: int = 0
    rollback_error: type[Exception] | None = None
    commits: int | None = None
    code: str | None = None


_CASES = {
    "a caught User error, then the connection's end": _Case(
        (("catch", "FAIL USER UNKNOWN_FIELD"), ("drop",)), attempts=1
    ),
    "a caught Conflict, then the connection's end": _Case((("catch", "CONFLICT caught-then-dropped 1"), ("drop",)), 2),
    "the connection's end, caught, then the work's own failure": _Case((("drop", "catch"), ("raise",)), 2),
    "the work's own failure after the connection ended unseen": _Case((("drop", "unseen"), ("raise",)), 1),
    "the work's own misuse after the connection ended unseen": _Case((("drop", "unseen"), ("misuse",)), 1),
    "a statement refused because the connection had ended, thrown": _Case((("drop", "unseen"), ("run", "INSERT B")), 2),
    "a statement refused because the connection had ended, caught, then the work's own failure": _Case(
        (("drop", "unseen"), ("catch", "INSERT B"), ("raise",)), 1
    ),
    "a statement refused because the connection had ended, caught, then the work returns": _Case(
        (("drop", "unseen"), ("catch", "INSERT B"), ("return",)), 2
    ),
    "a value refused for what it holds, thrown": _Case((("refuse",),), 1, rollbacks=1),
    "a value refused for what it holds, caught, then a Conflict": _Case(
        (("catch", "refuse"), ("run", "CONFLICT after-a-refusal 1")), 2, rollbacks=1
    ),
    "a statement a SessionTerminated notice failed, caught, then the work returns": _Case(
        (("catch", "TERMINATE"), ("return",)), 2
    ),
    "a statement a SessionTerminated notice failed, caught, then the work's own failure": _Case(
        (("catch", "TERMINATE"), ("raise",)), 2
    ),
    "a caught User error, then a statement a SessionTerminated notice failed": _Case(
        (("catch", "FAIL USER UNKNOWN_FIELD"), ("run", "TERMINATE")), 1
    ),
    "a COMMIT refused with a Conflict, then the session's end": _Case(
        (("refuse then terminate commits",), ("return",)), 2, commits=2
    ),
    "a caught Conflict, then the work returns": _Case(
        (("catch", "CONFLICT caught-then-returned 1"), ("return",)), 2, rollbacks=1
    ),
    "a caught User error, then the work returns": _Case(
        (("catch", "FAIL USER UNKNOWN_FIELD"), ("return",)), 1, rollbacks=1, code="UNKNOWN_FIELD"
    ),
    "a query whose rows end in a Conflict, left unread": _Case(
        (("query", "ROWS_FAIL 2 CONFLICT TX_CONFLICT_FWW"), ("return",)), 2, rollbacks=1
    ),
    "a query whose rows end in a Conflict, read in part": _Case(
        (("query", "ROWS_FAIL 2 CONFLICT TX_CONFLICT_FWW"), ("read one",), ("return",)), 2, rollbacks=1
    ),
    "a query whose rows end in a Conflict, unread, then the work's own failure": _Case(
        (("query", "ROWS_FAIL 2 CONFLICT TX_CONFLICT_FWW"), ("raise",)), 2, rollbacks=1
    ),
    "a query whose rows end in a Conflict, then a later statement's TX_ABORTED, thrown": _Case(
        (("query", "ROWS_FAIL 2 CONFLICT TX_CONFLICT_FWW"), ("run", "INSERT B")), 2, rollbacks=1
    ),
    "a query whose rows end in a Conflict, read after a later statement's TX_ABORTED": _Case(
        (("query", "ROWS_FAIL 2 CONFLICT TX_CONFLICT_FWW"), ("catch", "INSERT B"), ("read",)), 2, rollbacks=1
    ),
    "a query whose rows end in a User error, left unread": _Case(
        (("query", "ROWS_FAIL 2 USER UNKNOWN_FIELD"), ("return",)), 1, rollbacks=1, code="UNKNOWN_FIELD"
    ),
    "a query the work closed early, answered with a cancellation": _Case(
        (("query", "ROWS 100 20"), ("read one",), ("close",), ("return",)), 1, rollbacks=1, code="CANCELLED"
    ),
    "a caught Conflict, then the session's end before any ROLLBACK": _Case(
        (("catch", "CONFLICT ended-before-rollback 1"), ("drop", "unseen"), ("raise",)), 2
    ),
    "a caught Conflict, then the connection's end read before its ROLLBACK was written": _Case(
        (("catch", "CONFLICT ended-before-writing-rollback 1"), ("drop", "before writing"), ("raise",)), 2
    ),
    "the connection's end read before the COMMIT was written": _Case(
        (("run", "INSERT A"), ("drop", "before writing"), ("return",)), 2
    ),
    "a statement the connection's end kept from being written, thrown": _Case(
        (("drop", "before writing"), ("run", "INSERT B")), 2
    ),
    "a statement the connection's end kept from being written, caught, then the work's own failure": _Case(
        (("drop", "before writing"), ("catch", "INSERT B"), ("raise",)), 1
    ),
    "a Conflict whose ROLLBACK the connection's end failed": _Case(
        (("end rollbacks",), ("run", "CONFLICT ended 9")), 1, rollbacks=1, rollback_error=mnemic.TransportError
    ),
    "a Conflict whose ROLLBACK a SessionTerminated notice failed": _Case(
        (("terminate rollbacks",), ("run", "CONFLICT terminated 9")),
        1,
        rollbacks=1,
        rollback_error=mnemic.SessionTerminatedError,
    ),
}
"""The conventions page's retrying transactions: the first failure, in sending order, of a statement the client sent
inside the work, an error the server answered, a cancellation it answered included, or the connection's end under it,
decides, caught or not and read or not, rows that end in an error included, and fails the attempt, which ends with
ROLLBACK rather than COMMIT; without one the failure that ended the attempt decides; a statement the client refused
decides only when the work lets it out, as the connection's end when the client refused it because the connection had
ended, otherwise as the work's own; and nothing runs again an attempt whose written ROLLBACK failed, however it failed.
A request is written once the transport took it to send: one the connection's end met while it was still queued,
`before writing`, never reached the server."""


def _refused_value() -> dict[str, object]:
    """Parameters the client refuses for what they hold, before sending the statement."""
    return {"v": object()}


def _first_attempt(engine: FakeEngine, transaction: mnemic.Transaction, steps: _Steps) -> bool:
    """Run the steps; whether the work returns at once."""
    rows: list[mnemic.Rows] = []
    for step, *argument in steps:
        if step == "query":
            rows.append(transaction.query(argument[0]))
        elif step == "read":
            list(rows[-1])
        elif step == "read one":
            next(rows[-1])
        elif step == "close":
            rows[-1].close()
        elif step == "catch":
            with contextlib.suppress(mnemic.MnemicError, TypeError):
                if argument == ["refuse"]:
                    transaction.execute("INSERT @v", _refused_value())
                else:
                    transaction.execute(argument[0])
        elif step == "drop" and argument == ["before writing"]:
            engine.drop_before_the_next_write(transaction._connection)
        elif step == "drop":
            engine.drop_all()
            if argument == ["unseen"]:
                connection = transaction._connection

                def ended(connection: mnemic.Connection = connection) -> bool:
                    connection._poll()
                    return connection.closed

                _until(ended)
            else:
                with contextlib.suppress(mnemic.MnemicError) if argument else contextlib.nullcontext():
                    transaction.execute("INSERT B")
        elif step in _SWITCHES:
            _SWITCHES[step](engine)
        elif step == "run":
            transaction.execute(argument[0])
        elif step == "refuse":
            transaction.execute("INSERT @v", _refused_value())
        elif step == "misuse":
            transaction.begin()
        elif step == "return":
            return True
        else:
            raise _OwnFailure("The work failed on its own.")
    return False


async def _first_attempt_async(engine: FakeEngine, transaction: mnemic.AsyncTransaction, steps: _Steps) -> bool:
    rows: list[mnemic.AsyncRows] = []
    for step, *argument in steps:
        if step == "query":
            rows.append(await transaction.query(argument[0]))
        elif step == "read":
            _ = [row async for row in rows[-1]]
        elif step == "read one":
            await anext(rows[-1])
        elif step == "close":
            await rows[-1].aclose()
        elif step == "catch":
            with contextlib.suppress(mnemic.MnemicError, TypeError):
                if argument == ["refuse"]:
                    await transaction.execute("INSERT @v", _refused_value())
                else:
                    await transaction.execute(argument[0])
        elif step == "drop":
            engine.drop_all()
            # The event loop reads nothing between the core queuing a request and the transport taking it, so here the
            # end is read before the request is queued; a request the end keeps queued is one waiting for room in the
            # window, which `test_async_pool_reruns_a_transaction_whose_commit_or_rollback_the_window_held` meets.
            if argument in (["unseen"], ["before writing"]):
                async with asyncio.timeout(5):
                    await asyncio.shield(transaction._connection._protocol.lost)
                assert transaction._connection.closed
            else:
                with contextlib.suppress(mnemic.MnemicError) if argument else contextlib.nullcontext():
                    await transaction.execute("INSERT B")
        elif step in _SWITCHES:
            _SWITCHES[step](engine)
        elif step == "run":
            await transaction.execute(argument[0])
        elif step == "refuse":
            await transaction.execute("INSERT @v", _refused_value())
        elif step == "misuse":
            await transaction.begin()
        elif step == "return":
            return True
        else:
            raise _OwnFailure("The work failed on its own.")
    return False


def _end_rollbacks(engine: FakeEngine) -> None:
    engine.end_rollbacks = True


def _terminate_rollbacks(engine: FakeEngine) -> None:
    engine.terminate_rollbacks = True


def _refuse_then_terminate_commits(engine: FakeEngine) -> None:
    engine.refuse_then_terminate_commits = 1


_SWITCHES = {
    "end rollbacks": _end_rollbacks,
    "terminate rollbacks": _terminate_rollbacks,
    "refuse then terminate commits": _refuse_then_terminate_commits,
}


@pytest.mark.parametrize("asynchronous", [False, True], ids=["sync", "async"])
@pytest.mark.parametrize("case", list(_CASES))
def test_pool_runs_a_transaction_again_only_as_its_deciding_failure_says(
    engine: FakeEngine, case: str, asynchronous: bool
) -> None:
    """A connection that ended before COMMIT was written rolled its transaction back, so a pool may run the work again
    on another; it does only when the connection's end, or a failure of a retryable class, decides the attempt."""
    attempts: list[int] = []
    expected = _CASES[case]
    retry = mnemic.RetryPolicy(initial_delay=0, max_delay=0)

    def work(transaction: mnemic.Transaction) -> str:
        attempts.append(len(attempts) + 1)
        if len(attempts) == 1 and _first_attempt(engine, transaction, expected.steps):
            return "returned"
        transaction.execute("INSERT A")
        return "done"

    async def work_async(transaction: mnemic.AsyncTransaction) -> str:
        attempts.append(len(attempts) + 1)
        if len(attempts) == 1 and await _first_attempt_async(engine, transaction, expected.steps):
            return "returned"
        await transaction.execute("INSERT A")
        return "done"

    async def run_async() -> str:
        async with _async_pool(engine) as pool:
            return await pool.run_transaction(work_async, retry=retry)

    def run() -> str:
        if asynchronous:
            return asyncio.run(run_async())
        with _pool(engine) as pool:
            return pool.run_transaction(work, retry=retry)

    if expected.attempts == 1:
        with pytest.raises((mnemic.MnemicError, _OwnFailure, TypeError, ExceptionGroup)) as failed:
            run()
        if expected.rollback_error is None:
            assert not isinstance(failed.value, ExceptionGroup)
        else:
            assert isinstance(failed.value, mnemic.RollbackFailedError)
            attempt_error, rollback_error = failed.value.exceptions
            assert isinstance(attempt_error, mnemic.ConflictError)
            assert isinstance(rollback_error, expected.rollback_error)
            assert (failed.value.error_class, failed.value.code) == (attempt_error.error_class, attempt_error.code)
        if expected.code is not None:
            assert isinstance(failed.value, mnemic.ServerError)
            assert failed.value.code == expected.code
        commits = 0 if expected.commits is None else expected.commits
    else:
        assert run() == "done"
        commits = 1 if expected.commits is None else expected.commits
    texts = engine.log.texts()
    assert attempts == list(range(1, expected.attempts + 1))
    assert (texts.count("BEGIN TRANSACTION"), texts.count("ROLLBACK")) == (expected.attempts, expected.rollbacks)
    assert texts.count("COMMIT") == commits


@pytest.mark.parametrize("ending", ["COMMIT", "ROLLBACK"])
def test_async_pool_reruns_a_transaction_whose_commit_or_rollback_the_window_held(
    engine: FakeEngine, ending: str
) -> None:
    """A COMMIT or ROLLBACK still waiting for room in the pending-request window when the connection ends was never
    written: nothing committed and no ROLLBACK failed, since the session's end rolled the transaction back, so the work
    runs again on another connection, as the connection's end before the COMMIT, or the Conflict caught before the
    ROLLBACK, says. The attempt waits for the function's own statements before it ends, so the window here is full of
    statements another task sent on the connection while it waited."""
    attempts: list[int] = []
    tasks: list[asyncio.Task[None]] = []

    async def hang(connection: mnemic.AsyncConnection) -> None:
        with contextlib.suppress(mnemic.MnemicError):
            await connection.execute("HANG")

    async def quietly(transaction: mnemic.AsyncTransaction, statement: str) -> None:
        with contextlib.suppress(mnemic.ConflictError):
            await transaction.execute(statement)

    def drop_once_held(connection: mnemic.AsyncConnection) -> None:
        """End the connection on the loop's next turn once the attempt queued its COMMIT or ROLLBACK, which the
        function's statements, answered by then, no longer hold up, and the other task's full window does."""
        session = connection._session
        execute = session.execute

        def execute_then_drop(
            mql: str, parameters: Mapping[str, object] | None, options: mnemic.RequestOptions | None, **own: Any
        ) -> PendingAnswer:
            answer = execute(mql, parameters, options, **own)
            if mql == ending:
                # The other task's statements fill the window, the function's having answered, and this one waits.
                assert session.protocol.pending_requests == MAX_PENDING_REQUESTS + 1
                asyncio.get_running_loop().call_soon(engine.drop_all)
            return answer

        session.execute = execute_then_drop  # type: ignore[method-assign]

    async def work(transaction: mnemic.AsyncTransaction) -> str:
        attempts.append(len(attempts) + 1)
        if len(attempts) > 1:
            await transaction.execute("INSERT A")
            return "done"
        connection = transaction._connection
        # The function's own statements, still answering when it ends; for the ROLLBACK, a Conflict decides.
        own = [asyncio.create_task(quietly(transaction, "SLEEP 50"))]
        if ending == "ROLLBACK":
            own.append(asyncio.create_task(quietly(transaction, "CONFLICT window-rollback 1")))
        await asyncio.sleep(0)
        assert connection._session.protocol.pending_requests == len(own)
        drop_once_held(connection)

        def fill() -> None:
            # Runs once the function ended, while the attempt waits for its statements: these fill the window.
            tasks.extend(asyncio.create_task(hang(connection)) for _ in range(MAX_PENDING_REQUESTS))

        tasks.extend(own)
        asyncio.get_running_loop().call_soon(fill)
        if ending == "ROLLBACK":
            raise _OwnFailure("The work failed on its own.")
        return "returned"

    async def run() -> str:
        async with _async_pool(engine) as pool:
            result = await pool.run_transaction(work, retry=mnemic.RetryPolicy(initial_delay=0, max_delay=0))
        await asyncio.gather(*tasks)
        return result

    assert asyncio.run(run()) == "done"
    texts = engine.log.texts()
    assert attempts == [1, 2]
    assert (texts.count("BEGIN TRANSACTION"), texts.count("COMMIT"), texts.count("ROLLBACK")) == (2, 1, 0)
    assert texts.count("SLEEP 50") == 1


def test_pool_never_runs_a_transaction_again_after_a_failed_rollback(engine: FakeEngine) -> None:
    engine.fail_rollbacks = "INTERNAL_ERROR"
    with _pool(engine) as pool, pytest.raises(ExceptionGroup):
        pool.run_transaction(lambda transaction: transaction.execute("CONFLICT pool-rollback 9"))
    assert engine.log.texts().count("BEGIN TRANSACTION") == 1


def test_pool_never_runs_a_transaction_again_after_a_commit_of_unknown_outcome(engine: FakeEngine) -> None:
    engine.lose_commits = True
    with _pool(engine) as pool, pytest.raises(mnemic.ConnectionLostError):
        pool.run_transaction(lambda transaction: transaction.execute("INSERT A"))
    assert engine.log.texts().count("BEGIN TRANSACTION") == 1


def test_pool_options_are_checked(engine: FakeEngine) -> None:
    with pytest.raises(ValueError, match="max_size"):
        _pool(engine, max_size=0)
    with pytest.raises(ValueError, match="scheme"):
        mnemic.ConnectionPool("http://h:1/db")


# Asynchronous


def _async_pool(engine: FakeEngine, **options: object) -> mnemic.AsyncConnectionPool:
    return mnemic.AsyncConnectionPool(engine.url, heartbeat_interval=None, **options)  # type: ignore[arg-type]


def test_async_leases_reuse_and_reset(engine: FakeEngine) -> None:
    async def run() -> None:
        async with _async_pool(engine) as pool:
            async with pool.connection() as first:
                await first.execute("BEGIN TRANSACTION")
            async with pool.connection() as second:
                assert second._connection is first._connection
                assert not second.needs_reset
            assert (engine.log.connects, engine.log.resets) == (1, 1)
            assert (await pool.execute("OK")).affected_count == 0

    asyncio.run(run())


def test_async_acquire_waits_its_turn_and_times_out(engine: FakeEngine) -> None:
    async def run() -> list[int]:
        order: list[int] = []
        async with _async_pool(engine, max_size=1, acquire_timeout=5) as pool:
            held = await pool.acquire()

            async def wait(index: int) -> None:
                async with pool.connection():
                    order.append(index)

            tasks = []
            for index in range(3):
                tasks.append(asyncio.create_task(wait(index)))
                await asyncio.sleep(0.02)
            with pytest.raises(mnemic.PoolExhaustedError):
                await pool.acquire(timeout=0.05)
            await held.release()
            await asyncio.gather(*tasks)
        return order

    assert asyncio.run(run()) == [0, 1, 2]


def test_async_close_drains_leases_and_evicts(engine: FakeEngine) -> None:
    async def run() -> None:
        pool = _async_pool(engine, idle_timeout=0.1, eviction_interval=0.05)
        async with pool.connection() as connection:
            await connection.execute("OK")
        for _ in range(100):
            if pool.size == 0:
                break
            await asyncio.sleep(0.02)
        assert pool.size == 0
        leased = await pool.acquire()
        closing = asyncio.create_task(pool.close(timeout=5))
        await asyncio.sleep(0.1)
        assert not closing.done()
        await leased.release()
        await closing
        assert leased._connection.closed
        with pytest.raises(mnemic.InterfaceError):
            await pool.acquire()

    asyncio.run(run())


def test_async_lease_returned_with_a_statement_awaiting_its_answer_is_closed(engine: FakeEngine) -> None:
    async def run() -> None:
        async with _async_pool(engine) as pool:
            async with pool.connection() as connection:
                task = asyncio.create_task(connection.execute("SLEEP 5000"))
                await asyncio.sleep(0.05)
                task.cancel()
                with pytest.raises(asyncio.CancelledError):
                    await task
            assert connection._connection.closed
            async with pool.connection() as again:
                assert again._connection is not connection._connection
                assert (await again.execute("OK")).affected_count == 0
        assert engine.log.connects == 2

    asyncio.run(run())


def test_async_pool_query_and_fresh_connection_rerun(engine: FakeEngine) -> None:
    attempts: list[int] = []

    async def work(transaction: mnemic.AsyncTransaction) -> str:
        attempts.append(len(attempts) + 1)
        await transaction.execute("INSERT A")
        if len(attempts) == 1:
            engine.drop_all()
            await transaction.execute("INSERT B")
        return "done"

    async def run() -> None:
        async with _async_pool(engine, max_size=1) as pool:
            rows = await pool.query("ROWS 3")
            assert pool.leased_count == 1
            assert len([row async for row in rows]) == 3
            assert pool.leased_count == 0
            retry = mnemic.RetryPolicy(initial_delay=0, max_delay=0)
            assert await pool.run_transaction(work, retry=retry) == "done"

    asyncio.run(run())
    assert attempts == [1, 2]


# Leases


def _begin(lease: mnemic.Lease) -> None:
    with lease.transaction():
        pass


async def _begin_async(lease: mnemic.AsyncLease) -> None:
    async with lease.transaction():
        pass


async def _no_work(transaction: mnemic.AsyncTransaction) -> None:
    return None


_LEASE_CALLS: dict[str, tuple[Callable[[Any], object], Callable[[Any], Awaitable[object]]]] = {
    "execute": (lambda lease: lease.execute("OK"), lambda lease: lease.execute("OK")),
    "query": (lambda lease: lease.query("ROWS 1"), lambda lease: lease.query("ROWS 1")),
    "subscribe": (
        lambda lease: lease.subscribe("SUBSCRIBE TO [Shop].[Orders]"),
        lambda lease: lease.subscribe("SUBSCRIBE TO [Shop].[Orders]"),
    ),
    "batch": (
        lambda lease: lease.batch(["DELETE A", "DELETE B"]),
        lambda lease: lease.batch(["DELETE A", "DELETE B"]),
    ),
    "empty batch": (lambda lease: lease.batch([]), lambda lease: lease.batch([])),
    "transaction": (_begin, _begin_async),
    "run_transaction": (
        lambda lease: lease.run_transaction(lambda transaction: None),
        lambda lease: lease.run_transaction(_no_work),
    ),
    "ping": (lambda lease: lease.ping(), lambda lease: lease.ping()),
    "reset": (lambda lease: lease.reset(), lambda lease: lease.reset()),
    "session_state": (lambda lease: lease.session_state, lambda lease: lease.session_state),
    "needs_reset": (lambda lease: lease.needs_reset, lambda lease: lease.needs_reset),
    "db_name": (lambda lease: lease.db_name, lambda lease: lease.db_name),
    "schema_level": (lambda lease: lease.schema_level, lambda lease: lease.schema_level),
    "server_version": (lambda lease: lease.server_version, lambda lease: lease.server_version),
}
"""Each call a lease runs on its connection, or that reads its session, in each API."""


def _sent(engine: FakeEngine) -> tuple[list[str], int, int]:
    return engine.log.texts(), engine.log.pings, engine.log.resets


@pytest.mark.parametrize("asynchronous", [False, True], ids=["sync", "async"])
@pytest.mark.parametrize("call", list(_LEASE_CALLS))
def test_a_lease_given_back_refuses_every_call_and_sends_nothing_to_the_next_holder(
    engine: FakeEngine, call: str, asynchronous: bool
) -> None:
    """Once given back, a lease refuses each call with `InterfaceError` before anything is sent, a call on a handle the
    application finished: its connection is already the next holder's, which nothing of the refused call reaches."""
    run, run_async = _LEASE_CALLS[call]

    def sync() -> BaseException:
        with _pool(engine, max_size=1) as pool:
            with pool.connection() as given_back:
                given_back.execute("OK")
            with pool.connection() as holder:
                assert holder._connection is given_back._connection
                sent = _sent(engine)
                with pytest.raises(mnemic.InterfaceError, match="lease was released") as refused:
                    run(given_back)
                assert _sent(engine) == sent
                assert holder.session_state is mnemic.SessionState.NONE
                holder.execute("OK")
            return refused.value

    async def asynchronously() -> BaseException:
        async with _async_pool(engine, max_size=1) as pool:
            async with pool.connection() as given_back:
                await given_back.execute("OK")
            async with pool.connection() as holder:
                assert holder._connection is given_back._connection
                sent = _sent(engine)
                with pytest.raises(mnemic.InterfaceError, match="lease was released") as refused:
                    await run_async(given_back)
                assert _sent(engine) == sent
                assert holder.session_state is mnemic.SessionState.NONE
                await holder.execute("OK")
            return refused.value

    error = asyncio.run(asynchronously()) if asynchronous else sync()
    assert not isinstance(error, mnemic.ConnectionClosedError)
    assert error_type(error, sent=False) == "Refused"
    assert engine.log.texts() == ["OK", "OK"]


@pytest.mark.parametrize("asynchronous", [False, True], ids=["sync", "async"])
def test_a_lease_refuses_nothing_before_it_is_given_back(engine: FakeEngine, asynchronous: bool) -> None:
    def sync() -> None:
        with _pool(engine, max_size=1) as pool, pool.connection() as lease:
            assert not lease.released
            assert not lease.closed
            assert lease.execute("OK").affected_count == 0
            with lease.query("ROWS 2") as rows:
                assert len(list(rows)) == 2
            with lease.subscribe("SUBSCRIBE TO [Shop].[Orders]") as changes:
                assert changes.kind is mnemic.SubscriptionKind.CHANGE
            assert lease.batch([]) == []
            assert len(lease.batch(["DELETE A", "DELETE B"])) == 2
            with lease.transaction() as transaction:
                transaction.execute("INSERT A")
            assert lease.run_transaction(lambda transaction: transaction.execute("INSERT B").affected_count) == 0
            assert lease.ping() >= 0
            lease.execute("SET STATEMENT TIMEOUT '5s'")
            assert lease.needs_reset
            lease.reset()
            assert (lease.needs_reset, lease.session_state, lease.db_name) == (False, mnemic.SessionState.NONE, "shop")

    async def asynchronously() -> None:
        async def work(transaction: mnemic.AsyncTransaction) -> int | None:
            return (await transaction.execute("INSERT B")).affected_count

        async with _async_pool(engine, max_size=1) as pool, pool.connection() as lease:
            assert not lease.released
            assert not lease.closed
            assert (await lease.execute("OK")).affected_count == 0
            async with await lease.query("ROWS 2") as rows:
                assert len([row async for row in rows]) == 2
            async with await lease.subscribe("SUBSCRIBE TO [Shop].[Orders]") as changes:
                assert changes.kind is mnemic.SubscriptionKind.CHANGE
            assert await lease.batch([]) == []
            assert len(await lease.batch(["DELETE A", "DELETE B"])) == 2
            async with lease.transaction() as transaction:
                await transaction.execute("INSERT A")
            assert await lease.run_transaction(work) == 0
            assert await lease.ping() >= 0
            await lease.execute("SET STATEMENT TIMEOUT '5s'")
            assert lease.needs_reset
            await lease.reset()
            assert (lease.needs_reset, lease.session_state, lease.db_name) == (False, mnemic.SessionState.NONE, "shop")

    if asynchronous:
        asyncio.run(asynchronously())
    else:
        sync()
    assert engine.log.texts() == [
        "OK",
        "ROWS 2",
        "SUBSCRIBE TO [Shop].[Orders]",
        "UNSUBSCRIBE @id",
        "BEGIN TRANSACTION",
        "DELETE A",
        "DELETE B",
        "COMMIT",
        "BEGIN TRANSACTION",
        "INSERT A",
        "COMMIT",
        "BEGIN TRANSACTION",
        "INSERT B",
        "COMMIT",
        "SET STATEMENT TIMEOUT '5s'",
    ]
    assert engine.log.resets == 1


@pytest.mark.parametrize("asynchronous", [False, True], ids=["sync", "async"])
def test_a_lease_gives_its_connection_back_once(engine: FakeEngine, asynchronous: bool) -> None:
    """Releasing a lease again does nothing more: the connection, leased to its next holder meanwhile, stays leased."""

    def sync() -> None:
        with _pool(engine, max_size=1, acquire_timeout=0) as pool:
            first = pool.acquire()
            first.execute("SET STATEMENT TIMEOUT '5s'")
            with first:
                pass
            first.release()
            assert first.released
            assert first.closed
            second = pool.acquire()
            first.release()
            assert (pool.leased_count, pool.idle_count) == (1, 0)
            with pytest.raises(mnemic.PoolExhaustedError):
                pool.acquire()
            assert second.execute("OK").affected_count == 0
            second.release()
            assert (pool.leased_count, pool.idle_count) == (0, 1)

    async def asynchronously() -> None:
        async with _async_pool(engine, max_size=1, acquire_timeout=0) as pool:
            first = await pool.acquire()
            await first.execute("SET STATEMENT TIMEOUT '5s'")
            async with first:
                pass
            await asyncio.gather(first.release(), first.release())
            assert first.released
            assert first.closed
            second = await pool.acquire()
            await first.release()
            assert (pool.leased_count, pool.idle_count) == (1, 0)
            with pytest.raises(mnemic.PoolExhaustedError):
                await pool.acquire()
            assert (await second.execute("OK")).affected_count == 0
            await second.release()
            assert (pool.leased_count, pool.idle_count) == (0, 1)

    if asynchronous:
        asyncio.run(asynchronously())
    else:
        sync()
    assert (engine.log.connects, engine.log.resets) == (1, 1)


@pytest.mark.parametrize("asynchronous", [False, True], ids=["sync", "async"])
def test_a_transaction_begun_on_a_lease_ends_when_the_lease_is_given_back(
    engine: FakeEngine, asynchronous: bool
) -> None:
    """The pool resets the session of a lease given back during its transaction, which ends the transaction: its
    statements and its COMMIT are refused, its ROLLBACK sends nothing, and a transaction the lease made but had not
    begun begins nowhere, so none of it reaches the connection's next holder."""

    def sync() -> None:
        with _pool(engine, max_size=1) as pool:
            lease = pool.acquire()
            with pytest.raises(mnemic.InterfaceError, match="lease was released"), lease.transaction() as transaction:
                transaction.execute("INSERT A")
                lease.release()
                assert not transaction.active
                with pytest.raises(mnemic.InterfaceError, match="lease was released"):
                    transaction.execute("INSERT B")
                with pool.connection() as holder:
                    holder.execute("OK")
            lease = pool.acquire()
            with pytest.raises(LookupError), lease.transaction():
                lease.release()
                raise LookupError
            lease = pool.acquire()
            unbegun = lease.transaction()
            lease.release()
            with pytest.raises(mnemic.InterfaceError, match="lease was released"), unbegun:
                pass

            def work(transaction: mnemic.Transaction) -> None:
                transaction.execute("INSERT C")
                given_back.release()

            given_back = pool.acquire()
            with pytest.raises(mnemic.InterfaceError, match="lease was released"):
                given_back.run_transaction(work)

    async def asynchronously() -> None:
        async with _async_pool(engine, max_size=1) as pool:
            lease = await pool.acquire()
            with pytest.raises(mnemic.InterfaceError, match="lease was released"):
                async with lease.transaction() as transaction:
                    await transaction.execute("INSERT A")
                    await lease.release()
                    assert not transaction.active
                    with pytest.raises(mnemic.InterfaceError, match="lease was released"):
                        await transaction.execute("INSERT B")
                    async with pool.connection() as holder:
                        await holder.execute("OK")
            lease = await pool.acquire()
            with pytest.raises(LookupError):
                async with lease.transaction():
                    await lease.release()
                    raise LookupError
            lease = await pool.acquire()
            unbegun = lease.transaction()
            await lease.release()
            with pytest.raises(mnemic.InterfaceError, match="lease was released"):
                async with unbegun:
                    pass

            async def work(transaction: mnemic.AsyncTransaction) -> None:
                await transaction.execute("INSERT C")
                await given_back.release()

            given_back = await pool.acquire()
            with pytest.raises(mnemic.InterfaceError, match="lease was released"):
                await given_back.run_transaction(work)

    if asynchronous:
        asyncio.run(asynchronously())
    else:
        sync()
    assert engine.log.texts() == [
        "BEGIN TRANSACTION",
        "INSERT A",
        "OK",
        "BEGIN TRANSACTION",
        "BEGIN TRANSACTION",
        "INSERT C",
    ]
    assert engine.log.resets == 3


@pytest.mark.parametrize("asynchronous", [False, True], ids=["sync", "async"])
def test_a_transaction_function_on_a_lease_given_back_runs_no_further_attempt(
    engine: FakeEngine, asynchronous: bool
) -> None:
    """A transaction function whose lease is given back while its work runs has no connection to run an attempt on:
    after a retryable error the work caught, it raises that error at once, sending no ROLLBACK and no further BEGIN,
    and the next holder's session sees nothing of it."""

    def sync() -> None:
        with _pool(engine, max_size=1) as pool:
            lease = pool.acquire()

            def work(transaction: mnemic.Transaction) -> None:
                calls.append(1)
                with contextlib.suppress(mnemic.ConflictError):
                    transaction.execute("CONFLICT k 5")
                lease.release()

            with pytest.raises(mnemic.ConflictError):
                lease.run_transaction(work)
            pool.execute("OK")

    async def asynchronously() -> None:
        async with _async_pool(engine, max_size=1) as pool:
            lease = await pool.acquire()

            async def work(transaction: mnemic.AsyncTransaction) -> None:
                calls.append(1)
                with contextlib.suppress(mnemic.ConflictError):
                    await transaction.execute("CONFLICT k 5")
                await lease.release()

            with pytest.raises(mnemic.ConflictError):
                await lease.run_transaction(work)
            await pool.execute("OK")

    calls: list[int] = []
    if asynchronous:
        asyncio.run(asynchronously())
    else:
        sync()
    assert calls == [1]
    assert engine.log.texts() == ["BEGIN TRANSACTION", "CONFLICT k 5", "OK"]
    assert (engine.log.connects, engine.log.resets) == (1, 1)


@pytest.mark.parametrize("asynchronous", [False, True], ids=["sync", "async"])
def test_a_transaction_function_on_a_lease_given_back_keeps_none_of_the_next_holders_statements(
    engine: FakeEngine, asynchronous: bool
) -> None:
    """Giving a lease back detaches its connection from the transaction function the lease runs, so the statements the
    next holder sends on that connection are the next holder's alone: none of their failures decides the function's
    attempt, which ends with the refusal of its own COMMIT."""

    def sync() -> None:
        with _pool(engine, max_size=1) as pool:
            lease = pool.acquire()

            def work(transaction: mnemic.Transaction) -> None:
                transaction.execute("OK A")
                lease.release()
                with pool.connection() as holder:
                    with contextlib.suppress(mnemic.ConflictError):
                        holder.execute("CONFLICT n 1")
                    holder.execute("OK B")

            with pytest.raises(mnemic.InterfaceError, match="lease was released"):
                lease.run_transaction(work)

    async def asynchronously() -> None:
        async with _async_pool(engine, max_size=1) as pool:
            lease = await pool.acquire()

            async def work(transaction: mnemic.AsyncTransaction) -> None:
                await transaction.execute("OK A")
                await lease.release()
                async with pool.connection() as holder:
                    with contextlib.suppress(mnemic.ConflictError):
                        await holder.execute("CONFLICT n 1")
                    await holder.execute("OK B")

            with pytest.raises(mnemic.InterfaceError, match="lease was released"):
                await lease.run_transaction(work)

    if asynchronous:
        asyncio.run(asynchronously())
    else:
        sync()
    assert engine.log.texts() == ["BEGIN TRANSACTION", "OK A", "CONFLICT n 1", "OK B"]


@pytest.mark.parametrize("asynchronous", [False, True], ids=["sync", "async"])
def test_a_batch_on_a_lease_given_back_while_it_runs_sends_nothing_more(engine: FakeEngine, asynchronous: bool) -> None:
    """A lease given back between a batch's answers and its COMMIT, as another thread or task may give it back, ends
    the batch: the COMMIT it would send next is refused, and no ROLLBACK is sent, the pool's reset having rolled the
    transaction back, so the next holder's session sees nothing of it."""

    def sync() -> None:
        with _pool(engine, max_size=1) as pool:
            lease = pool.acquire()
            connection = lease._connection
            answers = connection._batch_answers

            def answered_then_given_back(pending: Any) -> Any:
                outcomes = answers(pending)
                lease.release()
                return outcomes

            connection._batch_answers = answered_then_given_back  # type: ignore[method-assign,assignment]
            with pytest.raises(mnemic.InterfaceError, match="lease was released"):
                lease.batch(["INSERT A", "INSERT B"])
            del connection._batch_answers
            pool.execute("OK")

    async def asynchronously() -> None:
        async with _async_pool(engine, max_size=1) as pool:
            lease = await pool.acquire()
            connection = lease._connection
            answers = connection._batch_answers

            async def answered_then_given_back(pending: Any) -> Any:
                outcomes = await answers(pending)
                await lease.release()
                return outcomes

            connection._batch_answers = answered_then_given_back  # type: ignore[method-assign,assignment]
            with pytest.raises(mnemic.InterfaceError, match="lease was released"):
                await lease.batch(["INSERT A", "INSERT B"])
            del connection._batch_answers
            await pool.execute("OK")

    if asynchronous:
        asyncio.run(asynchronously())
    else:
        sync()
    assert engine.log.texts() == ["BEGIN TRANSACTION", "INSERT A", "INSERT B", "OK"]
    assert (engine.log.connects, engine.log.resets) == (1, 1)


def _stress_iterations() -> int:
    """How many times a stress test races: `MNEMIC_STRESS_ITERATIONS`, or 300."""
    return int(os.environ.get("MNEMIC_STRESS_ITERATIONS") or 300)


def _rows(lease: mnemic.Lease, held: object, tag: str) -> None:
    with lease.query(f"MARK {tag}") as rows:
        for _ in rows:
            pass


def _transaction(held: object) -> mnemic.Transaction:
    assert isinstance(held, mnemic.Transaction)
    return held


def _subscription(held: object) -> mnemic.Subscription:
    assert isinstance(held, mnemic.Subscription)
    return held


def _begun(lease: mnemic.Lease) -> object:
    transaction = lease.transaction()
    transaction.begin()
    return transaction


_Prepare = Callable[[mnemic.Lease], object]
"""What a racer makes through the lease before the race: a transaction or a subscription."""
_Race = Callable[[mnemic.Lease, object, str], object]
"""A statement a racer sends through the lease, or through what it made, while the lease is given back."""


def _race_once(
    race: _Race,
    lease: mnemic.Lease,
    held: object,
    tag: str,
    start: threading.Event,
    failures: list[BaseException | None],
) -> None:
    """Run `race` once `start` is set, keeping its failure, or `None`, in `failures`."""
    start.wait()
    try:
        race(lease, held, tag)
    except mnemic.MnemicError as error:
        failures.append(error)
    else:
        failures.append(None)


_RACES: list[tuple[str, int, _Prepare | None, _Race]] = [
    ("a lease's execute", 4, None, lambda lease, held, tag: lease.execute(f"MARK {tag}")),
    ("a lease's query", 4, None, _rows),
    ("a lease's transaction", 4, None, lambda lease, held, tag: lease.transaction().begin()),
    # One racer for a reset, since two resets of the releasing holder's own in a row are what a reset of the next
    # holder's session looks like.
    ("a lease's reset", 1, None, lambda lease, held, tag: lease.reset()),
    ("a lease's subscribe", 4, None, lambda lease, held, tag: lease.subscribe(f"SUBSCRIBE TO [Mark].[{tag}]")),
    ("a lease's batch", 4, None, lambda lease, held, tag: lease.batch([f"MARK {tag}", f"MARK {tag}"])),
    (
        "a lease's transaction function",
        4,
        None,
        lambda lease, held, tag: lease.run_transaction(lambda transaction: transaction.execute(f"MARK {tag}")),
    ),
    ("a transaction's execute", 4, _begun, lambda lease, held, tag: _transaction(held).execute(f"MARK {tag}")),
    ("a transaction's commit", 4, _begun, lambda lease, held, tag: _transaction(held).commit()),
    ("a transaction's rollback", 4, _begun, lambda lease, held, tag: _transaction(held).rollback()),
    (
        "a subscription's close",
        4,
        lambda lease: lease.subscribe("SUBSCRIBE TO [Mark].[Held]"),
        lambda lease, held, tag: _subscription(held).close(),
    ),
]


@pytest.mark.parametrize(("racers", "prepare", "race"), [case[1:] for case in _RACES], ids=[case[0] for case in _RACES])
def test_a_statement_racing_the_leases_return_leaves_the_next_holder_nothing(
    engine: FakeEngine,
    racers: int,
    prepare: _Prepare | None,
    race: _Race,
) -> None:
    """A lease given back while other threads send statements through it, through the lease and through a
    transaction, a transaction function, a batch and a subscription it made: each statement either reached the
    connection before the lease was given back, and is the releasing holder's, or is refused unsent, so the next
    holder's session, which begins with the ResetSession that ends the releasing holder's, reads none of them."""
    switching = sys.getswitchinterval()
    # The interpreter switches threads often, so a racer is interrupted at every step of its send.
    sys.setswitchinterval(1e-6)
    try:
        with _pool(engine, max_size=1) as pool:
            for iteration in range(_stress_iterations()):
                tag = str(iteration)
                lease = pool.acquire()
                # The session holds state, so giving the lease back resets it, and the next holder's session begins
                # with that reset.
                lease.execute(f"SET {tag}")
                held = None if prepare is None else prepare(lease)
                start = threading.Event()
                failures: list[BaseException | None] = []
                threads = [
                    threading.Thread(target=_race_once, args=(race, lease, held, tag, start, failures))
                    for _ in range(racers)
                ]
                for thread in threads:
                    thread.start()
                start.set()
                lease.release()
                for thread in threads:
                    thread.join(20)
                for failure in failures:
                    cause = failure.error if isinstance(failure, mnemic.BatchError) else failure
                    assert cause is None or isinstance(cause, (mnemic.InterfaceError, mnemic.TransportError)), (
                        f"iteration {iteration}: a statement racing the lease's return failed with {failure!r}"
                    )
    finally:
        sys.setswitchinterval(switching)
    for after in engine.log.after_resets():
        assert after.startswith("SET "), f"the next holder's session read {after!r}, which a statement racing it sent"
