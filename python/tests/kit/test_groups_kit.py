# SPDX-License-Identifier: Apache-2.0
"""The kit's `groups.json`: every scenario of several scripted servers, played to both pools. Each says what the
application got and what every server received, which shows that nothing was sent twice."""

from __future__ import annotations

import asyncio
import contextlib
import functools
import threading
import time
from collections.abc import Iterator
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
SCENARIOS = [pytest.param(scenario, id=scenario["name"]) for scenario in KIT["scenarios"]]


@dataclass
class Got:
    """What a call gave the application."""

    error: BaseException | None = None
    rows: int = 0
    runs: int = 0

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
            case mnemic.ServerError(answered=True, error_class=kind, code=code):
                return f"{kind.mql_name}/{code}"
            case ValueError():
                return "refused"
            case mnemic.TransportError() | mnemic.ConnectionClosedError():
                return "connection"
            case error:
                return repr(error)


@pytest.fixture(autouse=True)
def _timers(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(servers, "TIMERS", timers_of(KIT["times"]))


def _options(scenario: Json, group: ScriptedGroup) -> Json:
    return {
        "url": group.addressed(scenario["url"]),
        "own_writes": scenario.get("ownWrites", True),
        "select_timeout": KIT["times"]["selectMs"] / 1000,
        "settle_timeout": KIT["times"]["settleMs"] / 1000,
    }


def _read(step: Json) -> Json:
    """What the call itself asks of a read, as keyword arguments."""
    asked = step.get("read", {})
    read = {name: asked[name] for name in ("reads", "after") if name in asked}
    if "stalenessMs" in asked:
        read["staleness"] = asked["stalenessMs"] / 1000
    return read


@contextlib.contextmanager
def _changing(group: ScriptedGroup, step: Json) -> Iterator[None]:
    """Make the changes of a step, the ones during its call as well."""
    if "change" in step:
        group.change(step["change"])
    during = step.get("during")
    if during is None:
        yield
        return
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
    values = {"outcome": got.outcome, "runs": got.runs, "rows": got.rows, "position": position}
    then = {name: value for name, value in step.get("then", {}).items() if name != "writable"}
    assert {name: values[name] for name in then} == then, got.error


def _compare_received(scenario: Json, group: ScriptedGroup) -> None:
    then = scenario.get("then", {})
    received = then.get("received", {})
    assert {names: [each.word for each in group.received(names)] for names in received} == received
    declared = {
        names: [
            None if each.declared is None else dict(zip(("maxStalenessMs", "minPosition"), each.declared, strict=True))
            for each in group.received(names)
        ]
        for names in then.get("declared", {})
    }
    assert declared == then.get("declared", {})


def _play(pool: mnemic.ConnectionPool, step: Json) -> Got:
    got = Got()
    cancel = mnemic.CancelHandle()
    timer = threading.Timer(step.get("cancelAfterMs", 0) / 1000, cancel.cancel)
    if "cancelAfterMs" in step:
        timer.start()

    def work(transaction: mnemic.Transaction) -> None:
        got.runs += 1
        for statement in step["transaction"]:
            transaction.execute(statement)

    try:
        if "execute" in step:
            pool.execute(step["execute"], cancel=cancel)
        elif "query" in step:
            with pool.query(step["query"], cancel=cancel, **_read(step)) as rows:
                for _ in rows:
                    got.rows += 1
                    if got.rows == 1:
                        time.sleep(step.get("pauseMs", 0) / 1000)
        elif "transaction" in step:
            pool.run_transaction(work)
    except BaseException as error:  # the scenario says what it is
        got.error = error
    timer.cancel()
    return got


async def _play_async(pool: mnemic.AsyncConnectionPool, step: Json) -> Got:
    got = Got()

    async def work(transaction: mnemic.AsyncTransaction) -> None:
        got.runs += 1
        for statement in step["transaction"]:
            await transaction.execute(statement)

    async def play() -> None:
        if "execute" in step:
            await pool.execute(step["execute"])
        elif "query" in step:
            async with await pool.query(step["query"], **_read(step)) as rows:
                async for _ in rows:
                    got.rows += 1
                    if got.rows == 1:
                        await asyncio.sleep(step.get("pauseMs", 0) / 1000)
        elif "transaction" in step:
            await pool.run_transaction(work)

    playing = asyncio.create_task(play())
    if "cancelAfterMs" in step:
        asyncio.get_running_loop().call_later(step["cancelAfterMs"] / 1000, playing.cancel)
    (got.error,) = await asyncio.gather(playing, return_exceptions=True)
    return got


@pytest.mark.parametrize("kind", KINDS)
@pytest.mark.parametrize("scenario", SCENARIOS)
def test_a_scenario_of_several_servers(kind: str, scenario: Json) -> None:
    with ScriptedGroup(scenario, KIT) as group:
        with pool_of(kind, **_options(scenario, group)) as pool:
            for step in scenario["run"]:
                began = time.monotonic()
                with _changing(group, step):
                    if kind == "blocking":
                        got = _play(pool, step)
                    else:
                        got = pool._run(functools.partial(_play_async, pool._target, step))
                    took = time.monotonic() - began
                _compare(step, got, took, pool.position)
                if "writable" in step.get("then", {}):
                    expected = step["then"]["writable"]
                    assert eventually(functools.partial(_writes_go_to, pool, group, expected), 1), pool.servers
            assert not pool.leased_count
        _compare_received(scenario, group)
        assert eventually(lambda: not group.open), group.open
