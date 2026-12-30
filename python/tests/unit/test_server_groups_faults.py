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
from dataclasses import replace
from typing import Any

import pytest

import mnemic
from mnemic import _sockets
from mnemic._groups import servers as group_servers
from mnemic._groups.fleet import Fleet
from mnemic._groups.repeats import Work
from mnemic._groups.servers import Failed, Given
from mnemic._servers import clock
from mnemic.errors import ErrorClass, server_error
from mnemic.protocol.group import GroupFlags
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
def _servers(
    answers: Json | None = None, b: Json | None = None, *, settle_timeout: int = 0, **a: Any
) -> Iterator[ScriptedGroup]:
    """The servers `a` and `b`. They refuse a question that waits longer than the `settle_timeout` of the pool allows,
    by default the one of the kit."""
    kit = KIT | {"times": KIT["times"] | {"settleMs": settle_timeout * 1000}} if settle_timeout else KIT
    first = {"tells": WRITES, "answers": answers or {}, **a}
    with ScriptedGroup({"servers": {"a": first, "b": {"tells": READS, **(b or {})}}}, kit) as group:
        yield group


def _url(port: int, more: str = "") -> str:
    return f"tcp://app:secret@127.0.0.1:{port}/shop{more}"


def _words(group: ScriptedGroup, name: str) -> list[str]:
    return [each.word for each in group.received(name)]


# A write that is sent twice


@both
@pytest.mark.parametrize(
    ("code", "fails", "word", "runs"),
    [
        ("Transient/BUSY", 5, None, 6),
        ("Conflict/WRITE_CONFLICT", 1, None, 2),
        ("Cancellation/SESSION_TERMINATED", 3, None, 1),
        ("Cancellation/COMMIT_OUTCOME_UNKNOWN", 3, None, 1),
        ("Transient/BUSY", 3, "COMMIT", 1),
        ("Transient/BUSY", 3, "commit", 1),
    ],
)
def test_a_failure_from_elsewhere_writes_nothing_twice(
    kind: str, code: str, fails: int, word: str | None, runs: int
) -> None:
    """An error of another pool or database decides by its class, as any failure of the function's own: the attempt was
    rolled back before the function runs again, and after a `COMMIT` of its own it never does."""
    name, _, code = code.partition("/")
    elsewhere = server_error("elsewhere", ErrorClass[name.upper()], code)
    ran = 0

    def work(transaction: Any) -> None:
        nonlocal ran
        ran += 1
        transaction.execute("WORK")
        if word is not None:
            transaction.execute(word)
        if ran <= fails:
            raise elsewhere

    attempt = ["BEGIN", "WORK"] if word is None else ["BEGIN", "WORK", word]
    retry = mnemic.RetryPolicy(attempts=3, initial_delay=0.001)
    with (
        _servers({"commit": ["done, no transaction"]}) as group,
        pool_of(kind, url=_url(group.servers["a"].port)) as pool,
    ):
        if runs > fails:
            pool.run_transaction(work, retry=retry)
        else:
            with pytest.raises(mnemic.ServerError) as raised:
                pool.run_transaction(work, retry=retry)
            assert raised.value is elsewhere
        assert ran == runs
        assert _words(group, "a") == attempt * runs + (["COMMIT"] if runs > fails else [])
        assert group.servers["a"].rollbacks == (0 if word is not None else min(runs, fails))


@both
@pytest.mark.parametrize("caught", [False, True])
@pytest.mark.parametrize("answer", ["(close)", "Transient/BUSY, in doubt", "Cancellation/COMMIT_OUTCOME_UNKNOWN"])
@pytest.mark.parametrize("word", ["COMMIT", "commit"])
def test_a_function_whose_own_commit_is_in_doubt_runs_no_more(kind: str, word: str, answer: str, caught: bool) -> None:
    def work(transaction: Any) -> None:
        transaction.execute("WORK")
        with contextlib.suppress(mnemic.MnemicError) if caught else contextlib.nullcontext():
            transaction.execute(word)

    with _servers({word: [answer]}) as group, pool_of(kind, url=_url(group.servers["a"].port)) as pool:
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


WAITS: dict[str, Json] = {
    "a server": {"tells": {"epoch": 7, "flags": ["reads"]}},
    "an opening": {"silent": True},
    "an opening of one server": {"silent": True, "tells": None},
    # With one address alone its answer is final; with two, a call waits for the one or the other.
    "a server that is busy": {"refuses": {"session": "Transient/BUSY"}, "b": {"dead": True}},
    "a statement's next attempt": {"answers": {"WORK": ["Transient/BUSY, nothing in doubt"]}},
    "a transaction's next attempt": {"answers": {"WORK": ["Transient/BUSY, nothing in doubt"]}},
    "a question's next attempt": {"answers": {"SHOW": ["(close)"]}},
    "a COMMIT's next question": {"answers": {"COMMIT": ["(close)"], "SHOW": ["(close)"]}},
}


@both
@pytest.mark.parametrize("what", WAITS)
def test_whatever_a_call_waits_for_it_ends_when_the_pool_closes(
    kind: str, what: str, monkeypatch: pytest.MonkeyPatch
) -> None:
    calls = 5
    asks = "COMMIT" in what or "question" in what
    longest = replace(timers_of(KIT["times"]), pause_first_ms=60_000, pause_most_ms=60_000, check_ms=60_000)
    monkeypatch.setattr(group_servers, "TIMERS", longest)

    def call(pool: Any) -> None:
        if "transaction" in what or "COMMIT" in what:
            retry = mnemic.RetryPolicy(initial_delay=60, max_delay=60)
            pool.run_transaction(lambda transaction: transaction.execute("WORK"), retry=retry)
        elif "question" in what:
            pool.transaction_outcome(TRANSACTION, 3)
        else:
            pool.execute("WORK")

    with (
        ThreadPoolExecutor(calls) as threads,
        _servers(**WAITS[what], settle_timeout=60) as group,
        pool_of(
            kind,
            url=group.addressed("tcp://app:secret@{a},{b}/shop" if "busy" in what else "tcp://app:secret@{a}/shop"),
            max_size=calls,
            select_timeout=60,
            settle_timeout=60,
            connect_timeout=60,
            acquire_timeout=60,
        ) as pool,
    ):
        servers = getattr(pool, "_target", pool)._servers
        servers.fleet.rules._random = lambda: 1.0
        waiting = [threads.submit(call, pool) for _ in range(calls)]

        def paused() -> bool:
            """Whether each made its first attempt and waits for its next one."""
            made = _words(group, "a").count("SHOW" if asks else "WORK")
            return made == calls and len(servers._pauses) + servers.fleet.waiting == calls

        assert "next" not in what or eventually(paused), waiting
        time.sleep(0.2)
        began = time.monotonic()
        pool.close(5)
        unknown = mnemic.TransactionOutcomeUnknownError if asks else mnemic.InterfaceError
        for each in waiting:
            failure = each.exception(20)
            assert isinstance(failure, unknown), failure
            assert "closed" in str(failure)
        assert time.monotonic() - began < 20


ASKING: dict[str, list[Any]] = {
    "the answer": [],
    "the next question": ["(close)"],
    "a server": [{"change": {"a": {"epoch": 7, "flags": ["reads"]}}}, "(close)"],
}


@both
@pytest.mark.parametrize("application", [False, True])
@pytest.mark.parametrize("what", ASKING)
def test_a_pool_that_closes_ends_a_question_and_leaves_the_outcome_unknown(
    kind: str, what: str, application: bool, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Whatever the call that asks waits for, it ends at once, although `close` would wait for the connection it uses.
    That the pool is closed is no answer: the transaction may have committed."""
    longest = replace(timers_of(KIT["times"]), pause_first_ms=60_000, pause_most_ms=60_000)
    monkeypatch.setattr(group_servers, "TIMERS", longest)

    def call(pool: Any) -> None:
        if application:
            pool.transaction_outcome(TRANSACTION, 3)
        else:
            pool.run_transaction(lambda transaction: transaction.execute("WORK"))

    with (
        ThreadPoolExecutor() as threads,
        _servers({"COMMIT": ["(close)"], "SHOW": ASKING[what]}, settle_timeout=60) as group,
        pool_of(kind, url=_url(group.servers["a"].port), select_timeout=60, settle_timeout=60) as pool,
    ):
        waiting = threads.submit(call, pool)
        assert eventually(lambda: "SHOW" in _words(group, "a"))
        time.sleep(0.2)
        began = time.monotonic()
        pool.close(5)
        failure = waiting.exception(20)
        assert time.monotonic() - began < 20
        assert isinstance(failure, mnemic.TransactionOutcomeUnknownError), failure
        assert failure.tx_id == TRANSACTION
        assert "closed" in str(failure)
        assert isinstance(failure.__cause__, mnemic.InterfaceError)
        with pytest.raises(mnemic.InterfaceError, match="closed"):
            pool.transaction_outcome(TRANSACTION, 3)


def test_nothing_replaces_the_end_of_the_pool() -> None:
    """A call that was given a server just before the pool closed is told of the end, whatever the rules decided."""
    with _servers() as group, mnemic.ConnectionPool(_url(group.servers["a"].port), max_size=1) as pool:
        lease = pool.acquire()
        servers = pool._servers
        with servers.lock:
            now = time.monotonic() * 1000
            ticket = servers.fleet.call(now, servers.repeats(pool._reading(None, None, None)), lambda: None, 60_000)
            assert servers.fleet.step(ticket, now) is None
            assert not isinstance(ticket.call.answer, Failed)
        pool.close(0)
        with servers.lock, pytest.raises(mnemic.InterfaceError, match="closed"):
            servers.fleet.step(ticket, now)
        lease.release()


@both
@pytest.mark.parametrize("transaction", [False, True])
def test_a_server_that_ends_each_session_is_not_stormed(
    kind: str, transaction: bool, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(group_servers, "TIMERS", replace(timers_of(KIT["times"]), pause_first_ms=200))

    def call(pool: Any) -> None:
        if transaction:
            retry = mnemic.RetryPolicy(initial_delay=0.2)
            pool.run_transaction(lambda transaction: transaction.execute("WORK"), retry=retry)
        else:
            pool.execute("WORK")

    with (
        ThreadPoolExecutor() as threads,
        _servers(hangsUp=True) as group,
        pool_of(kind, url=_url(group.servers["a"].port), select_timeout=1) as pool,
    ):
        # Each pause at its full length: at most 41 sessions were seen so, and without any pause from 102 of
        # asyncio transactions, the calls a storm shows best with.
        getattr(pool, "_target", pool)._servers.fleet.rules._random = lambda: 1.0
        for each in [threads.submit(call, pool) for _ in range(4)]:
            assert isinstance(each.exception(10), mnemic.MnemicError)
        assert group.servers["a"].sessions < 70


def test_the_pauses_after_attempts_of_which_nothing_was_written() -> None:
    """None after the first in a row, then one that grows; an attempt that was written begins the row anew."""
    ended = mnemic.ConnectionClosedError("It ended.")
    busy = {"BUSY": ["Transient/BUSY, nothing in doubt"]}
    with _servers(busy) as group, mnemic.ConnectionPool(_url(group.servers["a"].port)) as pool:
        pool.execute("WORK")
        servers = pool._servers
        servers.fleet.rules._random = lambda: 1.0
        first = servers.fleet.rules.timers.pause_first_ms
        repeats = servers.repeats(pool._reading(None, None, None))
        servers.release(servers.acquire(repeats))

        def pause(answer: Any, error: BaseException) -> float:
            """How long the only server is not asked, after which it is."""
            with servers._fleet() as fleet:
                assert fleet.follows(repeats, Work.STATEMENT, answer, error, clock())
                assert repeats.call is not None
                held = repeats.call.attempts.paused_until - fleet.rules.now
            asked = time.monotonic()
            servers.release(servers.acquire(repeats))
            assert (time.monotonic() - asked) * 1000 >= held - 1
            return held

        # The only server that takes writes failed, which makes no pause after the first either.
        pauses = [pause(None, ended) for _ in range(4)]
        assert pauses == pytest.approx([0, first, 2 * first, 4 * first], abs=0.01)
        with pool.connection() as lease:
            with pytest.raises(mnemic.TransientError) as refused:
                lease.execute("BUSY")
            answer = lease._connection._latest
        assert answer is not None
        assert pause(answer, refused.value) == pytest.approx(first, abs=0.01)
        assert pause(None, ended) == pytest.approx(0, abs=0.01)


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
        assert time.monotonic() - began < 10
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
@pytest.mark.parametrize("way", ["takes no writes", "is suspected"])
def test_an_opening_that_was_ended_harms_neither_its_call_nor_its_server(kind: str, way: str) -> None:
    """The server takes no writes for a moment, or is suspected, which ends the opening of a call, and is well again
    before the call noticed. The call then has the same server as before, and opens anew."""
    states: list[mnemic.ServerState] = []

    def seen(known: tuple[mnemic.ServerInfo, ...]) -> None:
        states.extend(server.state for server in known)

    with (
        ThreadPoolExecutor() as threads,
        _servers() as group,
        Relay(group.servers["a"].port) as relay,
        pool_of(kind, url=_url(relay.port), on_servers_changed=seen) as pool,
    ):
        lease = pool.acquire()
        servers = getattr(pool, "_target", pool)._servers
        assert eventually(lambda: len(servers.fleet.watches) == 2)
        relay.holds, accepted, sessions = True, relay.accepted, group.servers["a"].sessions
        call = threads.submit(pool.execute, "WORK")
        assert eventually(lambda: relay.accepted == accepted + 1)
        relay.holds = False
        states.clear()

        def move() -> None:
            report = group.servers["a"]._tells
            assert report is not None
            with servers._fleet() as fleet:
                (held,) = fleet.used.values()
                watch, now = fleet.watches[held.place.server.now], time.monotonic() * 1000
                if way == "is suspected":
                    fleet.ended(held.connection, mnemic.ConnectionClosedError("It ended."), now)
                    assert held.place.server.state is mnemic.ServerState.SUSPECT
                else:
                    without = report.flags & ~GroupFlags.TAKES_WRITES
                    fleet.watch_told(watch, replace(report, number=report.number + 1, flags=without), now)
                fleet.watch_told(watch, replace(report, number=report.number + 2), now)

        if kind == "blocking":
            move()
        else:
            pool._run(move)
        call.result(5)
        # A suspected server is checked too, which is no session.
        assert group.servers["a"].sessions == sessions + 1
        assert relay.accepted >= accepted + 2
        assert set(states) <= {mnemic.ServerState.UP}
        lease.release()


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
    "the pool, lost",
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
    "the pool, rows cut",
    "the pool, rows cut after a position",
    "the pool, in doubt with a position",
    "the pool, rows closed early",
    "the pool, rows cancelled",
    "the pool, rows out of time",
    "the pool, unknown",
    "a batch, COMMIT lost",
    "a batch, a write lost behind its ROLLBACK",
    "a batch, its first statement lost, which may commit by itself",
    "a lease, begun, COMMIT lost",
    "a lease, begun, behind COMMIT without a position",
    "a lease, begun, lost behind COMMIT",
    "a lease, begun, lost beside it",
    "a lease, begun, in doubt beside it",
    "a lease, begun, cancelled beside it",
    "a lease, begun, rows dropped beside it",
    "a function, lost beside it",
    "a function's own COMMIT, a write behind it",
    "a function's own COMMIT, a write lost behind it",
    "a function's own COMMIT, rows dropped behind it",
]
KEEPS = [
    "nothing",
    "a lease, begun, rolled back",
    "a lease, begun, lost inside",
    "a lease, begun, rows dropped inside",
    "a function, lost inside",
    "a function, BEGIN lost",
    "a function, rolled back",
]
"""What loses no position: a transaction that did not commit wrote nothing anyone can read, but for a statement that
commits beside it, such as `GRANT`."""


def _function(pool: Any, how: str) -> None:
    def work(transaction: Any) -> None:
        transaction.execute("WORK")
        if how.startswith("a function's own COMMIT"):
            with contextlib.suppress(mnemic.MnemicError):
                transaction.execute("COMMIT")
        match how.partition(", ")[2]:
            case "a write behind it":
                transaction.execute("WORK")
            case "a write lost behind it" | "lost inside" | "lost beside it":
                with contextlib.suppress(mnemic.MnemicError):
                    transaction.execute("DELETE" if "inside" in how else "LOST")
            case "rows dropped behind it":
                transaction.query("RETURNING")
                gc.collect()
            case "rolled back":
                raise LookupError

    with contextlib.suppress(mnemic.MnemicError, LookupError):
        pool.run_transaction(work, retry=None)


def _on_a_lease(lease: Any, how: str) -> None:
    begun = how.startswith("begun, ")
    if begun:
        lease.execute("BEGIN")
        lease.execute("WORK")
    match how.removeprefix("begun, "):
        case "lost" | "lost inside" | "lost beside it":
            with pytest.raises(mnemic.MnemicError):
                lease.execute("DELETE" if "inside" in how else "LOST")
        case "in doubt" | "in doubt beside it":
            with pytest.raises(mnemic.MnemicError):
                lease.execute("DOUBT")
        case "cancelled" | "cancelled beside it":
            with pytest.raises((mnemic.MnemicError, TimeoutError)):
                lease.execute("SILENT", timeout=0.1)
        case "rows dropped unread" | "rows dropped inside" | "rows dropped beside it":
            lease.query("UPDATE" if "inside" in how else "RETURNING")
            gc.collect()
        case "rolled back":
            lease.execute("ROLLBACK")
        case "COMMIT lost" | "COMMIT without a position":
            if not begun:
                lease.execute("WORK")
            with contextlib.suppress(mnemic.MnemicError):
                lease.execute("COMMIT")
        case "behind COMMIT without a position":
            lease.execute("COMMIT")
            lease.execute("WORK")
        case "lost behind COMMIT":
            lease.execute("COMMIT")
            with pytest.raises(mnemic.MnemicError):
                lease.execute("LOST")
        case _:
            raise AssertionError(how)


def _through_the_pool(pool: Any, how: str) -> None:
    match how:
        case "lost":
            with pytest.raises(mnemic.MnemicError):
                pool.execute("LOST")
        case "unknown":
            with pytest.raises(mnemic.CancellationError):
                pool.execute("UNKNOWN")
        case "without a position":
            pool.execute("WORK")
        case "rows dropped unread":
            pool.query("RETURNING", reads="writable")
            gc.collect()
        case "in doubt with a position":
            with pytest.raises(mnemic.MnemicError):
                pool.execute("DOUBTED")
        case "rows cut" | "rows cut after a position":
            with pytest.raises(mnemic.MnemicError):
                list(pool.query("CUT", reads="writable"))
        case "rows closed early":
            pool.query("LATE", reads="writable").close()
        case "rows cancelled":
            cancel = mnemic.CancelHandle()
            rows = pool.query("LATE", reads="writable", cancel=cancel)
            next(rows)
            cancel.cancel()
            with contextlib.suppress(mnemic.MnemicError):
                list(rows)
        case "rows out of time":
            with pytest.raises(mnemic.MnemicError):
                list(pool.query("LATE", reads="writable", timeout=0.1))
        case _:
            raise AssertionError(how)


def _writes_somehow(pool: Any, how: str) -> None:
    if how == "nothing":
        return
    who, _, what = how.partition(", ")
    if who.startswith("a function"):
        _function(pool, how)
    elif who == "a batch":
        with pytest.raises(mnemic.MnemicError):
            pool.batch(
                ["ROLLBACK", "WORK", "LOST"] if "ROLLBACK" in what else ["LOST"] if "first" in what else ["WORK"]
            )
    elif who == "a lease":
        with pool.connection() as lease:
            _on_a_lease(lease, what)
    else:
        _through_the_pool(pool, what)


@both
@pytest.mark.parametrize("direct", [False, True])
@pytest.mark.parametrize("how", [*WAYS, *KEEPS])
def test_a_write_of_unknown_position_makes_the_next_read_current(kind: str, how: str, direct: bool) -> None:
    answers = {
        "KNOWN": ["position 7, current", "done"],
        "LOST": ["(close)"],
        "DELETE": ["(close)"],
        "UPDATE": ["schema", "row", "end of rows"],
        "SILENT": [],
        "DOUBT": ["Transient/BUSY, in doubt"],
        "RETURNING": ["schema", "row", "end of rows"],
        "DOUBTED": ["position 9, current", "Transient/BUSY, in doubt"],
        "CUT": ["schema", "row", *(["position 9, current"] if "after" in how else []), "(close)"],
        "LATE": ["schema", "row", {"waitMs": 300}, "end of rows"],
        "UNKNOWN": ["Cancellation/COMMIT_OUTCOME_UNKNOWN"],
        "BEGIN": ["(close)"] if "BEGIN lost" in how else ["began"],
        "COMMIT": ["done, no transaction"] if "without" in how else ["(close)"],
    }
    if "behind" in how and "without" not in how:
        answers["COMMIT"] = ["position 7, current", "done, no transaction"]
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
        assert group.received("a")[-1].declared == ((30_000, 7) if how in KEEPS else (0, None))
        # A lease whose rows nobody reads never comes back.
        pool.close(0.1)


REFUSED = ["User/INVALID_STATEMENT, nothing in doubt"]
BUSY = ["Transient/BUSY, nothing in doubt"]
DOUBT = ["Transient/BUSY, in doubt"]
SAVED = ["position 9, current", "done, no transaction"]
OVER = ["done, no transaction"]
ENDED = ["position 7, current", *OVER]


@contextlib.contextmanager
def _batches_on(kind: str, where: str, answers: Json, **options: Any) -> Iterator[tuple[ScriptedGroup, Any, Any]]:
    """A pool that knows the position 7, and what runs a batch: the pool itself or a lease of it."""
    more = "?reads=nearest&staleness=30s"
    with (
        _servers({"KNOWN": ["position 7, current", "done"], **answers}, {"dead": True}) as group,
        pool_of(kind, url=_url(group.servers["a"].port, more), **options) as pool,
    ):
        pool.execute("KNOWN")
        if where == "pool":
            yield group, pool, pool
        else:
            with pool.connection() as lease:
                yield group, pool, lease


def _next_read(group: ScriptedGroup, pool: Any) -> tuple[int, int | None] | None:
    list(pool.query("ROWS"))
    declared: tuple[int, int | None] | None = group.received("a")[-1].declared
    return declared


@both
@pytest.mark.parametrize("where", ["pool", "lease"])
@pytest.mark.parametrize(
    ("batch", "answers", "read"),
    [
        # Each statement's answer. A position known counts, and one that nobody told asks for current data.
        ("INSERT 1|COMMIT|INSERT 2", [["done"], SAVED, REFUSED], (30_000, 9)),
        ("INSERT 1|COMMIT|INSERT 2", [["done"], SAVED, BUSY], (30_000, 9)),
        ("ROLLBACK|INSERT 1|INSERT 2", [ENDED, SAVED, REFUSED], (30_000, 9)),
        # Nothing is sent behind the refusal, so nothing is saved there.
        ("ROLLBACK|INSERT 1|INSERT 2", [ENDED, REFUSED, SAVED], (30_000, 7)),
        ("INSERT 1|COMMIT|INSERT 2", [["done"], OVER, REFUSED], (0, None)),
        ("INSERT 1|COMMIT", [["done"], DOUBT], (0, None)),
        ("INSERT 1|COMMIT|INSERT 2", [["done"], SAVED, DOUBT], (0, None)),
        # An error tells a position too, which says nothing of a write that is in doubt.
        ("INSERT 1|COMMIT", [["done"], ["position 9, current", *DOUBT]], (0, None)),
        ("ROLLBACK|INSERT 1|INSERT 2", [ENDED, SAVED, DOUBT], (0, None)),
        ("INSERT 1|COMMIT", [["done"], ["(close)"]], (0, None)),
        ("INSERT 1|COMMIT|INSERT 2", [["done"], SAVED, ["(close)"]], (0, None)),
        ("ROLLBACK|INSERT 1|INSERT 2", [ENDED, SAVED, ["(close)"]], (0, None)),
        # One that commits by itself beside the open transaction.
        ("GRANT 1", [DOUBT], (0, None)),
        ("INSERT 1|GRANT 1", [["done"], ["(close)"]], (0, None)),
        # None of these saves anything before the last `COMMIT`, which is never sent.
        ("INSERT 1|INSERT 2", [["done"], REFUSED], (30_000, 7)),
        ("INSERT 1|INSERT 2", [["done"], ["(close)"]], (30_000, 7)),
    ],
)
def test_the_next_read_does_not_miss_what_a_failed_batch_saved_by_itself(
    kind: str, where: str, batch: str, answers: list[list[str]], read: tuple[int, int | None]
) -> None:
    given: Json = {}
    for statement, answer in zip(batch.split("|"), answers, strict=True):
        given.setdefault(statement.split()[0], []).append(answer)
    # The pool sends a batch of safe statements again.
    given["INSERT"] = [*given.get("INSERT", []), REFUSED]
    with _batches_on(kind, where, given) as (group, pool, runs):
        with pytest.raises(mnemic.MnemicError):
            runs.batch(batch.split("|"))
        assert _next_read(group, pool) == read


@both
@pytest.mark.parametrize("where", ["pool", "lease"])
@pytest.mark.parametrize("how", ["cancelled, then lost", "cancelled, never answered", "out of time"])
@pytest.mark.parametrize("itself", [True, False])
def test_the_next_read_does_not_miss_what_a_batch_its_caller_stopped_saved(
    kind: str, where: str, how: str, itself: bool
) -> None:
    waits: list[Any] = [{"waitMs": 300}, "(close)"] if how == "cancelled, then lost" else []
    batch = ["INSERT 1", "COMMIT"] if itself else ["DELETE 1", "INSERT 1"]
    given: Json = {"COMMIT": waits} if itself else {"INSERT": waits}
    with _batches_on(kind, where, given, cancel_grace=0.1) as (group, pool, runs):
        stopped = pytest.raises((mnemic.MnemicError, asyncio.CancelledError, TimeoutError))
        if how == "out of time":
            with stopped:
                runs.batch(batch, timeout=0.2)
        else:
            cancel = mnemic.CancelHandle()
            with ThreadPoolExecutor(1) as threads:
                call = threads.submit(runs.batch, batch, cancel=cancel)
                word = batch[-1].split()[0]
                assert eventually(lambda: word in _words(group, "a"))
                cancel.cancel()
                with stopped:
                    call.result(10)
        assert _next_read(group, pool) == ((0, None) if itself else (30_000, 7))


@both
@pytest.mark.parametrize("stop", ["a cancellation", "a timeout"])
@pytest.mark.parametrize("end", [None, "(close)", *BUSY, "SessionTerminated"])
def test_a_batch_its_caller_stopped_is_not_sent_again(kind: str, stop: str, end: str | None) -> None:
    first: list[Any] = [] if end is None else [{"waitMs": 300}, end]
    with (
        _servers({"INSERT": [first, ["done"]]}, {"dead": True}) as group,
        pool_of(kind, url=_url(group.servers["a"].port), cancel_grace=1) as pool,
        ThreadPoolExecutor(1) as threads,
    ):
        cancel = mnemic.CancelHandle()
        options: dict[str, Any] = {"timeout": 0.2} if stop == "a timeout" else {"cancel": cancel}
        call = threads.submit(lambda: pool.batch(["INSERT"], **options))
        assert eventually(lambda: "INSERT" in _words(group, "a"))
        if stop == "a cancellation":
            cancel.cancel()
        with pytest.raises((mnemic.MnemicError, TimeoutError)):
            call.result(10)
        assert _words(group, "a") == ["BEGIN", "INSERT"]


@both
def test_a_current_answer_right_after_a_lost_write_ends_the_doubt(kind: str) -> None:
    """A read whose connection is there already leaves within the same millisecond as the client learned of the loss."""
    reader = {"answers": {"ROWS": ["schema", "position 9, current", "end of rows"]}}
    with (
        _servers({"WORK": ["(close)"]}, reader) as group,
        pool_of(kind, url=_url(group.servers["a"].port, "?reads=read-only&staleness=30s")) as pool,
    ):
        list(pool.query("ROWS"))
        for _ in range(10):
            with pytest.raises(mnemic.MnemicError):
                pool.execute("WORK")
            for read in ((0, None), (30_000, 9)):
                list(pool.query("ROWS"))
                assert group.received("b")[-1].declared == read


@pytest.mark.parametrize("where", ["pool", "lease"])
@pytest.mark.parametrize("itself", [True, False])
def test_the_next_read_does_not_miss_what_a_batch_of_a_cancelled_task_saved(where: str, itself: bool) -> None:
    batch = ["INSERT 1", "COMMIT"] if itself else ["DELETE 1", "INSERT 1"]
    word = batch[-1].split()[0]
    with _servers({"KNOWN": ["position 7, current", "done"], word: []}, {"dead": True}) as group:

        async def run() -> None:
            url = _url(group.servers["a"].port, "?reads=nearest&staleness=30s")
            async with mnemic.AsyncConnectionPool(url, cancel_grace=0.1) as pool:
                await pool.execute("KNOWN")
                async with pool.connection() as lease:
                    call = asyncio.create_task((lease if where == "lease" else pool).batch(batch))
                    assert await asyncio.to_thread(eventually, lambda: word in _words(group, "a"))
                    call.cancel()
                    with pytest.raises(asyncio.CancelledError):
                        await call
                    async with await pool.query("ROWS") as rows:
                        assert len([row async for row in rows]) == 1
                assert group.received("a")[-1].declared == ((0, None) if itself else (30_000, 7))

        asyncio.run(run())


@both
@pytest.mark.parametrize("ended", [False, True])
def test_the_next_read_does_not_miss_a_statement_sent_beside_the_commit_of_its_transaction(
    kind: str, ended: bool
) -> None:
    """The application's own COMMIT ends the transaction, so what is sent behind it commits by itself, whether that
    COMMIT is `ended` by then or still unanswered. Another statement is unanswered in front of the one that is lost."""
    first = "OTHER" if ended else "COMMIT"
    told = [{"waitMs": 200}, "position 7, current", "done"]
    answers: Json = {"COMMIT": ["done"], "INSERT": ["(close)"], first: told}
    with _batches_on(kind, "lease", answers) as (group, pool, lease), ThreadPoolExecutor(2) as threads:
        transaction = lease.transaction()
        transaction.begin()
        if ended:
            transaction.execute("COMMIT")
        answered = threads.submit(transaction.execute, first)
        assert eventually(lambda: first in _words(group, "a"))
        with pytest.raises(mnemic.MnemicError):
            transaction.execute("INSERT")
        answered.result()
        read = _next_read(group, pool)
        assert read is not None
        assert read[0] == 0


@pytest.mark.parametrize("where", ["pool", "lease"])
@pytest.mark.parametrize("itself", [True, False])
def test_the_next_read_does_not_miss_what_an_interrupted_batch_saved(
    where: str, itself: bool, monkeypatch: pytest.MonkeyPatch
) -> None:
    """Ctrl-C while a blocking batch waits for its answers."""

    answered = mnemic.Connection._batch_answers

    def interrupted(self: mnemic.Connection, run: Any) -> None:
        if len(run.answers) < len(batch):
            answered(self, run)
            return
        assert eventually(lambda: word in _words(group, "a"))
        raise KeyboardInterrupt

    batch = ["INSERT 1", "COMMIT"] if itself else ["DELETE 1", "INSERT 1"]
    word = batch[-1].split()[0]
    with _batches_on("blocking", where, {word: []}, cancel_grace=0.1) as (group, pool, runs):
        monkeypatch.setattr(mnemic.Connection, "_batch_answers", interrupted)
        with pytest.raises(KeyboardInterrupt):
            runs.batch(batch)
        assert _next_read(group, pool) == ((0, None) if itself else (30_000, 7))


# What an answer that is lost is reported as


@both
def test_a_call_whose_time_ends_with_its_pause_fails_with_what_its_last_attempt_met(
    kind: str, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The pause is over just before the time is, and a busy machine takes the call up after both. It opens no
    connection then, since the one it had lies ready."""
    step = Fleet.step

    def late(self: Fleet[Any], ticket: Any, now: float) -> Any:
        if ticket.after is not None and isinstance(ticket.call.answer, Given):
            time.sleep(max(ticket.call.deadline - clock(), 0) / 1000 + 0.01)
            now = clock()
        return step(self, ticket, now)

    monkeypatch.setattr(Fleet, "step", late)
    with (
        _servers({"WORK": ["Transient/BUSY, nothing in doubt"]}) as group,
        pool_of(kind, url=_url(group.servers["a"].port), select_timeout=0.5) as pool,
    ):
        with pytest.raises(mnemic.TransientError):
            pool.execute("WORK")
        assert _words(group, "a") == ["WORK"]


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
def test_a_question_that_finds_no_server_says_so_unless_an_answer_was_lost(kind: str) -> None:
    """Once a question reached a server, only the settling time ends the asking, and what stays is the doubt."""
    reads: Json = {"tells": {"epoch": 7, "flags": ["reads"]}}
    with (
        _servers(**reads) as group,
        pool_of(kind, url=_url(group.servers["a"].port), select_timeout=0.3, settle_timeout=60) as pool,
    ):
        began = time.monotonic()
        with pytest.raises(mnemic.NoServerError):
            pool.transaction_outcome(TRANSACTION, 3)
        assert time.monotonic() - began < 20
    change: Json = {"change": {"a": {"epoch": 7, "flags": ["reads"]}}}
    with (
        _servers({"SHOW": [change, "(close)"]}) as group,
        pool_of(kind, url=_url(group.servers["a"].port), select_timeout=0.3, settle_timeout=2) as pool,
    ):
        with pytest.raises(mnemic.TransactionOutcomeUnknownError) as raised:
            pool.transaction_outcome(TRANSACTION, 3)
        assert raised.value.tx_id == TRANSACTION


@both
@pytest.mark.parametrize("answer", ["(close)", "Transient/BUSY, nothing in doubt"])
def test_a_question_nobody_answers_names_the_transaction_asked_about(kind: str, answer: str) -> None:
    """The time to settle a transaction bounds the questions, and no number of attempts."""
    with (
        _servers({"SHOW": [answer]}) as group,
        pool_of(kind, url=_url(group.servers["a"].port), settle_timeout=0.5) as pool,
    ):
        began = time.monotonic()
        with pytest.raises(mnemic.TransactionOutcomeUnknownError) as raised:
            pool.transaction_outcome(TRANSACTION, 3)
        assert raised.value.tx_id == TRANSACTION
        assert raised.value.error_class is ErrorClass.CANCELLATION
        assert 0.3 < time.monotonic() - began < 20
        assert _words(group, "a").count("SHOW") > 1


@both
@pytest.mark.parametrize(
    "answers", [[], ["Cancellation/CANCELLED"], ["User/INVALID_STATEMENT, nothing in doubt"], ["(close)"]]
)
def test_a_question_whose_time_ends_says_nothing_but_that(kind: str, answers: list[Any]) -> None:
    """An answer that comes after it, that of the cancelled question too, is none to what became of the transaction."""
    late = [{"waitMs": 900}, *answers] if answers else []
    with (
        _servers({"SHOW": late}) as group,
        pool_of(kind, url=_url(group.servers["a"].port), settle_timeout=0.5, cancel_grace=1) as pool,
    ):
        with pytest.raises(mnemic.TransactionOutcomeUnknownError) as raised:
            pool.transaction_outcome(TRANSACTION, 3)
        assert raised.value.tx_id == TRANSACTION
        assert raised.value.error_class is ErrorClass.CANCELLATION


@both
@pytest.mark.parametrize("rows", [0, 1])
def test_a_streamed_write_whose_answer_is_lost_is_in_doubt(kind: str, rows: int) -> None:
    answers = {"RETURNING": ["schema", *["row"] * rows, "(close)"]}
    with _servers(answers) as group, pool_of(kind, url=_url(group.servers["a"].port)) as pool:
        with pytest.raises(mnemic.TransactionOutcomeUnknownError) as raised:
            list(pool.query("RETURNING", reads="writable"))
        assert raised.value.tx_id is not None
        assert _words(group, "a") == ["RETURNING"]


@both
@pytest.mark.parametrize("transaction", [False, True])
def test_a_call_that_finds_no_server_any_more_names_what_its_attempt_failed_with(kind: str, transaction: bool) -> None:
    leaves: Json = {"change": {"a": {"epoch": 8, "flags": ["reads"]}}}
    answers = {"WORK": [leaves, "Transient/BUSY, nothing in doubt"]}
    with (
        _servers(answers) as group,
        pool_of(kind, url=_url(group.servers["a"].port), select_timeout=0.4) as pool,
        pytest.raises(mnemic.NoServerError) as raised,
    ):
        if transaction:
            pool.run_transaction(lambda transaction: transaction.execute("WORK"))
        else:
            pool.execute("WORK")
    assert isinstance(raised.value.__cause__, mnemic.TransientError)
    assert raised.value.__cause__.code == "BUSY"
    assert "Nothing was sent." not in str(raised.value)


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


@both
def test_a_long_statement_keeps_its_connection_where_the_system_says_nothing_of_its_bytes(
    kind: str, monkeypatch: pytest.MonkeyPatch
) -> None:
    """macOS and Windows take megabytes at once and do not tell what of them left, and the event loop on Windows shows
    nothing of a write until it is gone. The statement here leaves for two seconds, four times as long as a Pong may
    take."""
    monkeypatch.setattr(_sockets, "_unconfirmed", lambda sock: 0)
    monkeypatch.setattr(_sockets, "TELLS", False, raising=False)
    handed: list[int] = []
    with (
        ThreadPoolExecutor() as threads,
        _servers(readsBytesPerSecond=1 << 21) as group,
        pool_of(kind, url=_url(group.servers["a"].port)) as pool,
    ):
        pool.execute("WORK")
        sending = threads.submit(pool.execute, "WORK", {"Big": bytes(1 << 22)})
        while not sending.done():
            time.sleep(0.01)
            if kind == "asyncio":
                used = list(pool._target._servers.fleet.used.values())
                handed += [held.connection._wire.get_write_buffer_size() for held in used]
        sending.result()
        assert _words(group, "a") == ["WORK", "WORK"]
        assert group.servers["a"].sessions == 1
        assert max(handed, default=0) <= 1 << 18


@both
def test_a_server_that_takes_no_byte_is_found_out(kind: str) -> None:
    with (
        _servers() as group,
        Relay(group.servers["a"].port) as relay,
        pool_of(kind, url=_url(relay.port)) as pool,
    ):
        pool.execute("WORK")
        relay.stalls = True
        began = time.monotonic()
        with pytest.raises(mnemic.TransactionOutcomeUnknownError):
            pool.execute("WORK", {"Big": bytes(12 << 20)})
        # The system itself gives such a server up after minutes.
        assert time.monotonic() - began < 20


@both
def test_statements_sent_to_a_silent_server_do_not_keep_it_alive(kind: str) -> None:
    with (
        ThreadPoolExecutor(200) as threads,
        _servers({"SILENT": ["(deaf)"], "MORE": []}) as group,
        pool_of(kind, url=_url(group.servers["a"].port)) as pool,
        pool.connection() as lease,
    ):
        began = time.monotonic()
        first = threads.submit(lease.execute, "SILENT")
        while not first.done() and time.monotonic() - began < 20:
            threads.submit(lease.execute, "MORE")
            time.sleep(0.04)
        assert first.done()
        assert isinstance(first.exception(), mnemic.TransactionOutcomeUnknownError)


@both
def test_a_lease_given_back_under_its_commit_leaves_the_outcome_unknown(kind: str) -> None:
    with (
        ThreadPoolExecutor() as threads,
        _servers({"COMMIT": []}) as group,
        pool_of(kind, url=_url(group.servers["a"].port)) as pool,
    ):
        lease = pool.acquire()
        transaction = lease.transaction()
        transaction.begin()
        tx_id = transaction.tx_id
        committing = threads.submit(transaction.commit)
        assert eventually(lambda: "COMMIT" in _words(group, "a"))
        lease.release()
        failure = committing.exception(5)
        assert isinstance(failure, mnemic.TransactionOutcomeUnknownError), failure
        assert failure.tx_id == tx_id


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
