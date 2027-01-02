# SPDX-License-Identifier: Apache-2.0
"""The kit's `groups.json`: every scenario of several scripted servers, played to both pools. Each says what the
application got and what every server received, which shows that nothing was sent twice."""

from __future__ import annotations

import asyncio
import contextlib
import ctypes
import functools
import threading
import time
import uuid
from collections.abc import Iterator
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from typing import Any

import pytest

import mnemic
from mnemic._groups import servers
from support.both import KINDS, eventually, pool_of
from support.group_traces import timers_of
from support.kit import load
from support.scripted_group import ScriptedGroup

Json = dict[str, Any]

KIT = load("groups.json")
OFFERS_NONE = pytest.mark.skip(
    reason="The client offers no function on a connection without a transaction, the only one that would run again."
)
SCENARIOS = [
    pytest.param(
        scenario,
        id=scenario["name"],
        marks=OFFERS_NONE if any("function" in step and step["then"]["runs"] > 1 for step in scenario["run"]) else (),
    )
    for scenario in KIT["scenarios"]
]


@dataclass
class Got:
    """What a call gave the application."""

    error: BaseException | None = None
    rows: int = 0
    runs: int = 0
    answer: str | None = None
    """What a server said became of a transaction."""

    @property
    def outcome(self) -> str:
        match self.error:
            case None:
                return "success"
            case mnemic.TransactionOutcomeUnknownError():
                return "unknown"
            case mnemic.NoServerError(code=code):
                return code
            case mnemic.CancellationError() | asyncio.CancelledError():
                return "cancelled"
            case (
                mnemic.ServerError(answered=True, error_class=kind, code=code)
                | mnemic.RollbackFailedError(error_class=mnemic.ErrorClass() as kind, code=code)
            ):
                return f"{kind.mql_name}/{code}"
            case ValueError():
                return "refused"
            case mnemic.TransportError() | mnemic.ConnectionClosedError():
                return "connection"
            case error:
                return repr(error)


def _options(scenario: Json, group: ScriptedGroup, times: Json) -> Json:
    return {
        "url": group.addressed(scenario["url"]),
        "own_writes": scenario.get("ownWrites", True),
        **_waits(times),
    }


def _waits(times: Json) -> Json:
    return {"select_timeout": times["selectMs"] / 1000, "settle_timeout": times["settleMs"] / 1000}


def _read(step: Json) -> Json:
    """What the call itself asks of a read, as keyword arguments."""
    asked = step.get("read", {})
    read = {name: asked[name] for name in ("reads", "after") if name in asked}
    if "stalenessMs" in asked:
        read["staleness"] = asked["stalenessMs"] / 1000
    return read


def _stand_still(milliseconds: int) -> None:
    """Hold the whole process, every thread and loop of it: a C function called so keeps the interpreter's lock."""
    ctypes.PyDLL(None).usleep(milliseconds * 1000)


@contextlib.contextmanager
def _changing(group: ScriptedGroup, step: Json) -> Iterator[None]:
    """Make the changes of a step, the ones during its call as well."""
    if "change" in step:
        group.change(step["change"])
    for name, to in step.get("leads", {}).items():
        group.lead(name, to)
    during = step.get("during")
    if during is None:
        yield
        return
    if "standStillMs" in during:
        timer = threading.Timer(during["afterMs"] / 1000, _stand_still, (during["standStillMs"],))
    else:
        timer = threading.Timer(during["afterMs"] / 1000, group.change, (during["change"],))
    timer.start()
    try:
        yield
    finally:
        timer.join()


def _writable(known: tuple[mnemic.ServerInfo, ...], group: ScriptedGroup) -> str | None:
    ports = {server.port: name for name, server in group.servers.items()}
    return next((ports[server.port] for server in known if server.takes_writes), None)


def _writes_go_to(pool: Any, group: ScriptedGroup, name: str | None) -> bool:
    return _writable(pool.servers, group) == name


def _compare(step: Json, got: Got, took: float, position: str | None) -> None:
    if "withinMs" in step:
        assert took * 1000 <= step["withinMs"], got.error
    if "atLeastMs" in step:
        assert took * 1000 >= step["atLeastMs"], got.error
    values = {"outcome": got.outcome, "runs": got.runs, "rows": got.rows, "answer": got.answer}
    values["position"] = position
    then = {name: value for name, value in step.get("then", {}).items() if name != "writable"}
    if then.get("outcome") == "failed":
        # Any error.
        assert got.error is not None
        del then["outcome"]
    assert {name: values[name] for name in then} == then, got.error


def _compare_received(scenario: Json, group: ScriptedGroup) -> None:
    then = scenario.get("then", {})
    received = then.get("received", {})
    assert {names: [each.word for each in group.received(names)] for names in received} == received
    for names, most in then.get("atMost", {}).items():
        assert len(group.received(names)) <= most, names
    declared = {
        names: [
            None if each.declared is None else dict(zip(("maxStalenessMs", "minPosition"), each.declared, strict=True))
            for each in group.received(names)
        ]
        for names in then.get("declared", {})
    }
    assert declared == then.get("declared", {})


def _big(step: Json) -> Json | None:
    return {"Big": bytes(step["parameterBytes"])} if "parameterBytes" in step else None


def _play(pool: mnemic.ConnectionPool, step: Json, group: ScriptedGroup, asked: uuid.UUID | None) -> Got:
    got = Got()
    cancel = mnemic.CancelHandle()
    timer = threading.Timer(step.get("cancelAfterMs", 0) / 1000, cancel.cancel)
    if "cancelAfterMs" in step:
        timer.start()

    def work(transaction: mnemic.Transaction) -> None:
        got.runs += 1
        for statement in step["transaction"]:
            # A blocking function is given up through the handle its statements take.
            transaction.execute(statement, cancel=cancel)

    try:
        if "execute" in step:
            pool.execute(step["execute"], _big(step), cancel=cancel)
        elif "query" in step:
            with pool.query(step["query"], cancel=cancel, **_read(step)) as rows:
                for _ in rows:
                    got.rows += 1
                    if got.rows == 1:
                        time.sleep(step.get("pauseMs", 0) / 1000)
                    if got.rows == step.get("leaveAfterRows"):
                        break
        elif "batch" in step:
            pool.batch(step["batch"], cancel=cancel)
        elif "transaction" in step:
            pool.run_transaction(work)
        elif "transactionOutcome" in step:
            assert asked is not None
            got.answer = pool.transaction_outcome(asked, step["transactionOutcome"]["ageMs"] / 1000).outcome
        elif "lease" in step or "function" in step:
            got.runs += 1
            with pool.connection() as lease:
                for statement in step.get("lease") or step["function"]:
                    if isinstance(statement, str):
                        lease.execute(statement)
                        continue
                    with mnemic.ConnectionPool(group.addressed(statement["url"]), **_waits(KIT["times"])) as other:
                        other.execute(statement["execute"])
    except BaseException as error:  # the scenario says what it is
        got.error = error
    timer.cancel()
    return got


async def _play_async(
    pool: mnemic.AsyncConnectionPool, step: Json, group: ScriptedGroup, asked: uuid.UUID | None
) -> Got:
    got = Got()

    async def work(transaction: mnemic.AsyncTransaction) -> None:
        got.runs += 1
        for statement in step["transaction"]:
            await transaction.execute(statement)

    async def play() -> None:
        if "execute" in step:
            await pool.execute(step["execute"], _big(step))
        elif "query" in step:
            async with await pool.query(step["query"], **_read(step)) as rows:
                async for _ in rows:
                    got.rows += 1
                    if got.rows == 1:
                        await asyncio.sleep(step.get("pauseMs", 0) / 1000)
                    if got.rows == step.get("leaveAfterRows"):
                        break
        elif "batch" in step:
            await pool.batch(step["batch"])
        elif "transaction" in step:
            await pool.run_transaction(work)
        elif "transactionOutcome" in step:
            assert asked is not None
            got.answer = (await pool.transaction_outcome(asked, step["transactionOutcome"]["ageMs"] / 1000)).outcome
        elif "lease" in step or "function" in step:
            got.runs += 1
            async with pool.connection() as lease:
                for statement in step.get("lease") or step["function"]:
                    if isinstance(statement, str):
                        await lease.execute(statement)
                        continue
                    url = group.addressed(statement["url"])
                    async with mnemic.AsyncConnectionPool(url, **_waits(KIT["times"])) as other:
                        await other.execute(statement["execute"])

    playing = asyncio.create_task(play())
    if "cancelAfterMs" in step:
        asyncio.get_running_loop().call_later(step["cancelAfterMs"] / 1000, playing.cancel)
    (got.error,) = await asyncio.gather(playing, return_exceptions=True)
    return got


@pytest.mark.parametrize("kind", KINDS)
@pytest.mark.parametrize("scenario", SCENARIOS)
def test_a_scenario_of_several_servers(kind: str, scenario: Json, monkeypatch: pytest.MonkeyPatch) -> None:
    times = KIT["times"] | scenario.get("times", {})
    monkeypatch.setattr(servers, "TIMERS", timers_of(times))
    with ScriptedGroup(scenario, KIT) as group:
        with pool_of(kind, **_options(scenario, group, times)) as pool:
            asked: uuid.UUID | None = None

            def run(step: Json) -> Got:
                began = time.monotonic()
                with _changing(group, step):
                    if kind == "blocking":
                        got = _play(pool, step, group, asked)
                    else:
                        got = pool._run(functools.partial(_play_async, pool._target, step, group, asked))
                    took = time.monotonic() - began
                _compare(step, got, took, pool.position)
                return got

            for step in scenario["run"]:
                with ThreadPoolExecutor() as threads:
                    calls = [threads.submit(run, each) for each in step.get("together", [step])]
                gave = [call.result() for call in calls]
                failure = gave[0].error
                asked = failure.tx_id if isinstance(failure, mnemic.TransactionOutcomeUnknownError) else None
                if "writable" in step.get("then", {}):
                    expected = step["then"]["writable"]
                    assert eventually(functools.partial(_writes_go_to, pool, group, expected), 1), pool.servers
            assert not pool.leased_count
        _compare_received(scenario, group)
        assert eventually(lambda: not group.open), group.open
