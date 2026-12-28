# SPDX-License-Identifier: Apache-2.0
"""A small world of servers that start, stop, move, take over and are set up again, and a client among them that keeps
connections and acts on what the rules decide. Every step is drawn from a seed, and after each the client is held to
what must be so whatever happened; when the world rests for a while, the client must know it as it is."""

from __future__ import annotations

import heapq
import itertools
import random
import uuid
from collections.abc import Callable
from dataclasses import dataclass, field

from mnemic._groups.repeats import Next
from mnemic._groups.rules import Answered, Check, Forget, GroupRules, ProbeShort, Route, SendPing
from mnemic._groups.servers import TIMERS, Ask, Failed, FailureCode, Given, GroupCall, GroupServer, ServerState
from mnemic._url import HostPort, Reads
from mnemic.protocol.group import GroupFlags, ListedServer, ServerGroup, address_key

OURS, THEIRS = uuid.UUID(int=1), uuid.UUID(int=2)
READING = GroupFlags.CURRENT_READS | GroupFlags.STALE_READS | GroupFlags.TRANSACTION_OUTCOMES


@dataclass(eq=False)
class Real:
    """One server as it is."""

    id: str
    group: uuid.UUID = OURS
    up: bool = True
    refuses: bool = False
    full: bool = False
    """Whether it refuses every `Connect` for now."""
    lacks: bool = False
    """Whether it does not have the database yet, and so refuses the `Connect` of a call for good."""
    named: bool = True
    """Whether it finds itself in its list; one that started a moment ago may not."""
    instance: int = 0
    number: int = 0
    epoch: int = 1
    claims: bool = False
    writable: str | None = None
    revision: int = 1
    servers: tuple[tuple[str, str], ...] = ()
    report: ServerGroup | None = None

    def tell(self) -> ServerGroup:
        """Its next report."""
        self.number += 1
        listed = tuple(ListedServer(each, host, 5150) for each, host in self.servers)
        places: dict[str | None, int] = {server.id: place for place, server in enumerate(listed)}
        own = places.get(self.id) if self.named else None
        claims = self.claims and own is not None
        writable = own if claims else places.get(self.writable)
        flags = GroupFlags(0) if own is None else READING | (GroupFlags.TAKES_WRITES if claims else GroupFlags(0))
        self.report = ServerGroup(
            self.group,
            self.instance.to_bytes(8, "big"),
            self.number,
            self.epoch,
            self.revision.to_bytes(16, "big"),
            flags,
            0,
            "",
            own,
            None if writable == own and not claims else writable,
            listed,
        )
        return self.report


@dataclass(eq=False)
class Wire:
    """One open connection of the client."""

    real: Real
    instance: int
    route: Route
    server: GroupServer
    watch: bool
    open: bool = True


@dataclass(eq=False)
class Caller:
    call: GroupCall
    began: float
    opening: int = 0
    failed_on: set[GroupServer] = field(default_factory=set)
    """The servers its attempts before failed on."""
    held_back: float = float("-inf")
    """Until when none of them may be asked."""
    row_until: float | None = None
    """When the time is over that its attempts in a row have, whose server changed."""


@dataclass
class World:
    seed: int
    steps: int = 0
    now: float = 0.0
    draw: random.Random = field(init=False)

    def __post_init__(self) -> None:
        draw = self.draw = random.Random(self.seed)
        self.order = itertools.count(1)
        self.starts = itertools.count(1)
        self.events: list[tuple[float, int, Callable[[], None]]] = []
        self.epoch = self.revision = 1
        self.servers = [Real(letter, instance=next(self.starts)) for letter in "abcd"[: draw.randint(1, 4)]]
        self.stranger = Real("z", THEIRS, instance=next(self.starts), servers=(("z", "z"),))
        self.stranger.tell()
        self.hosts = {server.id: server for server in self.servers}
        """Who answers at each host: the server of that letter, and at `g` and `h` whoever a forwarded port leads to."""
        for forwarded in "gh":
            self.hosts[forwarded] = draw.choice(self.servers)
        self.list = tuple((server.id, server.id) for server in self.servers)
        self.writer: Real | None = None
        self.take_over(draw.choice(self.servers), at_once=True)
        hosts = draw.sample(sorted(self.hosts), draw.randint(1, min(3, len(self.hosts))))
        self.given = hosts
        self.rules = GroupRules(
            [HostPort(host, 5150) for host in hosts], random=draw.random, group=draw.choice([None, OURS])
        )
        self.wires: list[Wire] = []
        self.calls: list[Caller] = []
        self.began: dict[GroupServer, float] = {}
        self.forgotten: set[GroupServer] = set()
        self.checks = 0
        self.asked: set[int] = set()
        self.known_epoch = -1
        self.rules.start(self.now)
        self.carry_out()

    # What happens in the world

    def later(self, delay: float, what: Callable[[], None]) -> None:
        heapq.heappush(self.events, (self.now + delay, next(self.order), what))

    def learns(self, server: Real, at_once: bool = False) -> None:
        """A server hears how the group is now, and tells it on each of its connections."""
        start = server.instance

        def hear() -> None:
            if server.instance != start or not server.up:
                return
            server.epoch, server.revision, server.servers = self.epoch, self.revision, self.list
            server.claims = server is self.writer
            server.writable = None if self.writer is None else self.writer.id
            server.named = True
            self.tells(server)

        if at_once:
            hear()
        else:
            self.later(self.draw.choice([1, 50, 3000]), hear)

    def tells(self, server: Real) -> None:
        report = server.tell()
        for wire in getattr(self, "wires", []):
            if wire.open and wire.real is server and wire.instance == server.instance:
                self.later(self.draw.choice([1, 5, 400]), lambda wire=wire: self.read(wire, report))  # type: ignore[misc]

    def take_over(self, writer: Real, at_once: bool = False) -> None:
        self.epoch += 1
        self.writer = writer
        for server in self.servers:
            self.learns(server, at_once)

    def stops(self, server: Real) -> None:
        server.up = False
        if server is self.writer:
            self.writer = None
        for wire in self.wires:
            if wire.open and wire.real is server:
                # What it said last may be read after another start of it said more.
                self.later(self.draw.choice([1, 2000, 9000]), lambda wire=wire: self.ends(wire))  # type: ignore[misc]

    def begins(self, server: Real) -> None:
        """A server starts, and knows nothing of the group at first."""
        server.up, server.instance, server.number = True, next(self.starts), 0
        server.claims, server.named, server.writable = False, self.draw.random() < 0.5, None
        self.tells(server)
        self.learns(server)
        if self.writer is None:
            self.take_over(server)

    def changes(self) -> None:
        """One thing happens to the servers."""
        draw = self.draw
        server = draw.choice(self.servers)
        match draw.randrange(10):
            case 0 | 1:
                self.stops(server) if server.up else self.begins(server)
            case 2 | 3:
                up = [each for each in self.servers if each.up]
                if up:
                    self.take_over(draw.choice(up))
            case 4:
                what = draw.choice(["refuses", "full", "lacks"])
                setattr(server, what, not getattr(server, what))
            case 5:
                forwarded = draw.choice("gh")
                self.hosts[forwarded] = self.stranger if draw.random() < 0.2 else draw.choice(self.servers)
            case 6 | 7:
                self.revision += 1
                in_list = [each for each in self.servers if draw.random() < 0.8] or [server]
                self.list = tuple(
                    (each.id, draw.choice([each.id, each.id, "g"]) if self.hosts["g"] is each else each.id)
                    for each in in_list
                )
                for each in self.servers:
                    self.learns(each)
            case 8 if draw.random() < 0.3:
                # The group is set up again under its id: its epochs start low, with a list of its own.
                self.epoch = 0
                self.revision += draw.choice([-1, 1]) * 1000
                self.revision = max(self.revision, 1) + next(self.order)
                self.take_over(server)
                if not server.up:
                    self.begins(server)
            case _:
                live = [wire for wire in self.wires if wire.open]
                if live:
                    self.ends(draw.choice(live))

    # What the client does

    def carry_out(self) -> None:
        rules = self.rules
        if rules.epoch < self.known_epoch:
            # The group was set up again, so its epochs come once more.
            self.asked.clear()
        self.known_epoch = rules.epoch
        while decisions := rules.take():
            for decision in decisions:
                if isinstance(decision, Check):
                    self.check(decision)
                elif isinstance(decision, Answered):
                    self.told(decision)
                elif isinstance(decision, Forget):
                    assert decision.server not in self.forgotten, "a server is forgotten twice"
                    self.forgotten.add(decision.server)
                    self.close_watch(decision.server)
                elif isinstance(decision, ProbeShort):
                    assert decision.server is not rules.writable, "the server that takes writes is asked in haste"
                    assert rules.epoch not in self.asked, "a server is asked twice after one took over"
                    self.asked.add(rules.epoch)
                elif isinstance(decision, SendPing):
                    server = decision.server
                    self.later(self.draw.choice([1, 20]), lambda server=server: self.pong(server))  # type: ignore[misc]

    def close_watch(self, server: GroupServer) -> None:
        for wire in self.wires:
            if wire.watch and wire.server is server:
                wire.open = False
        self.wires = [wire for wire in self.wires if wire.open]

    def check(self, check: Check) -> None:
        began = self.began.get(check.server, float("-inf"))
        assert check.server not in self.forgotten, "a forgotten server is checked"
        assert self.now - began > TIMERS.check_gap_ms - 0.001, "two checks of a server follow without a gap"
        self.began[check.server] = self.now
        self.checks += 1
        self.close_watch(check.server)
        self.opens(check.route, None)

    def told(self, told: Answered) -> None:
        caller = next((each for each in self.calls if each.call is told.call), None)
        if caller is None:
            return
        caller.opening += 1
        if isinstance(told.answer, Failed):
            self.calls.remove(caller)
            if told.answer.code is FailureCode.LAST:
                assert caller.failed_on, "a call that failed nowhere fails with what it failed with there"
        elif told.answer is not None:
            assert told.answer.server not in self.forgotten, "a call is given a forgotten server"
            if told.answer.server in {server.now for server in caller.failed_on} and not told.answer.through:
                assert self.now >= caller.held_back, "a server a call failed on is asked before the pause is over"
            self.opens(Route(told.answer.server, told.answer.address, None, told.answer.through), caller)

    def opens(self, route: Route, caller: Caller | None) -> None:
        real = self.hosts.get(route.address.where.host)
        dead = real is None or not real.up
        attempt = 0 if caller is None else caller.opening

        def ends() -> None:
            if caller is not None and (caller not in self.calls or caller.opening != attempt):
                return
            call = None if caller is None else caller.call
            now = self.hosts.get(route.address.where.host)
            if now is None or not now.up:
                self.rules.not_opened(self.now, route, ConnectionError("dead"), call)
            elif now.refuses:
                self.rules.refused(self.now, route, FailureCode.CREDENTIALS, PermissionError("refused"), call)
            elif now.full:
                self.rules.busy(self.now, route, OSError("full"), call)
            elif now.lacks and call is not None:
                self.rules.declined(self.now, route, LookupError("no such database"), call)
            else:
                self.opened(route, now, caller)
            self.carry_out()

        self.later(self.draw.choice([1, 40, 5000] if dead else [1, 3, 300]), ends)

    def opened(self, route: Route, real: Real, caller: Caller | None) -> None:
        server = self.rules.report(self.now, route, real.report)
        if server is not None:
            if caller is None:
                # A server that is suspected may still have the watch it had.
                self.close_watch(server)
            self.wires.append(Wire(real, real.instance, route, server, watch=caller is None))
        if caller is not None and caller in self.calls:
            answer = caller.call.answer
            # What it was given may have changed with this very report, also to the same server that carries it on.
            if isinstance(answer, Given) and answer.server is server and not (route.through or answer.through):
                self.fits(caller.call, answer.server)
                self.calls.remove(caller)
                self.rules.left(self.now, caller.call)
                if self.draw.random() < 0.7:
                    self.later(self.draw.choice([1, 100, 9000]), lambda: self.goes_on(caller, server))
            elif route.through:
                self.calls.remove(caller)
                self.rules.left(self.now, caller.call)

    def goes_on(self, caller: Caller, server: GroupServer) -> None:
        """An attempt ended, and its work is sent again."""
        most = TIMERS.attempts
        follows = self.draw.choice([Next.AGAIN, Next.CHANGED, Next.CHANGED, Next.UNCOUNTED])
        before = caller.call.attempts
        pause = self.rules.next_attempt(self.now, caller.call, server, follows, most)
        after = caller.call.attempts
        if pause is None:
            over = before.conflicts + 1 >= most if follows is Next.AGAIN else before.until is not None
            assert over, "a call ends that has time and attempts left"
            self.carry_out()
            return
        assert after.conflicts == before.conflicts + (follows is Next.AGAIN) < most
        if follows is Next.CHANGED:
            until = caller.row_until or self.now + TIMERS.select_ms
            assert after.until == until > self.now, "attempts in a row share one time"
            caller.row_until = until
        elif follows is Next.AGAIN:
            assert after.until is None
            caller.row_until = None
        if follows is not Next.AGAIN:
            caller.failed_on.add(server)
            caller.held_back = self.now + pause

        def asks() -> None:
            draw = (self.draw.random(), self.draw.random())
            caller.call = self.rules.choose(self.now, caller.call.ask, draw, goes_on_from=caller.call)
            caller.began = self.now
            caller.opening = 0
            self.calls.append(caller)
            self.carry_out()

        if follows is Next.AGAIN:
            self.later(pause, asks)
        else:
            asks()

    def fits(self, call: GroupCall, server: GroupServer) -> None:
        report = server.report
        assert report is not None, "a call runs on a server that told nothing"
        assert report.epoch == self.rules.epoch or self.rules.alone, "a call runs on a server of an epoch gone by"
        if call.ask.reads == "writable":
            assert report.flags & GroupFlags.TAKES_WRITES, "a write goes to a server that only reads"

    def read(self, wire: Wire, report: ServerGroup) -> None:
        if not wire.open:
            return
        before = wire.server.now
        server = self.rules.report(self.now, Route(wire.server, wire.route.address), report)
        if wire.watch and server is not before:
            wire.open = False
            self.rules.watch_ended(self.now, before)
        elif server is not None:
            wire.server = server
        self.carry_out()

    def ends(self, wire: Wire) -> None:
        if not wire.open:
            return
        wire.open = False
        if wire.watch:
            self.rules.watch_ended(self.now, wire.server, self.draw.choice([None, ConnectionError("ended")]))
        else:
            self.rules.ended(self.now, wire.server, ConnectionError("ended"))
        self.carry_out()

    def pong(self, server: GroupServer) -> None:
        if server.now not in self.forgotten:
            self.rules.pong(self.now, server, self.draw.choice([1.0, 5.0, 60.0]))
            self.carry_out()

    def calls_for_a_server(self) -> None:
        asks: list[Reads] = ["writable", "read-only", "prefer-read-only", "prefer-writable", "nearest"]
        ask = Ask(self.draw.choice(asks), self.draw.choice([None, 1000]), database="shop")
        call = self.rules.choose(self.now, ask, (self.draw.random(), self.draw.random()))
        self.calls.append(Caller(call, self.now))
        self.carry_out()

    # Time

    def advance(self, until: float) -> None:
        while True:
            due = self.rules.due
            next_event = self.events[0][0] if self.events else float("inf")
            if min(next_event, float("inf") if due is None else due) > until:
                break
            if due is not None and due <= next_event:
                self.now = max(self.now, due)
                self.rules.advance(self.now)
                self.carry_out()
            else:
                at, _, what = heapq.heappop(self.events)
                self.now = max(self.now, at)
                what()
            self.holds()
        self.now = until

    def holds(self) -> None:
        """What must be so after every event."""
        rules = self.rules
        self.steps += 1
        given = [address.key for server in rules.servers for address in server.addresses if address.given]
        assert sorted(given, key=str) == sorted((address_key(host, 5150) for host in self.given), key=str), (
            "each given address leads to one server"
        )
        ids = [server.id for server in rules.servers if server.id is not None]
        assert len(ids) == len(set(ids)), "two servers have one id"
        assert not self.forgotten & set(rules.servers), "a forgotten server is known"
        if rules.writable is not None:
            assert rules.writable.claims(rules.epoch), "the server that takes writes does not say so"
        if not rules.alone:
            for server in rules.servers:
                assert server.at(server.address) is not None, "the address in use is none of the server's"
                assert (server.ping_due, server.check, server.check_due) != (None, None, None), "nobody asks a server"
                watches = [wire for wire in self.wires if wire.watch and wire.open and wire.server is server]
                assert len(watches) <= 1, "a server has two watches"
                assert watches or server.ping_due is None, "a watch is not where the rules think"
        due = rules.due
        assert due is None or due > self.now or min(due, self.now) == due, "a timer is lost"
        for caller in self.calls:
            assert self.now <= caller.began + 2 * TIMERS.select_ms, "a call waits beyond its time"
            if caller.row_until is not None:
                assert self.now <= caller.row_until, "a call waits beyond the time of a change"

    def rests(self) -> None:
        """Every fault ends, and after two minutes the client knows the servers as they are."""
        for server in self.servers:
            server.refuses = server.full = server.lacks = False
            if not server.up:
                self.begins(server)
        for forwarded in "gh":
            if self.hosts[forwarded] is self.stranger:
                self.hosts[forwarded] = self.servers[0]
        for name, host in self.list:
            # What the list says of an address is true by then.
            self.hosts[host] = next(server for server in self.servers if server.id == name)
        listed = [server for server in self.servers if any(server.id == each for each, _ in self.list)]
        if self.writer is None or not self.writer.up or self.writer not in listed:
            self.take_over(listed[0])
        for server in self.servers:
            self.learns(server)
        self.advance(self.now + 120_000)
        rules = self.rules
        if rules.alone or rules.group != OURS:
            # Without the option, the first group a server tells of is the client's.
            return
        checks = self.checks
        self.advance(self.now + 60_000)
        assert self.writer is not None
        assert self.checks == checks, "the client goes on checking servers that are up"
        assert rules.state == "Following"
        assert rules.epoch == self.epoch
        assert rules.revision == self.revision.to_bytes(16, "big")
        assert rules.writable is not None
        assert rules.writable.id == self.writer.id
        told = {server.id: server for server in rules.servers}
        assert {server.id for server in listed} <= set(told)
        assert all(server.state is ServerState.UP for server in rules.servers), rules.servers

    def run(self, changes: int) -> int:
        """Let `changes` things happen, with calls between them, then rest; returns how many events the client saw."""
        for turn in range(changes):
            self.advance(self.now + self.draw.choice([1, 10, 500, 700, 4000, 12_000]))
            if self.draw.random() < 0.6:
                self.calls_for_a_server()
            self.changes()
            self.holds()
            if turn % 40 == 39:
                self.rests()
        self.rests()
        self.rules.close(self.now)
        self.carry_out()
        assert not self.calls
        assert self.rules.due is None
        return self.steps
