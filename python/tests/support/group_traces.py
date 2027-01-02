# SPDX-License-Identifier: Apache-2.0
"""Plays the traces of the kit's `group-rules.json` to the rules a client follows with several servers, and compares
what the client holds after each step with what the step says."""

from __future__ import annotations

import math
import uuid
from collections.abc import Callable, Iterable
from typing import Any

from mnemic._groups.repeats import Next
from mnemic._groups.rules import (
    Answered,
    Changed,
    Check,
    CloseCarrying,
    CloseIdle,
    Decision,
    Forget,
    GroupRules,
    Probe,
    ProbeShort,
    Route,
    SendPing,
)
from mnemic._groups.servers import Ask, Failed, FailureCode, Given, GroupCall, GroupServer, KnownAddress, Timers
from mnemic._url import HostPort
from mnemic.protocol.group import GroupFlags, ListedServer, ServerGroup

Json = dict[str, Any]

FLAGS = {
    "writes": GroupFlags.TAKES_WRITES,
    "reads": GroupFlags.CURRENT_READS,
    "staleReads": GroupFlags.STALE_READS,
    "outcomes": GroupFlags.TRANSACTION_OUTCOMES,
}


def snake(name: str) -> str:
    """A name of the kit in Python's spelling."""
    return "".join(f"_{character.lower()}" if character.isupper() else character for character in name)


def timers_of(values: Json) -> Timers:
    return Timers(**{snake(name): value for name, value in values.items()})


def group_of(number: int) -> uuid.UUID:
    return uuid.UUID(f"00000000-0000-4000-8000-{number:012x}")


def address_of(letter: str) -> HostPort:
    return HostPort(f"{letter}.test", 5150)


def report_of(given: Json, servers: Iterable[Any], number: int, address: Callable[[str], HostPort]) -> ServerGroup:
    """A report in the members of the kit; `address` says where a server is reached."""
    listed = []
    for entry in given.get("servers", servers):
        named = entry if isinstance(entry, dict) else {"server": entry}
        server_id, _, letter = named["server"].partition("@")
        fingerprint = named.get("fingerprint")
        where = address(letter or server_id)
        listed.append(ListedServer(server_id, *where, None if fingerprint is None else bytes.fromhex(fingerprint)))
    own = given.get("self", given["from"])
    flags = GroupFlags(0)
    for flag in given["flags"]:
        flags |= FLAGS[flag]
    writable = given.get("writable", own if flags & GroupFlags.TAKES_WRITES else None)
    places: dict[str | None, int] = {server.id: place for place, server in enumerate(listed)}
    return ServerGroup(
        group_of(given.get("group", 1)),
        # No two servers share an instance on the wire, so the server is part of it.
        f"{own or given['from']:>4}{given.get('instance', 1):>4}".encode(),
        given.get("number", number),
        given["epoch"],
        given.get("revision", 1).to_bytes(16, "big"),
        flags,
        given.get("stalenessMs", 0),
        given.get("reason", ""),
        places.get(own),
        places.get(writable),
        tuple(listed),
    )


class TracePlayer:
    """Plays one trace."""

    def __init__(self, trace: Json, timers: Timers) -> None:
        options = dict(trace.get("options", {}))
        group = options.pop("group", None)
        self.trace = trace
        self.random = trace.get("random", 1.0) * 2 - 1
        self.rules = GroupRules(
            [address_of(letter) for letter in trace["given"]],
            random=lambda: self.random,
            group=None if group is None else group_of(group),
            timers=timers,
            **{snake(name): value for name, value in options.items() if name != "watches"},
        )
        self.calls: dict[int, GroupCall] = {}
        self.checks: dict[GroupServer, Route] = {}
        self.numbers: dict[tuple[str, int], int] = {}

    def play(self) -> None:
        for index, step in enumerate(self.trace["steps"]):
            self.rules.advance(step["at"])
            decisions = self._take()
            pause = self._act(step)
            decisions += self._take()
            self._compare(f"{self.trace['name']}, step {index} at {step['at']}", step.get("then", {}), decisions, pause)

    def _take(self) -> list[Decision]:
        decisions = self.rules.take()
        for decision in decisions:
            if isinstance(decision, Check):
                self.checks[decision.server] = decision.route
        return decisions

    # Names

    def _reached(self, letter: str) -> GroupServer | None:
        """The server reached at an address, a given one before a told one."""
        at = KnownAddress(address_of(letter), given=False)
        holding = [(server, known) for server in self.rules.servers if (known := server.at(at)) is not None]
        return next((server for server, known in holding if known.given), holding[0][0] if holding else None)

    def _find(self, name: str) -> GroupServer | None:
        """A server by its id, or by an address that leads to it: some traces name one that has an id so."""
        return next((server for server in self.rules.servers if server.id == name), None) or self._reached(name)

    def _held(self, name: str) -> GroupServer | None:
        """A server as a step says what the client holds: by its id, and by its address only until it has one."""
        named = next((server for server in self.rules.servers if server.id == name), None)
        at = KnownAddress(address_of(name), given=False)
        return named or next((s for s in self.rules.servers if s.id is None and s.at(at) is not None), None)

    def _named(self, name: str) -> GroupServer:
        server = self._find(name) or next(
            (s for s in self.checks if s.gone and name in (s.id, _letter(s.address))), None
        )
        assert server is not None, f"{self.trace['name']}: no server {name}"
        return server

    def _route(self, letter: str, over: str | None, opened_for: str | None = None) -> Route:
        """The connection a report came on: a running check's at the address, or one of the pool's."""
        meant = None if opened_for is None else self._named(opened_for)
        for server, check in self.checks.items():
            runs = server.check == check.check and _letter(check.address) == letter
            if runs and over in (None, "check") and meant in (None, server):
                return check
        server = meant or self._named(letter)
        # The server may have left the address since.
        address = KnownAddress(address_of(letter), given=False)
        return Route(server, server.at(address) or address, through=over == "through")

    # Events

    def _act(self, step: Json) -> float | None:
        rules, now = self.rules, step["at"]
        (event,) = set(step) - {"at", "then"}
        given = step[event]
        match event:
            case "start":
                rules.start(now)
            case "report":
                start = (given.get("self") or given["from"], given.get("instance", 1))
                report = report_of(given, self.trace.get("servers", ()), self.numbers.get(start, 0) + 1, address_of)
                self.numbers[start] = report.number
                rules.report(now, self._route(given["from"], given.get("over"), given.get("openedFor")), report)
            case "noReport":
                rules.report(now, self._route(given["from"], given.get("over")), None)
            case "failed":
                self._fail(now, given)
            case "pong":
                rules.pong(now, self._named(given["from"]), given["roundTripMs"])
            case "inUse":
                for name, connections in given.items():
                    rules.in_use(self._named(name), connections)
            case "choose":
                self.calls[given["call"]] = rules.choose(
                    now,
                    _ask(given),
                    tuple(given.get("draw", (0, 0))),
                    [self._named(name) for name in given.get("failedOn", ())],
                    self.calls.get(given.get("goesOnFrom", -1)),
                )
            case "left":
                rules.left(now, self.calls[given["call"]])
            case "ended":
                drawn, self.random = self.random, given.get("unit", 0)
                most = given.get("attempts", rules.timers.attempts)
                call = self.calls[given["call"]]
                assert isinstance(call.answer, Given)
                pause = rules.next_attempt(now, call, call.answer.server, Next(given["next"]), most)
                self.random = drawn
                return None if pause is None else math.floor(pause)
            case "position":
                database = given.get("database", "shop")
                if given.get("lost"):
                    rules.position_lost(now, database)
                else:
                    current, sent_at = given.get("current", False), given.get("sentAt", now)
                    rules.positioned(now, database, int(given["value"]), current, sent_at)
            case "close":
                rules.close(now)
            case _:
                assert event == "wait", f"{self.trace['name']}: the player knows no event {event}"
        return None

    def _fail(self, now: float, failed: Json) -> None:
        server = self._named(failed["server"])
        call = self.calls[failed["call"]] if "call" in failed else None
        error = ConnectionError(failed["by"])
        check = self.checks.get(server)
        if call is not None and isinstance(call.answer, Given):
            route = Route(call.answer.server, call.answer.address, through=call.answer.through)
        elif check is not None and check.check == server.check:
            route = check
        else:
            route = Route(server, server.address)
        match failed["by"]:
            case "opening":
                self.rules.not_opened(now, route, error, call)
            case "credentials":
                self.rules.refused(now, route, FailureCode.CREDENTIALS, error, call)
            case "certificate":
                self.rules.refused(now, route, FailureCode.CERTIFICATE, error, call)
            case "connectRefused":
                assert call is not None
                self.rules.declined(now, route, error, call)
            case "connectBusy":
                self.rules.busy(now, route, error, call)
            case "ended":
                self.rules.ended(now, server, error)
            case "ping":
                self.rules.watch_ended(now, server, error)
            case by:
                assert by == "watchEnded"
                self.rules.watch_ended(now, server)

    # What the client holds

    def _compare(self, where: str, then: Json, decisions: list[Decision], pause: float | None) -> None:
        rules = self.rules

        def did(kind: type) -> list[str]:
            return sorted(
                _label(each.server, each.address) if isinstance(each, Check) else _name(each.server)
                for each in decisions
                if isinstance(each, kind) and not isinstance(each, (Answered, Changed))
            )

        def each(member: str, of: Callable[[GroupServer], object]) -> Json:
            found = {name: self._held(name) for name in then.get(member, ())}
            return {name: None if server is None else of(server) for name, server in found.items()}

        answers = {decision.call: decision.answer for decision in decisions if isinstance(decision, Answered)}
        chosen = {str(number): _answer(answers[call]) for number, call in self.calls.items() if call in answers}
        asked = next((call for call, answer in answers.items() if isinstance(answer, Given)), None)
        bounds = None if asked is None else rules.bounds(asked.ask)
        position = None if bounds is None or bounds.min_position is None else bounds.min_position
        holds: Json = {
            "group": rules.state,
            "states": each("states", lambda server: str(server.state)),
            "writable": None if rules.writable is None else _name(rules.writable),
            "check": did(Check),
            "ping": did(SendPing),
            "probe": did(Probe),
            "probeShort": did(ProbeShort),
            "close": did(CloseIdle),
            "closeThrough": did(CloseCarrying),
            "forget": did(Forget),
            "chosen": chosen,
            "bounds": None
            if bounds is None
            else {"maxStalenessMs": bounds.max_staleness_ms, "minPosition": -1 if position is None else position},
            "trusts": each(
                "trusts", lambda server: None if (told := rules.trusts(server)) is None else told.hex().upper()
            ),
            "roundTrips": each("roundTrips", lambda server: server.round_trip_ms),
            "changed": any(isinstance(decision, Changed) for decision in decisions),
            "pauseMs": pause,
        }
        expected = dict(then)
        if expected.get("bounds"):
            expected["bounds"] = {**then["bounds"], "minPosition": int(then["bounds"]["minPosition"])}
        held = {member: holds[member] for member in then}
        assert held == expected, f"{where}: {held} for {expected}"


def _letter(address: KnownAddress) -> str:
    return address.where.host.removesuffix(".test")


def _name(server: GroupServer) -> str:
    return _letter(server.address) if server.id is None else server.id


def _label(server: GroupServer, address: KnownAddress) -> str:
    letter = _letter(address)
    return letter if server.id in (None, letter) else f"{server.id}@{letter}"


def _answer(answer: Given | Failed | None) -> object:
    if answer is None:
        return "wait"
    if isinstance(answer, Failed):
        return {"error": str(answer.code)}
    name = _label(answer.server, answer.address)
    return {"through": name} if answer.through else name


def _ask(given: Json) -> Ask:
    return Ask(
        given.get("reads", "writable"), given.get("stalenessMs"), given.get("after"), given.get("database", "shop")
    )
