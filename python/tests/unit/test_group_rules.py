# SPDX-License-Identifier: Apache-2.0
"""The rules a client follows with several servers in random worlds, and by themselves where the kit has no trace."""

from __future__ import annotations

import os
import struct
from dataclasses import replace

import pytest

from mnemic._groups.rules import Check, GroupRules, Route
from mnemic._groups.servers import TIMERS, Ask, Failed, FailureCode, Given, GroupCall, GroupServer, ServerState
from mnemic._url import HostPort
from mnemic.protocol.group import GroupFlags, ListedServer, ServerGroup
from support.group_traces import TracePlayer, address_of, group_of
from support.group_world import World

STEPS = int(os.environ.get("MNEMIC_GROUP_STEPS", "30000"))
SEED = int(os.environ.get("MNEMIC_GROUP_SEED", "1"))


def test_the_client_knows_a_world_that_rests() -> None:
    steps, seed = 0, SEED
    while steps < STEPS:
        try:
            steps += World(seed).run(120)
        except AssertionError as failure:
            pytest.fail(f"seed {seed}: {failure}")
        seed += 1


def _report(
    letter: str | None, number: int = 1, *, start: int = 1, epoch: int = 7, writes: bool = False, listed: str = "ab"
) -> ServerGroup:
    servers = tuple(ListedServer(each, *address_of(each)) for each in listed)
    own = None if letter is None else listed.index(letter)
    flags = GroupFlags.CURRENT_READS if own is not None else GroupFlags(0)
    if writes:
        flags |= GroupFlags.TAKES_WRITES
    instance = struct.pack("<q", start)
    return ServerGroup(
        group_of(1), instance, number, epoch, bytes(16), flags, 0, "", own, own if writes else None, servers
    )


class _Client:
    """The rules with a few given addresses, driven by hand."""

    def __init__(self, given: str = "ab", *, group: int | None = None, drawn: float = 0.5) -> None:
        self.rules = GroupRules(
            [address_of(letter) for letter in given],
            random=lambda: drawn,
            group=None if group is None else group_of(group),
        )
        self.rules.start(0)
        self.checks: dict[str, Route] = {}
        self.took()

    def took(self) -> None:
        for decision in self.rules.take():
            if isinstance(decision, Check):
                self.checks[decision.address.where.host[0]] = decision.route

    def state(self) -> str:
        return self.rules.state

    def server(self, letter: str) -> GroupServer:
        return next(server for server in self.rules.servers if server.id == letter)

    def answers(self, now: float, letter: str, report: ServerGroup | None) -> None:
        self.rules.report(now, self.checks[letter], report)
        self.took()

    def pushes(self, now: float, letter: str, report: ServerGroup) -> None:
        server = self.server(letter)
        self.rules.report(now, Route(server, server.address), report)
        self.took()


def test_a_start_that_named_nobody_is_replaced_by_one_that_names_itself() -> None:
    """The last report of a start that ended may be read late, though the client had only a report that named nobody
    from it: it must not count as newer than the start that runs."""
    client = _Client()
    client.answers(1, "a", _report("a", writes=True, listed="a"))
    client.answers(1, "b", _report(None, start=8, listed="a"))
    first = client.checks["b"]
    client.rules.report(3, Route(first.server, first.address), _report("b", start=9))
    client.pushes(4, "b", _report("b", 2, start=8))
    client.pushes(5, "b", _report("b", 2, start=9, epoch=8))
    report = client.server("b").report
    assert report is not None
    assert (report.instance, report.number) == (struct.pack("<q", 9), 2)


def _declining(reads: str, only: str = "ab") -> tuple[_Client, object]:
    client = _Client(only)
    client.answers(1, "a", _report("a", writes=True))
    client.answers(1, "b", _report("b", start=2))
    ask = Ask("read-only") if reads == "read-only" else Ask()
    call = client.rules.choose(2, ask, (0, 0))
    assert isinstance(call.answer, Given)
    route = Route(call.answer.server, call.answer.address)
    client.rules.declined(3, route, LookupError("no such database"), call)
    return client, call.answer


def test_a_server_that_takes_writes_and_refuses_a_connect_fails_the_call() -> None:
    client, answer = _declining("writable")
    assert isinstance(answer, Failed)
    assert answer.code is FailureCode.CONNECT_REFUSED
    assert client.server("a").state is ServerState.UP


def test_a_server_that_only_reads_and_refuses_a_connect_sends_the_call_on() -> None:
    client, answer = _declining("read-only")
    assert isinstance(answer, Given)
    assert answer.server is client.server("a")
    assert client.server("b").state is ServerState.UP


def test_a_split_ends_when_its_server_answers_at_another_address() -> None:
    """The client reaches every server then, though the address that split the group was never asked again."""
    client = _Client("ax")
    moved = _report("a", writes=True)
    client.answers(1, "a", replace(moved, servers=(moved.servers[0], _at("b", "x"))))
    assert client.server("b").at(client.checks["x"].address) is not None
    newer = replace(moved, number=2, revision=b"\x01" + bytes(15), servers=(moved.servers[0], _at("b", "y")))
    client.pushes(2, "a", newer)
    client.answers(3, "x", None)
    assert client.state() == "Split"
    client.rules.advance(10_003)
    client.took()
    client.answers(10_004, "y", _report("b", start=2))
    assert client.state() == "Following"


def test_a_list_that_gives_an_address_to_a_server_that_answers_ends_the_split() -> None:
    client = _Client("axh", group=1)
    client.answers(1, "x", None)
    client.answers(2, "h", _report("b", start=2))
    assert client.state() == "Split"
    listing = _report("a", writes=True)
    newer = replace(listing, revision=b"\x01" + bytes(15), servers=(listing.servers[0], _at("b", "x")))
    client.answers(3, "a", newer)
    assert client.state() == "Following"
    assert client.server("b").state is ServerState.UP


def test_a_suspect_server_is_checked_at_once() -> None:
    """A server without a place for its watch works on, and when a connection to it ends then, it is checked at once and
    not when its watch was to be opened again."""
    speaks = {"from": "a", "epoch": 7, "flags": ["writes", "reads", "staleReads"]}
    reads = {"from": "b", "epoch": 7, "flags": ["reads", "staleReads"], "writable": "a"}
    busy = {"server": "a", "by": "connectBusy"}
    steps = [
        {"at": 0, "start": True, "then": {"check": ["a", "b"]}},
        {"at": 1, "report": speaks, "then": {"writable": "a"}},
        {"at": 2, "report": reads, "then": {}},
        {"at": 2000, "failed": {"server": "a", "by": "watchEnded"}, "then": {"check": ["a"]}},
        {"at": 2003, "failed": busy, "then": {"states": {"a": "Up"}, "check": []}},
        {"at": 2503, "wait": True, "then": {"check": ["a"]}},
        {"at": 2504, "failed": busy, "then": {"states": {"a": "Up"}, "check": []}},
        {
            "at": 3100,
            "failed": {"server": "a", "by": "ended"},
            "then": {"states": {"a": "Suspect"}, "check": ["a"], "probe": ["a"]},
        },
        {"at": 3101, "failed": {"server": "a", "by": "opening"}, "then": {"states": {"a": "Down"}, "check": []}},
        {"at": 3601, "wait": True, "then": {"check": ["a"]}},
    ]
    TracePlayer({"name": "", "given": ["a", "b"], "servers": ["a", "b"], "steps": steps}, TIMERS).play()


def _asked(call: GroupCall) -> Route | None:
    """Where a call opens its connection now, `None` while it waits."""
    return Route(call.answer.server, call.answer.address) if isinstance(call.answer, Given) else None


def _three_servers() -> tuple[_Client, GroupCall]:
    """`a` takes writes, `b` and `c` only read, and a call that must not write was given `b`."""
    client = _Client("abc", drawn=1.0)
    client.answers(1, "a", _report("a", writes=True, listed="abc"))
    for letter in "bc":
        client.answers(1, letter, _report(letter, start=2, listed="abc"))
    return client, client.rules.choose(2, Ask("read-only"), (0, 0))


def test_a_call_waits_for_the_server_whose_pause_ends_first() -> None:
    client, call = _three_servers()
    asked, now = [], 2.0
    for _ in range(3):
        route = _asked(call)
        assert route is not None
        asked.append(route.server.id)
        client.rules.busy(now, route, OSError("full"), call)
        if _asked(call) is None:
            assert client.rules.due is not None
            now = client.rules.due
            client.rules.advance(now)
    assert asked == ["b", "c", "b"]
    assert client.server("b").state is client.server("c").state is ServerState.UP


def test_a_server_that_only_reads_is_waited_for_before_the_one_that_takes_writes_decides() -> None:
    client, call = _three_servers()
    first = _asked(call)
    assert first is not None
    client.rules.declined(2, first, LookupError("no such database"), call)
    second = _asked(call)
    assert second is not None
    client.rules.busy(2, second, OSError("full"), call)
    assert _asked(call) is None
    client.rules.advance(22)
    third = _asked(call)
    assert third is not None
    assert (first.server.id, second.server.id, third.server.id) == ("b", "c", "c")


def _at(server_id: str, letter: str) -> ListedServer:
    return ListedServer(server_id, *address_of(letter))


def test_events_after_the_close_change_nothing() -> None:
    client = _Client()
    client.answers(1, "a", _report("a", writes=True))
    before = client.rules.facts()
    client.rules.close(2)
    client.rules.take()
    client.answers(3, "b", _report("b", start=2))
    client.rules.advance(100_000)
    call = client.rules.choose(100_001, Ask(), (0, 0))
    assert call.answer == Failed(FailureCode.CLOSED)
    assert client.rules.due is None
    assert [facts.address for facts in client.rules.facts()] == [facts.address for facts in before]


def test_one_address_left_alone_after_a_split_runs_no_timer() -> None:
    rules = GroupRules([HostPort("a.test", 5150)], group=group_of(1), random=lambda: 0.5)
    rules.start(0)
    call = rules.choose(0, Ask(), (0, 0))
    assert isinstance(call.answer, Given)
    rules.report(1, Route(call.answer.server, call.answer.address), None)
    assert rules.state == "Split"
    rules.advance(10_001)
    check = next(decision for decision in rules.take() if isinstance(decision, Check))
    rules.not_opened(10_002, check.route, ConnectionError("dead"))
    assert rules.alone
    assert rules.due is None
