# SPDX-License-Identifier: Apache-2.0
"""Faults a client of several servers may have that no trace and no scenario of the kit shows: a write sent twice, a
call that never ends or never rests, a write that is forgotten, a healthy connection that is cut, and a socket left
open."""

from __future__ import annotations

import asyncio
import contextlib
import gc
import socket
import time
from collections.abc import Iterator
from concurrent.futures import ThreadPoolExecutor
from typing import Any

import pytest

import mnemic
from mnemic._groups import servers as group_servers
from mnemic.errors import ErrorClass, server_error
from support.both import KINDS, eventually, pool_of
from support.group_traces import timers_of
from support.kit import load
from support.relay import Relay
from support.scripted_group import TRANSACTION, ScriptedGroup

Json = dict[str, Any]

KIT = load("groups.json")
WRITES: Json = {"epoch": 7, "flags": ["writes", "reads", "staleReads", "outcomes"]}
READS: Json = {"epoch": 7, "flags": ["reads", "staleReads"], "writable": "a"}

both = pytest.mark.parametrize("kind", KINDS)


@pytest.fixture(autouse=True)
def _short_times(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(group_servers, "TIMERS", timers_of(KIT["times"]))


@contextlib.contextmanager
def _servers(answers: Json | None = None, b: Json | None = None) -> Iterator[ScriptedGroup]:
    a = {"tells": WRITES, "answers": answers or {}}
    with ScriptedGroup({"servers": {"a": a, "b": {"tells": READS, **(b or {})}}}, KIT) as group:
        yield group


def _url(port: int, more: str = "") -> str:
    return f"tcp://app:secret@127.0.0.1:{port}/shop{more}"


def _words(group: ScriptedGroup, name: str) -> list[str]:
    return [each.word for each in group.received(name)]


# A write that is sent twice


@both
@pytest.mark.parametrize("code", ["Transient/BUSY", "Conflict/WRITE_CONFLICT", "Cancellation/SESSION_TERMINATED"])
def test_a_failure_from_elsewhere_repeats_no_write_that_took_effect(kind: str, code: str) -> None:
    """An error of another pool or database is none of this transaction, which the pool rolls back, and one the function
    raises after a `COMMIT` of its own changes nothing of what that committed."""
    name, _, code = code.partition("/")
    elsewhere = server_error("busy elsewhere", ErrorClass[name.upper()], code)

    def work(transaction: Any) -> None:
        transaction.execute("WORK")
        raise elsewhere

    def commits(transaction: Any) -> None:
        transaction.execute("WORK")
        transaction.execute("COMMIT")
        raise elsewhere

    with _servers() as group, pool_of(kind, url=_url(group.servers["a"].port)) as pool:
        for function, sent in ((work, ["BEGIN", "WORK"]), (commits, ["BEGIN", "WORK", "COMMIT"])):
            before = len(_words(group, "a"))
            with pytest.raises(mnemic.ServerError) as raised:
                pool.run_transaction(function)
            assert raised.value is elsewhere
            assert _words(group, "a")[before:] == sent


@both
@pytest.mark.parametrize("word", ["COMMIT", "commit"])
def test_a_function_whose_own_commit_is_lost_runs_no_more(kind: str, word: str) -> None:
    def work(transaction: Any) -> None:
        transaction.execute("WORK")
        transaction.execute(word)

    with _servers({word: ["(close)"]}) as group, pool_of(kind, url=_url(group.servers["a"].port)) as pool:
        with pytest.raises(mnemic.MnemicError):
            pool.run_transaction(work)
        assert _words(group, "a") == ["BEGIN", "WORK", word]


# A call that never ends, or never rests


@both
def test_calls_that_wait_for_a_place_end_when_the_pool_closes(kind: str) -> None:
    calls, rounds = (20, 25) if kind == "blocking" else (100, 100)
    options: Json = {"max_size": 1, "acquire_timeout": 60}

    def blocking(url: str, threads: ThreadPoolExecutor) -> list[BaseException | None]:
        with mnemic.ConnectionPool(url, **options) as pool:
            lease = pool.acquire()
            waiting = [threads.submit(pool.execute, "WORK") for _ in range(calls)]
            assert eventually(lambda: pool.waiting == calls)
            closing = threads.submit(pool.close, 5)
            errors = [each.exception(3) for each in waiting]
            lease.release()
            closing.result(5)
            return errors

    async def asynchronous(url: str) -> list[BaseException | mnemic.Outcome]:
        async with mnemic.AsyncConnectionPool(url, **options) as pool:
            lease = await pool.acquire()
            waiting = [asyncio.create_task(pool.execute("WORK")) for _ in range(calls)]
            for _ in range(5):
                await asyncio.sleep(0)
            assert pool.waiting == calls
            closing = asyncio.create_task(pool.close(5))
            errors = await asyncio.wait_for(asyncio.gather(*waiting, return_exceptions=True), 3)
            await lease.release()
            await closing
            return errors

    with _servers() as group, ThreadPoolExecutor(calls + 1) as threads:
        url = _url(group.servers["a"].port)
        for _ in range(rounds):
            errors = blocking(url, threads) if kind == "blocking" else asyncio.run(asynchronous(url))
            assert len(errors) == calls
            assert all(isinstance(error, mnemic.InterfaceError) for error in errors), errors


@both
def test_an_address_that_leads_to_another_server_keeps_no_call_busy(kind: str) -> None:
    answers = {"WORK": [{"waitMs": 200}, "done"]}
    with (
        ThreadPoolExecutor() as threads,
        _servers(answers) as group,
        Relay(group.servers["a"].port) as relay,
        pool_of(kind, url=_url(relay.port)) as pool,
    ):
        pool.execute("WORK")
        assert eventually(
            lambda: [server.state for server in pool.servers] == [mnemic.ServerState.UP, mnemic.ServerState.UP]
        )
        relay.target = group.servers["b"].port
        for call in [threads.submit(pool.execute, "WORK") for _ in range(2)]:
            call.result(5)
        # The next read finds the connections of the first server idle, and the address no longer leads there.
        began, spent = time.monotonic(), time.process_time()
        assert len(list(pool.query("ROWS", reads="read-only"))) == 1
        assert time.monotonic() - began < 1
        assert time.process_time() - spent < 0.5


@both
def test_a_call_in_a_full_pool_fails_at_once_when_the_addresses_lead_to_two_groups(kind: str) -> None:
    with (
        _servers(b={"tells": {"epoch": 3, "flags": ["reads"], "servers": ["b"], "group": 2}}) as group,
        Relay(group.servers["b"].port) as relay,
    ):
        relay.holds = True
        url = f"tcp://app:secret@127.0.0.1:{group.servers['a'].port},127.0.0.1:{relay.port}/shop"
        with (
            ThreadPoolExecutor() as threads,
            pool_of(kind, url=url, max_size=1, select_timeout=30, acquire_timeout=30) as pool,
            pool.connection() as lease,
        ):
            lease.execute("WORK")
            call = threads.submit(pool.execute, "WORK")
            assert eventually(lambda: pool.waiting == 1)
            relay.let_go()
            with pytest.raises(mnemic.NoServerError) as raised:
                call.result(10)
            assert raised.value.code == "SERVERS_NOT_ONE_GROUP"
            assert not raised.value.retryable
            # The holder of the one connection goes on.
            lease.execute("WORK")


@both
def test_a_connection_given_back_serves_a_call_that_waits_to_open_one(kind: str) -> None:
    with (
        ThreadPoolExecutor() as threads,
        _servers() as group,
        Relay(group.servers["a"].port) as relay,
        pool_of(kind, url=_url(relay.port, "?direct=false")) as pool,
    ):
        leases = [pool.acquire() for _ in range(3)]
        assert eventually(lambda: len(pool.servers) == 2)
        # The server signs nobody in for a while, as one many clients come to at once.
        relay.holds = True
        before = relay.accepted
        calls = [threads.submit(pool.execute, "WORK") for _ in range(5)]
        assert eventually(lambda: relay.accepted >= before + 2)
        time.sleep(0.05)
        for lease in leases:
            lease.release()
        assert eventually(lambda: sum(1 for call in calls if call.done() and call.exception() is None) >= 3, 1)
        relay.let_go()
        for call in calls:
            call.result(5)


# A write that is forgotten


WAYS = [
    "the pool",
    "the pool, without a position",
    "a lease, lost",
    "a lease, in doubt",
    "a lease, cancelled",
    "a lease, rows dropped unread",
    "a lease, COMMIT lost",
    "a lease, COMMIT without a position",
    "a function's own COMMIT, lost",
    "a function's own COMMIT, without a position",
    "the pool, rows dropped unread",
]


def _writes_somehow(pool: Any, how: str) -> None:
    if how == "the pool":
        with pytest.raises(mnemic.MnemicError):
            pool.execute("LOST")
        return
    if how == "the pool, without a position":
        pool.execute("WORK")
        return
    if how == "the pool, rows dropped unread":
        pool.query("RETURNING", reads="writable")
        gc.collect()
        return
    if how.startswith("a function"):

        def work(transaction: Any) -> None:
            transaction.execute("WORK")
            with contextlib.suppress(mnemic.MnemicError):
                transaction.execute("COMMIT")

        with contextlib.suppress(mnemic.MnemicError):
            pool.run_transaction(work, retry=None)
        return
    with pool.connection() as lease:
        match how.partition(", ")[2]:
            case "lost":
                with pytest.raises(mnemic.MnemicError):
                    lease.execute("LOST")
            case "in doubt":
                with pytest.raises(mnemic.MnemicError):
                    lease.execute("DOUBT")
            case "cancelled":
                with pytest.raises((mnemic.MnemicError, TimeoutError)):
                    lease.execute("SILENT", timeout=0.1)
            case "rows dropped unread":
                lease.query("RETURNING")
                gc.collect()
            case _:
                lease.execute("BEGIN")
                lease.execute("WORK")
                with contextlib.suppress(mnemic.MnemicError):
                    lease.execute("COMMIT")


@both
@pytest.mark.parametrize("direct", [False, True])
@pytest.mark.parametrize("how", WAYS)
def test_a_write_of_unknown_position_makes_the_next_read_current(kind: str, how: str, direct: bool) -> None:
    answers = {
        "KNOWN": ["position 7, current", "done"],
        "LOST": ["(close)"],
        "SILENT": [],
        "DOUBT": ["Transient/BUSY, in doubt"],
        "RETURNING": ["schema", "row", "end of rows"],
        "COMMIT": ["done, no transaction"] if "without" in how else ["(close)"],
    }
    more = "?reads=nearest&staleness=30s" + ("&direct=true" if direct else "")
    with (
        _servers(answers, {"dead": True}) as group,
        pool_of(kind, url=_url(group.servers["a"].port, more), cancel_grace=0.1) as pool,
    ):
        pool.execute("KNOWN")
        list(pool.query("ROWS"))
        assert group.received("a")[-1].declared == (30_000, 7)
        _writes_somehow(pool, how)
        list(pool.query("ROWS"))
        assert group.received("a")[-1].declared == (0, None)
        # A lease whose rows nobody reads never comes back.
        pool.close(0.1)


# What an answer that is lost is reported as


@both
def test_a_question_whose_answer_is_lost_is_asked_again(kind: str) -> None:
    told = ["schema of an outcome", "committed", "end of rows"]
    answers = {"KNOWN": ["position 7, current", "done"], "SHOW": [["(close)"], told]}
    with _servers(answers) as group, pool_of(kind, url=_url(group.servers["a"].port), settle_timeout=3) as pool:
        pool.execute("KNOWN")
        assert pool.transaction_outcome(TRANSACTION, 3).outcome == "committed"
        assert _words(group, "a") == ["KNOWN", "SHOW", "SHOW"]
        list(pool.query("ROWS", reads="read-only", staleness=30))
        assert [each.declared for each in group.received("a or b") if each.word == "ROWS"] == [(30_000, 7)]


@both
def test_a_question_nobody_answers_names_the_transaction_asked_about(kind: str) -> None:
    with (
        _servers({"SHOW": ["(close)"]}) as group,
        pool_of(kind, url=_url(group.servers["a"].port), settle_timeout=0.5) as pool,
    ):
        began = time.monotonic()
        with pytest.raises(mnemic.TransactionOutcomeUnknownError) as raised:
            pool.transaction_outcome(TRANSACTION, 3)
        assert raised.value.tx_id == TRANSACTION
        assert 0.3 < time.monotonic() - began < 3
        assert _words(group, "a").count("SHOW") > 1


@both
@pytest.mark.parametrize("rows", [0, 1])
def test_a_streamed_write_whose_answer_is_lost_is_in_doubt(kind: str, rows: int) -> None:
    answers = {"RETURNING": ["schema", *["row"] * rows, "(close)"]}
    with _servers(answers) as group, pool_of(kind, url=_url(group.servers["a"].port)) as pool:
        with pytest.raises(mnemic.TransactionOutcomeUnknownError) as raised:
            list(pool.query("RETURNING", reads="writable"))
        assert raised.value.tx_id is not None
        assert _words(group, "a") == ["RETURNING"]


# A healthy connection that is cut


@both
@pytest.mark.parametrize("direct", ["", "?direct=true"])
def test_a_statement_that_takes_long_to_send_is_not_cut_off(kind: str, direct: str) -> None:
    with (
        _servers() as group,
        Relay(group.servers["a"].port) as relay,
        pool_of(kind, url=_url(relay.port, direct)) as pool,
    ):
        pool.execute("WORK")
        relay.bytes_per_second = 4 << 20
        began = time.monotonic()
        pool.execute("WORK", {"Big": bytes(12 << 20)})
        assert time.monotonic() - began > 1
        assert _words(group, "a") == ["WORK", "WORK"]


# A socket that is left open


def test_an_opening_cancelled_at_any_turn_of_the_loop_leaves_no_socket() -> None:
    async def run() -> list[int]:
        with socket.create_server(("127.0.0.1", 0)) as listener:
            listener.setblocking(False)
            url = _url(listener.getsockname()[1])
            left = []
            for turns in range(1, 25):
                opening = asyncio.create_task(mnemic.AsyncConnection.connect(url))
                for _ in range(turns):
                    await asyncio.sleep(0)
                opening.cancel()
                with pytest.raises(asyncio.CancelledError):
                    await opening
                await asyncio.sleep(0.01)
                with contextlib.suppress(BlockingIOError):
                    peer, _ = listener.accept()
                    with peer:
                        peer.setblocking(False)
                        try:
                            while peer.recv(4096):
                                pass
                        except BlockingIOError:
                            left.append(turns)
                        except ConnectionError:
                            pass
            return left

    assert asyncio.run(run()) == []
