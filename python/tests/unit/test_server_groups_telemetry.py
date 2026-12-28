# SPDX-License-Identifier: Apache-2.0
"""What a pool measures of its servers: the time a call waited for one, the calls that went on at another, another
server that took the writes over, and the calls nobody knows the outcome of."""

from __future__ import annotations

import contextlib
import time
from collections.abc import Iterator
from concurrent.futures import ThreadPoolExecutor
from dataclasses import replace
from typing import Any

import pytest

import mnemic
from mnemic._groups import servers as group_servers
from support.both import KINDS, eventually, pool_of
from support.group_traces import timers_of
from support.kit import load
from support.otel import METRICS, SPANS, points
from support.relay import Relay
from support.scripted_group import TRANSACTION, ScriptedGroup

Json = dict[str, Any]
KIT: Json = load("groups.json")
WAIT, MOVES = "mnemic.client.server.wait_time", "mnemic.client.server.moves"
CHANGES, UNKNOWN = "mnemic.client.server.writable_changes", "mnemic.client.unknown_outcomes"
WRITES: Json = {"epoch": 7, "flags": ["writes", "reads", "staleReads", "outcomes"]}
READS: Json = {"epoch": 7, "flags": ["reads", "staleReads"]}
OF_MNEMIC = {"db.system.name": "mnemic"}

both = pytest.mark.parametrize("kind", KINDS)


@pytest.fixture(autouse=True)
def _short_times(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(group_servers, "TIMERS", timers_of(KIT["times"]))


@contextlib.contextmanager
def _servers(answers: Json | None = None, b: Json | None = None, **a: Any) -> Iterator[ScriptedGroup]:
    first = {"tells": WRITES, "answers": answers or {}, **a}
    with ScriptedGroup({"servers": {"a": first, "b": {"tells": READS, **(b or {})}}}, KIT) as group:
        yield group


def _url(group: ScriptedGroup) -> str:
    return group.addressed("tcp://app:secret@{a},{b}/shop")


def _counted(name: str) -> int:
    """What a counter counted, which names no server, database or pool."""
    found = points(name)
    assert all(dict(point.attributes) == OF_MNEMIC for point in found)
    return sum(point.value for point in found)


def _waits() -> dict[tuple[str, str | None], tuple[int, float]]:
    """How often calls waited for a server and how many seconds in all, by access and error."""
    found = {}
    for point in points(WAIT):
        attributes = dict(point.attributes)
        assert attributes.pop("db.system.name") == "mnemic"
        key = attributes.pop("mnemic.client.access"), attributes.pop("error.type", None)
        assert not attributes
        found[key] = point.count, point.sum
    return found


def _more(before: dict[Any, tuple[int, float]], key: tuple[str, str | None]) -> tuple[int, float]:
    count, seconds = _waits().get(key, (0, 0.0))
    old_count, old_seconds = before.get(key, (0, 0.0))
    return count - old_count, seconds - old_seconds


@both
def test_a_call_measures_how_long_it_waited_for_a_server_that_fits(kind: str) -> None:
    METRICS.collect()
    reads: Json = {"epoch": 7, "flags": ["reads"]}
    with _servers(tells=reads) as group, pool_of(kind, url=_url(group), select_timeout=2) as pool:
        before = _waits()
        with pytest.raises(mnemic.NoServerError) as raised:
            pool.execute("WORK")
        assert raised.value.waited is not None
        count, seconds = _more(before, ("write", "NoServer"))
        assert count == 1
        assert seconds == pytest.approx(raised.value.waited)
        assert _more(before, ("write", None)) == (0, 0)
        pool.execute("WORK", reads="nearest")
        assert _more(before, ("read", None))[0] == 1
        assert _more(before, ("write", "NoServer"))[0] == 1
        group.change({"a": {**WRITES, "epoch": 8}}, watched=True)
        pool.execute("WORK")
        assert _more(before, ("write", None))[0] == 1


@both
def test_the_wait_for_a_server_holds_no_opening(kind: str) -> None:
    METRICS.collect()
    with (
        _servers(tells=None) as group,
        Relay(group.servers["a"].port) as relay,
        pool_of(kind, url=f"tcp://app:secret@127.0.0.1:{relay.port}/shop") as pool,
        ThreadPoolExecutor() as threads,
    ):
        relay.stalls = True
        before, began = _waits(), time.monotonic()
        call = threads.submit(pool.execute, "WORK")
        assert eventually(lambda: relay.accepted == 1)
        time.sleep(0.2)
        opened = time.monotonic()
        relay.stalls = False
        call.result(10)
        count, seconds = _more(before, ("write", None))
        assert count == 1
        assert seconds < opened - began


@both
def test_a_call_that_goes_on_at_another_server_is_one_move(kind: str) -> None:
    METRICS.collect()
    answers = {"WORK": [["Transient/BUSY, nothing in doubt"], ["done"]]}
    readers = {name: {"tells": READS, "answers": answers} for name in "ab"}
    # Whichever is asked first is busy, and the other is not.
    scenario: Json = {"servers": readers, "countsAnswersAcross": ["a", "b"]}
    with ScriptedGroup(scenario, KIT) as group, pool_of(kind, url=_url(group)) as pool:
        pool.execute("ROWS", reads="nearest")
        assert eventually(lambda: [server.state for server in pool.servers] == [mnemic.ServerState.UP] * 2)
        before = _counted(MOVES)
        pool.execute("WORK", reads="nearest")
        assert [[each.word for each in group.received(name)].count("WORK") for name in "ab"] == [1, 1]
        assert _counted(MOVES) == before + 1


@both
def test_a_call_that_goes_on_at_the_same_server_is_no_move(kind: str) -> None:
    METRICS.collect()
    with (
        _servers({"WORK": [["Transient/BUSY, nothing in doubt"], ["done"]]}) as group,
        pool_of(kind, url=_url(group)) as pool,
    ):
        before = _counted(MOVES)
        pool.execute("WORK")
        assert len(group.received("a")) == 2
        assert _counted(MOVES) == before


@both
def test_another_server_that_takes_the_writes_over_is_one_change(kind: str) -> None:
    METRICS.collect()
    before = _counted(CHANGES)
    with _servers() as group, pool_of(kind, url=_url(group)) as pool:
        pool.execute("WORK")
        assert _counted(CHANGES) == before
        # Nobody takes writes for a while, and then the same server does again.
        group.change({"a": {**READS, "epoch": 8}}, watched=True)
        assert eventually(lambda: not any(server.takes_writes for server in pool.servers))
        group.change({"a": {**WRITES, "epoch": 9}}, watched=True)
        pool.execute("WORK")
        assert _counted(CHANGES) == before
        group.change({"a": {**READS, "epoch": 10}, "b": {**WRITES, "epoch": 10}}, watched=True)
        # The scripted server that took writes would still answer a call sent before its report arrived.
        assert eventually(lambda: [server.takes_writes for server in pool.servers] == [False, True])
        pool.execute("WORK")
        assert [each.word for each in group.received("b")] == ["WORK"]
        assert _counted(CHANGES) == before + 1


@both
@pytest.mark.parametrize("what", ["statement", "rows", "later rows", "batch", "function", "transaction"])
def test_a_call_nobody_knows_the_outcome_of_is_counted_once(kind: str, what: str) -> None:
    METRICS.collect()
    answers: Json = {
        "WORK": ["(close)"] if what == "statement" else ["done"],
        "RETURNING": ["schema", *(["row"] if what == "later rows" else []), "(close)"],
        "COMMIT": ["(close)"],
        "SHOW": ["(close)"],
    }
    with _servers(answers) as group, pool_of(kind, url=_url(group), settle_timeout=0.3) as pool:
        before = _counted(UNKNOWN)
        with pytest.raises(mnemic.TransactionOutcomeUnknownError):
            match what:
                case "statement":
                    pool.execute("WORK")
                case "rows" | "later rows":
                    list(pool.query("RETURNING", reads="writable"))
                case "batch":
                    pool.batch(["WORK", "WORK"])
                case "function":
                    pool.run_transaction(lambda transaction: transaction.execute("WORK"))
                case _:
                    with pool.transaction() as transaction:
                        transaction.execute("WORK")
        assert _counted(UNKNOWN) == before + 1


@both
def test_each_attempt_is_one_operation_and_the_failure_they_end_in_none(
    kind: str, monkeypatch: pytest.MonkeyPatch
) -> None:
    # The second pause outlasts the call by far. Were it over just before, the call would end while it gets the next
    # connection, which is a failure of its own.
    pauses = replace(group_servers.Timers(), pause_first_ms=1000, pause_most_ms=60_000)
    monkeypatch.setattr(group_servers, "TIMERS", pauses)
    with (
        _servers({"WORK": ["Transient/BUSY, nothing in doubt"]}) as group,
        pool_of(kind, url=_url(group), select_timeout=2.5) as pool,
    ):
        getattr(pool, "_target", pool)._servers.fleet.rules._random = lambda: 1.0
        pool.execute("ROWS")
        SPANS.clear()
        with pytest.raises(mnemic.TransientError):
            pool.execute("WORK")
        assert [each.word for each in group.received("a")] == ["ROWS", "WORK", "WORK"]
        spans = [span for span in SPANS.get_finished_spans() if span.name == "WORK shop"]
        assert [(span.attributes or {})["error.type"] for span in spans] == ["Transient/BUSY"] * 2


@both
def test_a_settled_commit_and_a_question_are_no_unknown_outcomes(kind: str) -> None:
    METRICS.collect()
    before = _counted(UNKNOWN)
    committed = ["schema of an outcome", "committed", "end of rows"]
    answers = {"COMMIT": ["(close)"], "SHOW": committed}
    with _servers(answers) as group, pool_of(kind, url=_url(group), settle_timeout=1) as pool:
        pool.run_transaction(lambda transaction: transaction.execute("WORK"))
        assert "SHOW" in [each.word for each in group.received("a")]
    with (
        _servers({"SHOW": ["(close)"]}) as group,
        pool_of(kind, url=_url(group), settle_timeout=0.3) as pool,
        pytest.raises(mnemic.TransactionOutcomeUnknownError),
    ):
        # It is no second transaction of unknown outcome, but the one the application asks about.
        pool.transaction_outcome(TRANSACTION, 3)
    assert _counted(UNKNOWN) == before
