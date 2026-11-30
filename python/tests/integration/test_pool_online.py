# SPDX-License-Identifier: Apache-2.0
"""A live server: pools that reset what a lease left, cancellation by timeout, by handle and by task, retried
transactions over a real write conflict, a failure the function caught and rows it left unread, and batches that
commit all or nothing."""

from __future__ import annotations

import asyncio
import contextlib
import threading
import time

import pytest

import mnemic
from support.server import with_database

LONG = "FROM SERIES 1 TO 10000001 [s] GROUP BY [Value] % 7 SELECT COUNT(*) AS [N]"
"""A statement that runs for many seconds."""
FAST = mnemic.RetryPolicy(attempts=5, initial_delay=0.01, max_delay=0.05)


def _schema(url: str) -> None:
    with mnemic.connect(url, heartbeat_interval=None) as connection:
        connection.execute("BEGIN MIGRATION 0")
        connection.execute("CREATE COLLECTION [T].[Items] WITH SCHEMA ([Id] INT32 PRIMARY KEY, [Value] INT32)")
        connection.execute("COMMIT MIGRATION")
        connection.execute("INSERT INTO [T].[Items] ([Id]: 1, [Value]: 0)")


def _count(connection: mnemic.Connection) -> int:
    return len(list(connection.query("FROM [T].[Items] SELECT [Id]")))


def test_pool_resets_what_a_lease_left_and_reuses_the_connection(server_url: str, database: str) -> None:
    with mnemic.ConnectionPool(with_database(server_url, database), heartbeat_interval=None) as pool:
        with pool.connection() as first:
            first.execute("SET STATEMENT TIMEOUT '5s'")
            first.execute("BEGIN TRANSACTION")
            assert first.needs_reset
        with pool.connection() as second:
            assert second._connection is first._connection
            assert second.session_state is mnemic.SessionState.NONE
            with pytest.raises(mnemic.InterfaceError, match="lease was released"):
                first.execute("BEGIN TRANSACTION")
            assert second.session_state is mnemic.SessionState.NONE
            assert second.execute("BEGIN TRANSACTION").tx_id is not None
            second.execute("ROLLBACK")
        assert pool.size == 1


def test_async_lease_given_back_reaches_nothing_of_the_next_holders_session(server_url: str, database: str) -> None:
    async def run() -> None:
        async with mnemic.AsyncConnectionPool(
            with_database(server_url, database), heartbeat_interval=None, max_size=1
        ) as pool:
            first = await pool.acquire()
            transaction = first.transaction()
            await transaction.begin()
            await first.release()
            async with pool.connection() as second:
                assert second._connection is first._connection
                assert second.session_state is mnemic.SessionState.NONE
                with pytest.raises(mnemic.InterfaceError, match="lease was released"):
                    await transaction.execute("FROM SERIES 1 TO 3 [s] SELECT [Value]")
                with pytest.raises(mnemic.InterfaceError, match="lease was released"):
                    await transaction.commit()
                with pytest.raises(mnemic.InterfaceError, match="lease was released"):
                    await first.batch([])
                with pytest.raises(mnemic.InterfaceError, match="lease was released"):
                    await first.execute("BEGIN TRANSACTION")
                assert second.session_state is mnemic.SessionState.NONE
                assert (await second.execute("FROM SERIES 1 TO 3 [s] SELECT [Value]")).row_count == 2

    asyncio.run(run())


def test_async_pool_resets_and_serves_many_tasks(server_url: str, database: str) -> None:
    async def run() -> list[int | None]:
        async with mnemic.AsyncConnectionPool(
            with_database(server_url, database), heartbeat_interval=None, max_size=4
        ) as pool:

            async def work(index: int) -> int | None:
                async with pool.connection() as connection:
                    await connection.execute("SET STATEMENT TIMEOUT '5s'")
                    outcome = await connection.execute(f"FROM SERIES 1 TO {index + 2} [s] SELECT [Value]")
                    return outcome.row_count

            results = await asyncio.gather(*(work(index) for index in range(20)))
            assert pool.size <= 4
            return list(results)

    assert asyncio.run(run()) == [index + 1 for index in range(20)]


def test_timeout_cancels_a_long_statement(server_url: str, database: str) -> None:
    with mnemic.connect(with_database(server_url, database), heartbeat_interval=None) as connection:
        started = time.monotonic()
        with pytest.raises(mnemic.RequestTimeoutError) as timed_out:
            connection.execute(LONG, timeout=0.3)
        assert time.monotonic() - started < 10
        assert timed_out.value.error_class is mnemic.ErrorClass.CANCELLATION
        assert connection.execute("FROM SERIES 1 TO 3 [s] SELECT [Value]").row_count == 2


def test_cancel_handle_cancels_from_another_thread(server_url: str, database: str) -> None:
    with mnemic.connect(with_database(server_url, database), heartbeat_interval=None) as connection:
        handle = mnemic.CancelHandle()
        threading.Timer(0.3, handle.cancel).start()
        with pytest.raises(mnemic.CancellationError):
            connection.execute(LONG, cancel=handle)
        assert connection.execute("FROM SERIES 1 TO 3 [s] SELECT [Value]").row_count == 2


def test_async_cancel_handle_and_rows_cancel_a_long_statement(server_url: str, database: str) -> None:
    async def run() -> int | None:
        async with await mnemic.AsyncConnection.connect(
            with_database(server_url, database), heartbeat_interval=None
        ) as connection:
            handle = mnemic.CancelHandle()
            threading.Timer(0.3, handle.cancel).start()
            with pytest.raises(mnemic.CancellationError) as cancelled:
                await connection.execute(LONG, cancel=handle)
            assert not isinstance(cancelled.value, TimeoutError)
            rows = await connection.query("FROM SERIES 0 TO 100000000 [s] SELECT [Value]")
            asyncio.get_running_loop().call_later(0.3, rows.cancel)
            with pytest.raises(mnemic.CancellationError):
                async for _ in rows:
                    pass
            assert await connection.ping(10) >= 0
            return (await connection.execute("FROM SERIES 1 TO 3 [s] SELECT [Value]")).row_count

    assert asyncio.run(run()) == 2


def test_task_cancellation_and_asyncio_timeout_cancel_a_long_statement(server_url: str, database: str) -> None:
    async def run() -> int | None:
        async with await mnemic.AsyncConnection.connect(
            with_database(server_url, database), heartbeat_interval=None
        ) as connection:
            with pytest.raises(TimeoutError):
                async with asyncio.timeout(0.3):
                    await connection.execute(LONG)
            with pytest.raises(mnemic.RequestTimeoutError):
                await connection.execute(LONG, timeout=0.3)
            return (await connection.execute("FROM SERIES 1 TO 3 [s] SELECT [Value]")).row_count

    assert asyncio.run(run()) == 2


def test_run_transaction_retries_a_real_write_conflict(server_url: str, database: str) -> None:
    url = with_database(server_url, database)
    _schema(url)
    with mnemic.connect(url, heartbeat_interval=None) as first, mnemic.connect(url, heartbeat_interval=None) as second:
        first.execute("BEGIN TRANSACTION")
        first.execute("UPDATE [T].[Items] SET ([Value]: 1) WHERE [Id] = 1")
        attempts = []

        def work(transaction: mnemic.Transaction) -> int | None:
            attempts.append(1)
            try:
                return transaction.execute("UPDATE [T].[Items] SET ([Value]: 2) WHERE [Id] = 1").affected_count
            finally:
                if len(attempts) == 1:
                    first.execute("COMMIT")

        assert second.run_transaction(work, retry=FAST) == 1
        assert len(attempts) == 2
        assert [row["Value"] for row in second.query("FROM [T].[Items] SELECT [Value]")] == [2]


@pytest.mark.parametrize("asynchronous", [False, True], ids=["sync", "async"])
def test_run_transaction_rolls_back_and_raises_a_failure_the_function_caught(
    server_url: str, database: str, asynchronous: bool
) -> None:
    """A statement that failed fails the attempt though the function caught its failure and returned: the client
    sends ROLLBACK, not a COMMIT the aborted transaction would refuse with `TX_ABORTED`, and raises that failure."""
    url = with_database(server_url, database)
    _schema(url)
    attempts: list[int] = []

    def work(transaction: mnemic.Transaction) -> str:
        attempts.append(1)
        transaction.execute("INSERT INTO [T].[Items] ([Id]: 2, [Value]: 0)")
        with contextlib.suppress(mnemic.UserError):
            transaction.execute("INSERT INTO [T].[Items] ([Id]: 1, [Value]: 0)")
        return "returned"

    async def work_async(transaction: mnemic.AsyncTransaction) -> str:
        attempts.append(1)
        await transaction.execute("INSERT INTO [T].[Items] ([Id]: 2, [Value]: 0)")
        with contextlib.suppress(mnemic.UserError):
            await transaction.execute("INSERT INTO [T].[Items] ([Id]: 1, [Value]: 0)")
        return "returned"

    async def run_async() -> mnemic.SessionState:
        async with await mnemic.AsyncConnection.connect(url, heartbeat_interval=None) as connection:
            with pytest.raises(mnemic.UserError) as failed:
                await connection.run_transaction(work_async, retry=FAST)
            assert failed.value.code == "UNIQUE_VIOLATION"
            return connection.session_state

    if asynchronous:
        state = asyncio.run(run_async())
    else:
        with mnemic.connect(url, heartbeat_interval=None) as connection:
            with pytest.raises(mnemic.UserError) as failed:
                connection.run_transaction(work, retry=FAST)
            assert failed.value.code == "UNIQUE_VIOLATION"
            state = connection.session_state
    assert state is mnemic.SessionState.NONE
    assert attempts == [1]
    with mnemic.connect(url, heartbeat_interval=None) as connection:
        assert _count(connection) == 1


@pytest.mark.parametrize("asynchronous", [False, True], ids=["sync", "async"])
def test_run_transaction_commits_once_rows_left_unread_ended(
    server_url: str, database: str, asynchronous: bool
) -> None:
    """The rows of a query the function left unread are read to their end before the COMMIT and stay readable."""
    url = with_database(server_url, database)
    query = "FROM SERIES 1 TO 6001 [s] SELECT [Value]"

    def work(transaction: mnemic.Transaction) -> mnemic.Rows:
        return transaction.query(query)

    async def work_async(transaction: mnemic.AsyncTransaction) -> mnemic.AsyncRows:
        return await transaction.query(query)

    async def run_async() -> int:
        async with await mnemic.AsyncConnection.connect(url, heartbeat_interval=None) as connection:
            rows = await connection.run_transaction(work_async, retry=FAST)
            return len([row async for row in rows])

    if asynchronous:
        read = asyncio.run(run_async())
    else:
        with mnemic.connect(url, heartbeat_interval=None) as connection:
            read = len(list(connection.run_transaction(work, retry=FAST)))
    assert read == 6000


def test_batch_commits_all_or_nothing(server_url: str, database: str) -> None:
    url = with_database(server_url, database)
    _schema(url)
    with mnemic.connect(url, heartbeat_interval=None) as connection:
        outcomes = connection.batch(
            [("INSERT INTO [T].[Items] ([Id]: @id, [Value]: 0)", {"id": index}) for index in range(2, 52)]
        )
        assert len(outcomes) == 50
        assert _count(connection) == 51
        with pytest.raises(mnemic.BatchError) as failed:
            connection.batch(
                [
                    "INSERT INTO [T].[Items] ([Id]: 100, [Value]: 0)",
                    "INSERT INTO [T].[Items] ([Id]: 1, [Value]: 0)",
                    "INSERT INTO [T].[Items] ([Id]: 101, [Value]: 0)",
                ]
            )
        assert failed.value.index == 1
        assert isinstance(failed.value.error, mnemic.ServerError)
        assert failed.value.error.code == "UNIQUE_VIOLATION"
        assert _count(connection) == 51
        assert connection.session_state is mnemic.SessionState.NONE


def test_async_batch_and_retried_transaction(server_url: str, database: str) -> None:
    url = with_database(server_url, database)
    _schema(url)

    async def run() -> int:
        async with mnemic.AsyncConnectionPool(url, heartbeat_interval=None) as pool:
            await pool.batch(
                [
                    "INSERT INTO [T].[Items] ([Id]: 2, [Value]: 0)",
                    "UPDATE [T].[Items] SET ([Value]: 5) CONFIRM UPDATE ALL",
                ]
            )

            async def work(transaction: mnemic.AsyncTransaction) -> int:
                rows = await transaction.query("FROM [T].[Items] SELECT [Value]")
                return sum([row["Value"] async for row in rows])

            return await pool.run_transaction(work, retry=FAST)

    assert asyncio.run(run()) == 10
