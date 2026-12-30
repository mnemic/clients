# SPDX-License-Identifier: Apache-2.0
"""What a pool and a single connection do with several servers beyond the kit's scenarios: whose fault a call that waits
reports, what counts as a write nobody told the position of, who is told of the servers, and what is left behind."""

from __future__ import annotations

import asyncio
import contextlib
import copy
import gc
import subprocess
import sys
import threading
import time
import uuid
from collections.abc import Callable, Iterator
from concurrent.futures import ThreadPoolExecutor
from dataclasses import replace
from typing import Any

import pytest

import mnemic
from mnemic import _sync_servers
from mnemic._groups import servers as group_servers
from support.both import KINDS, client_threads, eventually, pool_of
from support.harness import change_notification, mql_ok
from support.kit import load
from support.scripted_group import TRANSACTION, ScriptedGroup

Json = dict[str, Any]

KIT: Json = {**load("groups.json"), "times": {"settleMs": 30_000}}
"""The kit's frames, with the timers a pool has by default."""
WRITES: Json = {"epoch": 7, "flags": ["writes", "reads", "staleReads", "outcomes"]}
READS: Json = {"epoch": 7, "flags": ["reads", "staleReads"], "writable": "a"}
NOW_WRITES: Json = {"epoch": 8, "flags": ["writes", "reads", "staleReads", "outcomes"]}
ONLY_READS: Json = {"epoch": 7, "flags": ["reads", "staleReads"]}
COMMITTED = ["schema of an outcome", "committed", "end of rows"]

both = pytest.mark.parametrize("kind", KINDS)


def _group(a: Json | None = None, b: Json | None = None, kit: Json = KIT) -> ScriptedGroup:
    """Two servers, of which `a` takes writes unless it is said otherwise."""
    return ScriptedGroup({"servers": {"a": {"tells": WRITES, **(a or {})}, "b": {"tells": READS, **(b or {})}}}, kit)


def _url(group: ScriptedGroup, more: str = "") -> str:
    return group.addressed("tcp://app:secret@{a}/shop") + more


def _words(group: ScriptedGroup, name: str) -> list[str]:
    return [each.word for each in group.received(name)]


@contextlib.contextmanager
def _after(seconds: float, what: Callable[[], object]) -> Iterator[None]:
    timer = threading.Timer(seconds, what)
    timer.start()
    try:
        yield
    finally:
        timer.join()


def _stale(pool: Any) -> int:
    with pool.query("ROWS", reads="read-only", staleness=5) as rows:
        return sum(1 for _ in rows)


# Own writes


@both
def test_a_commit_the_application_wrote_itself_may_have_written(kind: str) -> None:
    """The client never reads a statement's text, so a `COMMIT` whose answer tells no position leaves the position of
    what it wrote unknown, and nothing before it does."""
    answers = {"WORK": [["position 7, current", "done"], ["done"]]}
    with _group({"answers": answers}) as group, pool_of(kind, url=_url(group)) as pool:
        pool.execute("WORK")
        with pool.connection() as lease:
            lease.execute("BEGIN")
            lease.execute("WORK")
            _stale(pool)
            lease.execute("COMMIT")
        _stale(pool)
        assert [each.declared for each in group.received("b")] == [(5000, 7), (0, None)]


@both
def test_a_transactions_own_statements_lose_no_position_and_its_commit_does(kind: str) -> None:
    answers = {"WORK": [["position 7, current", "done"], ["done"]]}
    with _group({"answers": answers}) as group, pool_of(kind, url=_url(group)) as pool:
        pool.execute("WORK")
        with pool.transaction() as transaction:
            transaction.execute("WORK")
            _stale(pool)
        _stale(pool)
        with pytest.raises(LookupError), pool.transaction():
            raise LookupError
        assert [each.declared for each in group.received("b")] == [(5000, 7), (0, None)]


# What became of a transaction


@both
def test_the_age_an_application_gives_goes_on_while_the_question_waits_for_a_server(kind: str) -> None:
    a = {"tells": ONLY_READS, "answers": {"SHOW": COMMITTED}, "leastAgeMs": 10_200}
    with _group(a, {"tells": ONLY_READS}) as group, pool_of(kind, url=_url(group)) as pool:
        with _after(0.3, lambda: group.change({"a": NOW_WRITES})):
            told = pool.transaction_outcome(TRANSACTION, 10)
        assert told == mnemic.TransactionOutcome("committed", "00000000-0000-4000-8000-000000000001:42:shop")


@both
@pytest.mark.parametrize("age", [None, 86_400])
def test_a_transaction_of_unknown_age_or_past_a_day_is_asked_about_without_one(kind: str, age: float | None) -> None:
    with _group() as group, pool_of(kind, url=_url(group)) as pool:
        # The scripted server answers no question without an age.
        with pytest.raises(mnemic.UserError):
            pool.transaction_outcome(TRANSACTION, age)
        (asked,) = group.received("a")
        assert asked.text.startswith(f"SHOW TRANSACTION OUTCOME '{TRANSACTION}' OPTION(WAIT '")


@both
def test_a_server_that_answers_no_outcomes_is_not_asked(kind: str) -> None:
    with _group({"tells": {"epoch": 7, "flags": ["writes"]}}) as group, pool_of(kind, url=_url(group)) as pool:
        assert pool.transaction_outcome(TRANSACTION, 1) == mnemic.TransactionOutcome("unknown")
        assert not group.received("a or b")


# Whose time is over


@both
def test_a_lease_nobody_can_give_says_which_servers_there_are(kind: str) -> None:
    a = {"tells": {**ONLY_READS, "reason": "MAINTENANCE"}}
    with _group(a, {"tells": ONLY_READS}) as group, pool_of(kind, url=_url(group)) as pool:
        with pytest.raises(mnemic.NoServerError) as raised:
            pool.acquire(0.4)
        error = raised.value
        assert (error.code, error.retryable) == ("NO_WRITABLE_SERVER", True)
        assert 0.39 <= error.waited < 5
        assert f"127.0.0.1:{group.servers['a'].port} reads only (MAINTENANCE)" in str(error)
        assert str(error).endswith("Nothing was sent.")
        assert {server.port for server in error.servers} == {server.port for server in group.servers.values()}
        assert "secret" not in repr(error) + str(error) + repr(vars(error)) + repr(pool.servers)
        copied = copy.copy(error)
        assert (str(copied), copied.code, copied.servers) == (str(error), error.code, error.servers)


@both
def test_a_statements_own_timeout_covers_the_wait_for_a_server(kind: str) -> None:
    with (
        _group({"tells": ONLY_READS}, {"tells": ONLY_READS}) as group,
        pool_of(kind, url=_url(group)) as pool,
    ):
        began = time.monotonic()
        with pytest.raises(mnemic.RequestTimeoutError):
            pool.execute("WORK", timeout=0.3)
        assert time.monotonic() - began < 10
        assert pool.leased_count == pool.waiting == 0
        assert not group.received("a or b")


@both
def test_a_full_pool_is_the_applications_own_limit(kind: str) -> None:
    """Also when the time to choose a server ends first: the server is there, and its places are the pool's."""
    with (
        _group() as group,
        pool_of(kind, url=_url(group), max_size=1, select_timeout=0.4) as pool,
        pool.connection() as lease,
    ):
        lease.execute("WORK")
        for timeout in (0.1, None):
            with pytest.raises(mnemic.PoolExhaustedError):
                pool.acquire(timeout)
        with pytest.raises(mnemic.PoolExhaustedError):
            pool.execute("WORK", timeout=0.1)
        assert pool.waiting == 0
        assert (pool.size, pool.leased_count) == (1, 1)


@both
def test_a_place_in_the_queue_moves_to_the_server_that_takes_over(kind: str) -> None:
    with _group() as group, pool_of(kind, url=_url(group), max_size=1) as pool, pool.connection() as lease:
        lease.execute("WORK")
        with _after(0.2, lambda: group.change({"b": NOW_WRITES})):
            pool.execute("WORK")
        assert (_words(group, "a"), _words(group, "b")) == (["WORK"], ["WORK"])


@both
def test_a_caller_that_gives_up_leaves_nothing_taken(kind: str) -> None:
    """While it waits for a place, for a server, and for a server that never answers its `Connect`."""
    with _group(b={"silent": True}) as group, pool_of(kind, url=_url(group), max_size=1) as pool:
        with pool.connection() as lease:
            lease.execute("WORK")
            cancel = mnemic.CancelHandle()
            with _after(0.1, cancel.cancel), pytest.raises(mnemic.CancellationError):
                pool.execute("WORK", cancel=cancel)
            assert (pool.waiting, pool.size) == (0, 1)
        group.change({"a": ONLY_READS})
        assert eventually(lambda: not any(server.takes_writes for server in pool.servers))
        cancel = mnemic.CancelHandle()
        with _after(0.1, cancel.cancel), pytest.raises(mnemic.CancellationError):
            pool.execute("WORK", cancel=cancel)
        assert pool.waiting == 0
        assert _words(group, "a") == ["WORK"]


# Reads


@both
def test_a_write_sent_as_a_declared_read_is_refused_and_sent_once(kind: str) -> None:
    b = {"answers": {"INSERT": ["User/INVALID_STATEMENT, nothing in doubt"]}}
    with _group(b=b) as group, pool_of(kind, url=_url(group, "?reads=read-only")) as pool:
        with pytest.raises(mnemic.UserError) as raised:
            list(pool.query("INSERT INTO [T] ([Id]) VALUES (1) RETURNING [Id]"))
        assert raised.value.code == "INVALID_STATEMENT"
        assert (_words(group, "a"), _words(group, "b")) == ([], ["INSERT"])


@both
def test_execute_goes_to_the_server_that_takes_writes_unless_its_call_reads(kind: str) -> None:
    with _group() as group, pool_of(kind, url=_url(group), reads="read-only", staleness=5) as pool:
        pool.execute("WORK")
        pool.execute("ROWS", reads="read-only")
        list(pool.query("ROWS", reads="writable"))
        assert [(each.word, each.declared) for each in group.received("a")] == [("WORK", None), ("ROWS", None)]
        assert [(each.word, each.declared) for each in group.received("b")] == [("ROWS", (0, None))]


@both
def test_the_statements_of_a_lease_that_reads_are_declared_so(kind: str) -> None:
    with _group() as group, pool_of(kind, url=_url(group)) as pool:
        with pool.connection(reads="read-only", staleness=5) as lease:
            list(lease.query("ROWS"))
            lease.execute("ROWS")
        assert [each.declared for each in group.received("b")] == [(5000, None), (5000, None)]
        assert not group.received("a")


@pytest.mark.parametrize("after", ["shop", "00000000-0000-4000-8000-000000000001:07:shop"])
@both
def test_a_text_that_is_no_position_is_refused_before_anything_is_sent(kind: str, after: str) -> None:
    with _group() as group, pool_of(kind, url=_url(group)) as pool:
        with pytest.raises(ValueError, match="position"):
            pool.query("ROWS", reads="read-only", staleness=5, after=after)
        assert not group.received("a or b")


# Sent again


@both
def test_a_batch_cut_before_its_commit_is_sent_again_and_one_cut_after_it_is_in_doubt(kind: str) -> None:
    answers = {"INSERT": [["(close)"], ["done"]], "COMMIT": ["(close)"]}
    with _group({"answers": answers}) as group, pool_of(kind, url=_url(group)) as pool:
        with pytest.raises(mnemic.TransactionOutcomeUnknownError) as raised:
            pool.batch(["INSERT 1"])
        assert raised.value.tx_id == TRANSACTION
        assert _words(group, "a") == ["BEGIN", "INSERT", "BEGIN", "INSERT", "COMMIT"]


@both
@pytest.mark.parametrize("fails", ["Transient/BUSY, nothing in doubt", "(close)"])
def test_a_batch_whose_first_statement_failed_is_sent_again(kind: str, fails: str) -> None:
    """The client cancels the statements behind the one that failed, which decides nothing."""
    answers = {"INSERT": [[fails], ["done"]]}
    with _group({"answers": answers}) as group, pool_of(kind, url=_url(group)) as pool:
        assert len(pool.batch(["INSERT 1", "INSERT 2"])) == 2
        words = _words(group, "a")
        assert words[-4:] == ["BEGIN", "INSERT", "INSERT", "COMMIT"]
        assert words.count("BEGIN") == 2


@both
def test_a_batch_an_iterator_gives_is_sent_again_whole(kind: str) -> None:
    answers = {"INSERT": [["done"], ["(close)"], ["done"]]}
    with _group({"answers": answers}) as group, pool_of(kind, url=_url(group)) as pool:
        assert len(pool.batch(f"INSERT {number}" for number in range(2))) == 2
        assert _words(group, "a") == ["BEGIN", "INSERT", "INSERT", "BEGIN", "INSERT", "INSERT", "COMMIT"]


@both
def test_a_batch_that_committed_itself_is_not_sent_again_when_its_server_stops(kind: str) -> None:
    """The notice says that the last statement did not run, and nothing of the ones before it."""
    answers = {"INSERT": [["done"], ["SessionTerminated", "(close)"], ["done"]]}
    with _group({"answers": answers}) as group, pool_of(kind, url=_url(group)) as pool:
        with pytest.raises(mnemic.BatchError, match="after a statement before it had ended the transaction"):
            pool.batch(["INSERT 1", "COMMIT", "INSERT 2"])
        assert _words(group, "a") == ["BEGIN", "INSERT", "COMMIT", "INSERT"]


@both
@pytest.mark.parametrize(
    ("answers", "sent"),
    [
        ([["(close)"]], ["BEGIN", "INSERT", "COMMIT"]),
        ([["done, no transaction"], ["(close)"]], ["BEGIN", "INSERT", "COMMIT", "COMMIT"]),
    ],
)
def test_a_batch_that_committed_itself_names_no_transaction_when_a_commit_of_it_is_in_doubt(
    kind: str, answers: list[list[str]], sent: list[str]
) -> None:
    """The server would say `committed` of the only one it had, which is not the whole batch."""
    with (
        _group({"answers": {"COMMIT": answers}}) as group,
        pool_of(kind, url=_url(group)) as pool,
    ):
        with pytest.raises(mnemic.ConnectionLostError, match="may apply it twice"):
            pool.batch(["INSERT 1", "COMMIT"])
        assert _words(group, "a") == sent
        assert "BEGIN" not in _words(group, "b")


@both
@pytest.mark.parametrize("itself", [False, True])
def test_a_batch_whose_connection_ended_before_the_last_commit_was_written(
    kind: str, itself: bool, monkeypatch: pytest.MonkeyPatch
) -> None:
    """That `COMMIT` has no answer, since it was never sent, which says nothing of what was sent before it."""
    first = [True]

    def answered(self: mnemic.Connection, answers: Any) -> Any:
        outcomes = blocking(self, answers)
        if first.pop() if first else False:
            with contextlib.suppress(mnemic.MnemicError):
                self.ping()
        return outcomes

    async def answered_async(self: mnemic.AsyncConnection, answers: Any) -> Any:
        outcomes = await asynchronous(self, answers)
        if first.pop() if first else False:
            with contextlib.suppress(mnemic.MnemicError):
                await self.ping()
        return outcomes

    blocking, asynchronous = mnemic.Connection._batch_answers, mnemic.AsyncConnection._batch_answers
    monkeypatch.setattr(mnemic.Connection, "_batch_answers", answered)
    monkeypatch.setattr(mnemic.AsyncConnection, "_batch_answers", answered_async)
    batch = ["INSERT 1", "COMMIT", "INSERT 2"] if itself else ["INSERT 1", "INSERT 2"]
    answers = {"INSERT": [["done"], ["done", "(close)"], ["done"]]}
    with _group({"answers": answers}) as group, pool_of(kind, url=_url(group)) as pool:
        if itself:
            with pytest.raises(mnemic.MnemicError):
                pool.batch(batch)
            assert _words(group, "a") == ["BEGIN", "INSERT", "COMMIT", "INSERT"]
        else:
            assert len(pool.batch(batch)) == 2
            assert _words(group, "a") == ["BEGIN", "INSERT", "INSERT", "BEGIN", "INSERT", "INSERT", "COMMIT"]


@both
@pytest.mark.parametrize("batch", [["INSERT 1", "INSERT 2"], ["INSERT 1", "COMMIT", "BEGIN TRANSACTION", "INSERT 2"]])
@pytest.mark.parametrize("ends", ["(close)", "Transient/BUSY, nothing in doubt"])
def test_a_pool_of_one_server_never_sends_a_batch_again(kind: str, ends: str, batch: list[str]) -> None:
    answers = {"INSERT": [["done"], [ends], ["done"]]}
    with (
        _group({"tells": None, "answers": answers}) as group,
        pool_of(kind, url=_url(group, "{a}")) as pool,
    ):
        with pytest.raises(mnemic.BatchError):
            pool.batch(batch)
        assert _words(group, "a").count("INSERT") == 2


@both
def test_a_batch_on_a_lease_is_never_sent_again(kind: str) -> None:
    answers = {"INSERT": [["(close)"], ["done"]]}
    with _group({"answers": answers}) as group, pool_of(kind, url=_url(group)) as pool:
        with pool.connection() as lease, pytest.raises(mnemic.BatchError):
            lease.batch(["INSERT 1"])
        assert _words(group, "a") == ["BEGIN", "INSERT"]


@both
def test_what_runs_on_a_lease_is_never_sent_again(kind: str) -> None:
    with _group({"answers": {"WORK": ["(close)"]}}) as group, pool_of(kind, url=_url(group)) as pool:
        with pool.connection() as lease, pytest.raises(mnemic.TransactionOutcomeUnknownError):
            lease.execute("WORK")
        assert _words(group, "a") == ["WORK"]


@both
def test_every_statement_of_a_followed_group_asks_what_its_failure_left(kind: str) -> None:
    with _group() as group, pool_of(kind, url=_url(group)) as pool:
        pool.execute("WORK")
        list(pool.query("ROWS", reads="read-only"))
        assert [(each.asks_for_outcome, each.names_transaction) for each in group.received("a or b")] == [
            (True, True),
            (True, False),
        ]


SUBSCRIBED = {
    **KIT,
    "frames": {
        **KIT["frames"],
        "subscribed": mql_ok(0, subscription_id="s1", subscription_kind=1).hex(),
        "told": change_notification("s1").hex(),
    },
}


@both
def test_a_subscription_stays_on_its_server_and_ends_with_it(kind: str) -> None:
    answers = {"SUBSCRIBE": ["subscribed", "told", {"change": {"b": NOW_WRITES}}, {"waitMs": 100}, "(close)"]}
    with _group({"answers": answers}, kit=SUBSCRIBED) as group, pool_of(kind, url=_url(group)) as pool:
        subscription = pool.subscribe("SUBSCRIBE TO [T]")
        got = []
        with pytest.raises(mnemic.TransportError):
            got.extend(subscription)
        assert not got or len(got) == 1
        pool.execute("WORK")
        assert (_words(group, "a"), _words(group, "b")) == (["SUBSCRIBE"], ["WORK"])


# Servers that leave


@both
def test_a_report_on_a_lease_of_a_server_that_left_the_list_is_ignored(kind: str) -> None:
    with _group() as group, pool_of(kind, url=_url(group)) as pool:
        with pool.connection(reads="read-only") as lease:
            lease.execute("ROWS")
            group.change({"a": {**WRITES, "servers": ["a"], "revision": 2}})
            assert eventually(lambda: len(pool.servers) == 1)
            group.change({"b": {"epoch": 9, "flags": ["writes"], "revision": 3}})
            # The lease goes on, and its connection reads the report before the answer.
            lease.execute("ROWS")
            (known,) = pool.servers
            assert (known.port, known.takes_writes) == (group.servers["a"].port, True)
        assert eventually(lambda: "b" not in group.open)
        pool.execute("WORK")
        assert _words(group, "a") == ["WORK"]


# Silence


@both
def test_a_pause_of_the_process_is_no_silence(kind: str, monkeypatch: pytest.MonkeyPatch) -> None:
    """A process that stood still finds the time of its Pings over before it read the Pongs that wait."""
    real, stood = time.monotonic, [0.0]
    monkeypatch.setattr(time, "monotonic", lambda: real() + stood[0])
    monkeypatch.setattr(group_servers, "TIMERS", replace(group_servers.TIMERS, heartbeat_ms=100, pong_ms=2_000))
    states: list[mnemic.ServerState] = []

    def seen(servers: tuple[mnemic.ServerInfo, ...]) -> None:
        states.extend(server.state for server in servers)

    with (
        ThreadPoolExecutor() as threads,
        _group() as group,
        pool_of(kind, url=_url(group), on_servers_changed=seen) as pool,
    ):
        list(pool.query("ROWS", reads="read-only"))
        pool.execute("WORK")
        a = group.servers["a"]
        assert eventually(lambda: group.open == {"a": 2, "b": 2}), group.open
        states.clear()
        a.answers.clear()
        in_use = threads.submit(pool.execute, "WORK")
        assert eventually(lambda: a.waiting.count(0xA0) == 1 and len(a.waiting) == 2), a.waiting
        time.sleep(0.4)  # the Ping behind the statement is on its way by now
        stood[0] += 10
        # Any call looks at the timers.
        list(pool.query("ROWS", reads="read-only"))
        time.sleep(0.2)
        a.answers.set()
        in_use.result(10)
        pool.execute("WORK")
        assert a.accepted == 2
        assert set(states) <= {mnemic.ServerState.UP}


# Who is told


@both
def test_the_handler_is_told_of_the_servers_one_call_at_a_time(kind: str) -> None:
    views: list[tuple[mnemic.ServerInfo, ...]] = []
    inside: list[int] = [0]

    def handler(servers: tuple[mnemic.ServerInfo, ...]) -> None:
        inside[0] += 1
        views.append(servers)
        assert inside[0] == 1
        time.sleep(0.02)
        inside[0] -= 1
        raise LookupError("what the application raises is its own")

    def writer() -> int | None:
        return next((server.port for server in views[-1] if server.takes_writes), None) if views else None

    with _group() as group, pool_of(kind, url=_url(group), on_servers_changed=handler) as pool:
        pool.execute("WORK")
        assert eventually(lambda: writer() == group.servers["a"].port)
        group.change({"a": {"epoch": 7, "flags": []}})
        group.change({"b": NOW_WRITES})
        assert eventually(lambda: writer() == group.servers["b"].port)
        state = {server.port: server.state for server in views[-1]}
        assert state == {server.port: mnemic.ServerState.UP for server in group.servers.values()}


# One connection


@pytest.mark.parametrize("kind", KINDS)
def test_a_single_connection_chooses_its_server_and_stays_there(kind: str) -> None:
    a = {"tells": {**ONLY_READS, "epoch": 8}}
    b = {"tells": NOW_WRITES, "answers": {"WORK": [["done"], ["(close)"]]}}
    with _group(a, b) as group:
        url = group.addressed("tcp://app:secret@{a},{b}/shop")

        def use() -> None:
            with mnemic.connect(url) as db:
                db.execute("WORK")
                assert eventually(lambda: group.open == {"b": 1}), group.open
                with pytest.raises(mnemic.ConnectionLostError):
                    db.execute("WORK")
            with mnemic.connect(url, reads="read-only", staleness=5) as db:
                list(db.query("ROWS"))

        async def use_async() -> None:
            async with await mnemic.AsyncConnection.connect(url) as db:
                await db.execute("WORK")
                assert eventually(lambda: group.open == {"b": 1}), group.open
                with pytest.raises(mnemic.ConnectionLostError):
                    await db.execute("WORK")
            async with await mnemic.AsyncConnection.connect(url, reads="read-only", staleness=5) as db:
                async for _ in await db.query("ROWS"):
                    pass

        if kind == "blocking":
            use()
        else:
            asyncio.run(use_async())
        assert _words(group, "b") == ["WORK", "WORK"]
        assert [each.declared for each in group.received("a")] == [(5000, None)]
        assert eventually(lambda: not group.open)
        assert eventually(lambda: not client_threads()), client_threads()


# Stopped in the middle


def _stops_at_its_commit(group: ScriptedGroup, pool: Any, error: type[BaseException]) -> None:
    """Run a transaction whose `COMMIT` never gets an answer, and have what waits for that answer raise an error."""

    def work(transaction: Any) -> None:
        transaction.execute("WORK")

    connection = mnemic.Connection
    wait = connection._wait

    def stopped(self: mnemic.Connection, answer: Any, deadline: float | None = None) -> Any:
        if answer.commits == TRANSACTION:
            raise error
        return wait(self, answer, deadline)

    with pytest.MonkeyPatch.context() as patch:
        patch.setattr(connection, "_wait", stopped)
        pool.run_transaction(work)


@pytest.mark.parametrize("error", [KeyboardInterrupt, SystemExit])
def test_an_interrupted_commit_is_in_doubt(error: type[BaseException]) -> None:
    with _group({"answers": {"COMMIT": []}}) as group, pool_of("blocking", url=_url(group)) as pool:
        began = time.monotonic()
        with pytest.raises(mnemic.TransactionOutcomeUnknownError) as raised:
            _stops_at_its_commit(group, pool, error)
        assert time.monotonic() - began < 20
        assert raised.value.tx_id == TRANSACTION
        assert isinstance(raised.value.__cause__, error)
        assert eventually(lambda: _words(group, "a") == ["BEGIN", "WORK", "COMMIT"]), _words(group, "a")
        _stale(pool)
        assert [each.declared for each in group.received("b")] == [(0, None)]


@pytest.mark.parametrize("after", [0.2, 1.0])
def test_a_cancelled_task_leaves_a_commit_in_doubt(after: float) -> None:
    """Cancelled while it waits for the answer of the `COMMIT`, and while it asks what became of it."""
    a = {"answers": {"COMMIT": [{"waitMs": 600}, {"push": ONLY_READS}, "(close)"]}}

    async def run(url: str) -> None:
        async with mnemic.AsyncConnectionPool(url) as pool:

            async def work(transaction: mnemic.AsyncTransaction) -> None:
                await transaction.execute("WORK")

            running = asyncio.create_task(pool.run_transaction(work))
            await asyncio.sleep(after)
            running.cancel()
            with pytest.raises(mnemic.TransactionOutcomeUnknownError) as raised:
                await asyncio.wait_for(running, 3)
            assert raised.value.tx_id == TRANSACTION
            assert pool.leased_count == pool.waiting == 0

    with _group(a) as group:
        asyncio.run(run(_url(group)))
        assert _words(group, "a") == ["BEGIN", "WORK", "COMMIT"]


@pytest.mark.parametrize("waits_for", ["a place", "a server", "a Connect", "an answer"])
def test_a_cancelled_task_leaves_nothing_taken(waits_for: str) -> None:
    script: dict[str, Json] = {
        "a place": {},
        "a server": {"tells": ONLY_READS},
        "a Connect": {"silent": True},
        "an answer": {"answers": {"WORK": [{"waitMs": 1500}, "done"]}},
    }

    async def run(url: str) -> None:
        async with mnemic.AsyncConnectionPool(url, max_size=1, cancel_grace=0.1) as pool:
            async with contextlib.AsyncExitStack() as held:
                if waits_for == "a place":
                    await held.enter_async_context(pool.connection())
                running = asyncio.create_task(pool.execute("WORK"))
                await asyncio.sleep(0.3)
                running.cancel()
                with pytest.raises(asyncio.CancelledError):
                    await running
                assert pool.waiting == 0
            assert pool.leased_count == 0
            assert pool.size == pool.idle_count
        left = [task for task in asyncio.all_tasks() if task is not asyncio.current_task()]
        for _ in range(100):
            if all(task.done() for task in left):
                break
            await asyncio.sleep(0.01)
        assert all(task.done() for task in left), left

    with _group(script[waits_for]) as group:
        asyncio.run(run(_url(group)))
        assert eventually(lambda: not group.open)


# Nothing left behind


def test_a_pool_nobody_holds_ends_its_watches(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(_sync_servers, "LOOKS_EVERY", 0.05)
    with _group() as group:
        pool = mnemic.ConnectionPool(_url(group))
        pool.execute("WORK")
        assert eventually(lambda: group.open == {"a": 2, "b": 1}), group.open
        del pool
        gc.collect()
        assert eventually(lambda: not group.open), group.open
        assert eventually(lambda: not client_threads()), client_threads()


def test_an_asyncio_pool_nobody_holds_ends_its_watches() -> None:
    async def run(group: ScriptedGroup) -> None:
        pool = mnemic.AsyncConnectionPool(_url(group))
        await pool.execute("WORK")
        for _ in range(500):
            if group.open == {"a": 2, "b": 1}:
                break
            await asyncio.sleep(0.01)
        assert group.open == {"a": 2, "b": 1}
        del pool
        gc.collect()
        for _ in range(500):
            if not group.open:
                break
            await asyncio.sleep(0.01)
        assert not group.open, group.open
        assert len(asyncio.all_tasks()) == 1, asyncio.all_tasks()

    with _group() as group:
        asyncio.run(run(group))


@both
def test_a_pool_left_open_keeps_no_interpreter_alive(kind: str) -> None:
    blocking = "pool = mnemic.ConnectionPool({url!r}); pool.execute('WORK')"
    asynchronous = (
        "import asyncio\n"
        "async def run():\n"
        "    pool = mnemic.AsyncConnectionPool({url!r})\n"
        "    await pool.execute('WORK')\n"
        "asyncio.run(run())"
    )
    program = "import mnemic\n" + (blocking if kind == "blocking" else asynchronous)
    # A loop that ends with a connection open warns of it, as asyncio does of every transport.
    warnings = "error" if kind == "blocking" else "ignore::ResourceWarning"
    with _group() as group:
        ended = subprocess.run(
            [sys.executable, "-W", warnings, "-c", program.format(url=_url(group))],
            capture_output=True,
            text=True,
            timeout=30,
            check=False,
        )
        assert (ended.returncode, ended.stderr) == (0, "")
        assert _words(group, "a") == ["WORK"]


@both
def test_a_closed_pool_refuses_and_ends_what_waits(kind: str) -> None:
    with _group({"tells": ONLY_READS}, {"tells": ONLY_READS}) as group, pool_of(kind, url=_url(group)) as pool:
        with _after(0.2, pool.close), pytest.raises(mnemic.InterfaceError, match="closed"):
            pool.execute("WORK")
        with pytest.raises(mnemic.InterfaceError, match="closed"):
            pool.query("ROWS", reads="read-only")
        assert eventually(lambda: not group.open)


def test_the_id_of_a_group_is_no_empty_guid() -> None:
    with pytest.raises(ValueError, match="not all zero"):
        mnemic.ConnectionPool("tcp://app@h/shop", group=uuid.UUID(int=0))
