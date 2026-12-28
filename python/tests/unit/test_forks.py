# SPDX-License-Identifier: Apache-2.0
"""What a child process may use of what its parent opened before it forked: a pool, which begins anew there without a
connection, and nothing else. Whatever the child does, the parent's connections go on."""

from __future__ import annotations

import asyncio
import gc
import os
import threading
import warnings
from collections.abc import Callable, Iterator, Sequence
from typing import Final

import pytest

import mnemic
from support.both import eventually
from support.fake_engine import FakeEngine
from support.kit import load
from support.scripted_group import ScriptedGroup

if not hasattr(os, "fork"):
    pytest.skip("The platform does not fork.", allow_module_level=True)

SECONDS: Final = 60.0
KIT: Final = load("groups.json")


@pytest.fixture
def engine() -> Iterator[FakeEngine]:
    with FakeEngine() as running:
        yield running


def _in_child(work: Callable[[], object]) -> str:
    """What `work` returns in a forked child, or the error it raises there."""
    reading, writing = os.pipe()
    with warnings.catch_warnings():
        # From Python 3.12 on, forking a process with threads warns, and the tests' engine has some.
        warnings.simplefilter("ignore")
        child = os.fork()
    if not child:
        # The child never returns to pytest, and no alarm outlives it.
        try:
            os.close(reading)
            watchdog = threading.Timer(SECONDS, os._exit, (1,))
            watchdog.daemon = True
            watchdog.start()
            try:
                said = str(work())
            except BaseException as error:
                said = f"{type(error).__name__}: {error} <- {error.__cause__}"
            os.write(writing, said.encode())
        finally:
            os._exit(0)
    os.close(writing)
    with os.fdopen(reading, "rb") as answer:
        said = answer.read().decode()
    os.waitpid(child, 0)
    return said


def _affected(outcome: mnemic.Outcome) -> int | None:
    return outcome.affected_count


def test_a_pool_begins_anew_in_a_child(engine: FakeEngine) -> None:
    with mnemic.ConnectionPool(engine.url, max_size=1) as pool:
        with pool.connection() as lease:
            lease.execute("WRITE 1")

            def work() -> object:
                held = pool.size, pool.idle_count, pool.leased_count
                outcome = pool.execute("WRITE 2")
                pool.close()
                return held, _affected(outcome)

            assert _in_child(work) == "((0, 0, 0), 1)"
            assert _affected(lease.execute("WRITE 3")) == 1
        assert _affected(pool.execute("WRITE 4")) == 1
        assert pool.size == 1


def test_a_pool_whose_lock_another_thread_held_works_in_a_child(engine: FakeEngine) -> None:
    with mnemic.ConnectionPool(engine.url) as pool:
        pool.execute("WRITE 1")
        held, go = threading.Event(), threading.Event()

        def hold() -> None:
            with pool._servers.lock:
                held.set()
                go.wait(SECONDS)

        holder = threading.Thread(target=hold)
        holder.start()
        held.wait(SECONDS)
        try:
            assert _in_child(lambda: _affected(pool.execute("WRITE 2"))) == "1"
        finally:
            go.set()
            holder.join()


@pytest.mark.parametrize("use", ["execute", "query", "ping", "reset", "transaction", "batch"])
def test_a_connection_is_the_parents_alone(engine: FakeEngine, use: str) -> None:
    calls: dict[str, Callable[[mnemic.Connection], object]] = {
        "execute": lambda db: db.execute("WRITE 2"),
        "query": lambda db: list(db.query("ROWS 1")),
        "ping": lambda db: db.ping(),
        "reset": lambda db: db.reset(),
        "transaction": lambda db: db.run_transaction(lambda transaction: transaction.execute("WRITE 2")),
        "batch": lambda db: db.batch(["WRITE 2"]),
    }
    with mnemic.connect(engine.url) as db:
        db.execute("WRITE 1")
        said = _in_child(lambda: calls[use](db))
        assert said.startswith("ConnectionClosedError: The connection is closed. <- ")
        assert "the process forked" in said
        assert _affected(db.execute("WRITE 3")) == 1
    assert "WRITE 2" not in engine.log.texts()


def test_a_child_that_closes_and_collects_what_it_was_left_ends_nothing_of_the_parents(engine: FakeEngine) -> None:
    pool = mnemic.ConnectionPool(engine.url)
    held = [mnemic.connect(engine.url), mnemic.connect(engine.url)]
    lease = pool.acquire()

    def work() -> object:
        held[0].close()
        held.clear()
        lease.release()
        gc.collect()
        return "done"

    assert _in_child(work) == "done"
    assert [_affected(connection.execute("WRITE 1")) for connection in held] == [1, 1]
    assert _affected(lease.execute("WRITE 1")) == 1
    lease.release()
    pool.close()
    for connection in held:
        connection.close()


def test_rows_and_a_subscription_end_in_a_child(engine: FakeEngine) -> None:
    with mnemic.connect(engine.url) as db, mnemic.connect(engine.url) as other:
        rows = db.query("ROWS 100000")
        subscription = other.subscribe("SUBSCRIBE TO [Shop].[Orders]")
        assert _in_child(lambda: len(list(rows))).startswith("ConnectionLostError: The connection is closed.")
        assert _in_child(lambda: subscription.get(1.0)).startswith("ConnectionLostError: The connection is closed.")
        assert len(list(rows)) == 100_000


def test_an_asyncio_pool_begins_anew_in_a_child(engine: FakeEngine) -> None:
    async def anew(pool: mnemic.AsyncConnectionPool) -> object:
        held = pool.size
        outcome = await pool.execute("WRITE 2")
        await pool.close()
        return held, _affected(outcome)

    async def run() -> None:
        async with mnemic.AsyncConnectionPool(engine.url) as pool:
            connection = await mnemic.AsyncConnection.connect(engine.url)
            async with pool.connection() as lease:
                await lease.execute("WRITE 1")

                def work() -> object:
                    # The parent's loop does not go on in its child, whose thread it still marks as its own.
                    asyncio._set_running_loop(None)
                    said = asyncio.run(anew(pool))
                    try:
                        asyncio.run(_execute(connection))
                    except mnemic.ConnectionClosedError as refused:
                        return said, "the process forked" in str(refused.__cause__)
                    return said, "ran"

                assert _in_child(work) == "((0, 1), True)"
                assert _affected(await lease.execute("WRITE 3")) == 1
            assert _affected(await connection.execute("WRITE 4")) == 1
            await connection.close()

    asyncio.run(run())


def test_a_pool_that_follows_servers_finds_them_anew_in_a_child() -> None:
    with _servers() as group, mnemic.ConnectionPool(_url(group)) as pool:
        pool.execute("WORK")
        assert eventually(lambda: _up(pool.servers) == 2)
        connected = len(group.servers["b"].connects)

        def work() -> object:
            known = _up(pool.servers)
            pool.execute("WORK")
            found = eventually(lambda: _up(pool.servers) == 2)
            pool.close()
            return known, found, eventually(lambda: not any("mnemic" in each.name for each in threading.enumerate()))

        assert _in_child(work) == "(0, True, True)"
        assert len(group.servers["b"].connects) > connected
        # The parent still has its watches and its connection.
        assert _up(pool.servers) == 2
        pool.execute("WORK")


def test_an_asyncio_pool_that_follows_servers_finds_them_anew_in_a_child() -> None:
    async def both_up(pool: mnemic.AsyncConnectionPool) -> bool:
        for _ in range(1000):
            if _up(pool.servers) == 2:
                return True
            await asyncio.sleep(0.005)
        return False

    async def anew(pool: mnemic.AsyncConnectionPool) -> object:
        known = _up(pool.servers)
        await pool.execute("WORK")
        found = await both_up(pool)
        await pool.close()
        return known, found

    async def run() -> None:
        with _servers() as group:
            async with mnemic.AsyncConnectionPool(_url(group)) as pool:
                await pool.execute("WORK")
                assert await both_up(pool)

                def work() -> object:
                    asyncio._set_running_loop(None)
                    return asyncio.run(anew(pool))

                assert _in_child(work) == "(0, True)"
                assert _up(pool.servers) == 2
                await pool.execute("WORK")

    asyncio.run(run())


def _servers() -> ScriptedGroup:
    flags = ["reads", "staleReads", "outcomes"]
    a = {"tells": {"epoch": 7, "flags": ["writes", *flags]}}
    return ScriptedGroup({"servers": {"a": a, "b": {"tells": {"epoch": 7, "flags": flags, "writable": "a"}}}}, KIT)


def _url(group: ScriptedGroup) -> str:
    return f"tcp://app:secret@127.0.0.1:{group.servers['a'].port}/shop"


def _up(servers: Sequence[mnemic.ServerInfo]) -> int:
    return [server.state for server in servers].count(mnemic.ServerState.UP)


async def _execute(connection: mnemic.AsyncConnection) -> object:
    try:
        return await connection.execute("WRITE 9")
    finally:
        await connection.close()
