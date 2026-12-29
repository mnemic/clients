# SPDX-License-Identifier: Apache-2.0
"""The scripted servers of one scenario of the kit's `groups.json`, on loopback: each tells what the scenario says of
its group, answers each statement as the scenario says, by the statement's first word, and notes every statement it
received."""

from __future__ import annotations

import collections
import contextlib
import re
import socket
import struct
import threading
import time
import uuid
from dataclasses import dataclass
from types import TracebackType
from typing import Any, Self

from mnemic._url import HostPort
from mnemic.protocol.connect import Features
from mnemic.protocol.group import ServerGroup
from support.group_traces import report_of
from support.harness import server_frame
from support.relay import Relay

Json = dict[str, Any]

TRANSACTION = uuid.UUID("0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13")
"""The transaction the kit's `BEGIN` names."""
_QUESTION = re.compile(
    rf"SHOW TRANSACTION OUTCOME '{TRANSACTION}' OPTION\((?:(?:AGE|WAIT) '\d+(?:ms|s)'(?:, )?){{1,2}}\)"
)
_BOUND = re.compile(r"(AGE|WAIT) '(\d+)(ms|s)'")


@dataclass(frozen=True)
class Received:
    """A statement a server received."""

    text: str
    declared: tuple[int, int | None] | None
    """The most milliseconds its data may be behind and the position it has to have reached, for a declared read."""
    names_transaction: bool
    asks_for_outcome: bool

    @property
    def word(self) -> str:
        return self.text.split(" ", 1)[0]


def encode_report(report: ServerGroup) -> bytes:
    """A report as the body of a ServerGroup frame."""
    reason = report.reason.encode()
    parts = [
        report.group_id.bytes,
        report.instance,
        struct.pack("<qq", report.number, report.epoch),
        report.revision,
        struct.pack("<BI", report.flags, 0xFFFFFFFF if report.staleness_ms is None else report.staleness_ms),
        bytes((len(reason),)) + reason,
        bytes(0xFF if place is None else place for place in (report.self_index, report.writable_index)),
        bytes((len(report.servers),)),
    ]
    for server in report.servers:
        parts += [bytes((len(text),)) + text for text in (server.id.encode(), server.host.encode())]
        parts.append(struct.pack("<H", server.port))
        parts.append(b"\x00" if server.fingerprint is None else b"\x01" + server.fingerprint)
    return b"".join(parts)


class Session:
    """The server's end of one connection."""

    def __init__(self, sock: socket.socket, bytes_per_second: int = 0) -> None:
        self.sock = sock
        self._pace = bytes_per_second
        self.features = Features(0)
        self.follows = False
        """Whether it is told of the group."""
        self.watches = False
        self.deaf = False
        self.in_transaction = False
        self._writing = threading.Lock()
        self._buffer = b""
        self._later: collections.deque[tuple[int, bytes]] = collections.deque()
        """The frames that arrived while it waited with an answer."""

    def _received(self, until: float | None) -> tuple[int, bytes]:
        """The next frame that arrives, at most until a time; what arrived of one by then stays."""
        while len(self._buffer) < 4 or len(self._buffer) < 4 + int.from_bytes(self._buffer[:4], "little"):
            self.sock.settimeout(None if until is None else max(until - time.monotonic(), 0.001))
            data = self.sock.recv(65536)
            if not data:
                raise EOFError
            self._buffer += data
            if self._pace:
                time.sleep(len(data) / self._pace)
        end = 4 + int.from_bytes(self._buffer[:4], "little")
        body, self._buffer = self._buffer[4:end], self._buffer[end:]
        return body[0], body[1:]

    def frame(self) -> tuple[int, bytes]:
        """The next frame to answer, of which there is none once the script closed the connection."""
        if self.sock.fileno() < 0:
            raise EOFError
        return self._later.popleft() if self._later else self._received(None)

    def wait(self, seconds: float) -> None:
        """Wait with an answer, and go on answering the Pings that arrive meanwhile."""
        until = time.monotonic() + seconds
        try:
            while time.monotonic() < until:
                opcode, body = self._received(until)
                if opcode == 0x70:
                    self.pong(body)
                else:
                    self._later.append((opcode, body))
        except (EOFError, OSError):
            # The time passed, or the client closed the connection, which ends nothing of the script.
            time.sleep(max(until - time.monotonic(), 0))
        with contextlib.suppress(OSError):
            self.sock.settimeout(None)

    def pong(self, body: bytes) -> None:
        if not self.deaf:
            self.write(server_frame(0x71, body))

    def write(self, data: bytes) -> None:
        # What is pushed to a connection its client closed meanwhile reaches nobody.
        with self._writing, contextlib.suppress(OSError):
            self.sock.sendall(data)

    def close(self) -> None:
        with contextlib.suppress(OSError):
            self.sock.shutdown(socket.SHUT_RDWR)
        self.sock.close()


class ScriptedServer:
    """One server of a scenario."""

    def __init__(self, name: str, script: Json, kit: Json, group: ScriptedGroup) -> None:
        self.name = name
        self.received: list[Received] = []
        self.connects: list[Features] = []
        """The features each `Connect` asked for."""
        self.errors: list[BaseException] = []
        self.accepted = 0
        """The connections it ever had."""
        self.rollbacks = 0
        """The transactions it was told to roll back."""
        self.answers = threading.Event()
        """Cleared, it answers nothing until it is set again, and then what waited."""
        self.answers.set()
        self.waiting: list[int] = []
        """The opcodes of the frames that wait or waited so."""
        self._script = script
        self._kit = kit
        self._group = group
        self._lock = threading.Lock()
        self._sessions: list[Session] = []
        self.sessions = 0
        """How often it was asked for a connection to a database, the checks of a pool left out."""
        self._number = 1
        self._silent = bool(script.get("silent"))
        """Whether it answers nothing, as a process that was stopped."""
        self._listener = socket.create_server(("127.0.0.1", 0))
        self._pace = int(script.get("readsBytesPerSecond", 0))
        if self._pace:
            self._listener.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 1 << 16)
        self.port: int = self._listener.getsockname()[1]
        if script.get("dead"):
            self._listener.close()

    @property
    def open(self) -> int:
        """The connections open now."""
        with self._lock:
            return len(self._sessions)

    @property
    def watched(self) -> bool:
        with self._lock:
            return any(session.watches and session.follows for session in self._sessions)

    def serve(self) -> None:
        tells = self._script.get("tells")
        self._tells = None if tells is None else self._group.report(self.name, tells, 1)
        if not self._script.get("dead"):
            threading.Thread(target=self._accept, name=f"scripted-{self.name}", daemon=True).start()

    def change(self, tells: Json) -> None:
        """Take a report as its own, and push it on every connection that asked."""
        with self._lock:
            self._number += 1
            self._tells = self._group.report(self.name, tells, self._number)
            body = encode_report(self._tells)
            told = [session for session in self._sessions if session.follows and not self._silent]
        for session in told:
            session.write(server_frame(0x78, body))

    def close(self) -> None:
        with contextlib.suppress(OSError):
            self._listener.shutdown(socket.SHUT_RDWR)
        self._listener.close()
        with self._lock:
            sessions = list(self._sessions)
        for session in sessions:
            session.close()

    def _accept(self) -> None:
        while True:
            try:
                sock, _ = self._listener.accept()
            except OSError:
                return
            sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            session = Session(sock, self._pace)
            with self._lock:
                self.accepted += 1
                self._sessions.append(session)
            threading.Thread(target=self._serve, args=(session,), name=f"session-{self.name}", daemon=True).start()

    def _serve(self, session: Session) -> None:
        try:
            while True:
                opcode, body = session.frame()
                if not self.answers.is_set():
                    self.waiting.append(opcode)
                    self.answers.wait(30)
                if not self._silent:
                    self._answer(session, opcode, body)
        except (EOFError, OSError):
            # The connection ended, by the client or by the script.
            pass
        except BaseException as error:  # the player reads it back
            self.errors.append(error)
        finally:
            session.close()
            with self._lock:
                self._sessions.remove(session)

    def _answer(self, session: Session, opcode: int, body: bytes) -> None:
        if opcode == 0x70:
            session.pong(body)
            return
        (request_id,) = struct.unpack_from("<I", body)
        match opcode:
            case 0x60:
                self._connect(session, request_id, body)
            case 0x61:
                session.in_transaction = False
                self._send(session, "reset", request_id)
            case 0x62:
                # A script says what is answered, and cancelling changes nothing of it.
                pass
            case 0xA0:
                self._statement(session, request_id, body)
            case _:
                raise AssertionError(f"The scripted server knows no opcode {opcode:#04x}.")

    def _connect(self, session: Session, request_id: int, body: bytes) -> None:
        at, texts = 6, []
        for _ in range(3):
            (length,) = struct.unpack_from("<H", body, at)
            texts.append(body[at + 2 : at + 2 + length].decode())
            at += 2 + length
        with self._lock:
            session.features = Features(struct.unpack_from("<I", body, at)[0] if at < len(body) else 0)
            self.connects.append(session.features)
            session.watches = not texts[0]
            refusal = self._script.get("refuses", {}).get("watch" if session.watches else "session")
            if not session.watches:
                self.sessions += 1
            if isinstance(refusal, list):
                refusal = refusal[min(self.sessions, len(refusal)) - 1]
            session.follows = (
                refusal is None and self._tells is not None and bool(session.features & Features.SERVER_GROUP)
            )
            report = encode_report(self._tells) if session.follows and self._tells is not None else b""
        if refusal is not None:
            self._send(session, refusal, request_id)
            return
        version = b"1.1.0"
        session.write(server_frame(0x80, struct.pack("<IiHH", request_id, 1, 1, len(version)) + version + report))
        if self._script.get("hangsUp") and not session.watches:
            session.close()

    def _statement(self, session: Session, request_id: int, body: bytes) -> None:
        received = _received(body)
        word = received.word
        if word == "ROLLBACK":
            session.in_transaction = False
            with self._lock:
                self.rollbacks += 1
            self._play(session, request_id, self._answers(word))
            return
        with self._lock:
            self.received.append(received)
            asks_well = word != "SHOW" or self._asks_well(received.text)
            answer = self._answers(word) if asks_well else ["User/INVALID_STATEMENT, nothing in doubt"]
        if word in ("BEGIN", "COMMIT"):
            session.in_transaction = word == "BEGIN"
        self._play(session, request_id, answer)

    def _asks_well(self, text: str) -> bool:
        """Whether the question what became of a transaction gives an age that is long enough and a wait that is not
        too long."""
        if not _QUESTION.fullmatch(text):
            return False
        bounds = {name: int(count) * (1 if unit == "ms" else 1000) for name, count, unit in _BOUND.findall(text)}
        most = min(5000, int(self._kit["times"]["settleMs"]))
        least = int(self._script.get("leastAgeMs", 1))
        waits = bounds.get("WAIT", 1 if self._script.get("needsNoWait") else 0)
        return bounds.get("AGE", 0) >= least and 0 < waits <= most

    def _answers(self, word: str) -> list[Any]:
        """The answer to a statement, the next one of a list of lists."""
        scripted = self._script.get("answers", {}).get(word)
        # An empty list is a statement nobody answers.
        answer: list[Any] = self._kit["answers"].get(word, []) if scripted is None else scripted
        if answer and isinstance(answer[0], list):
            return answer[min(self._group.arrived(self.name, word), len(answer) - 1)]  # type: ignore[no-any-return]
        return answer

    def _play(self, session: Session, request_id: int, answer: list[Any]) -> None:
        for entry in answer:
            match entry:
                case {"push": report}:
                    self.change(report)
                case {"change": changes}:
                    # The client learned of the other server a few milliseconds ago, in the call that is answered.
                    self._group.change(changes, watched=True)
                case {"waitMs": wait}:
                    session.wait(wait / 1000)
                case {"frame": frame, "times": times}:
                    session.write(self._frame(frame, request_id) * times)
                case "(close)":
                    session.close()
                    return
                case "(deaf)":
                    session.deaf = True
                case "(silent)":
                    self._silent = True
                    return
                case "done":
                    held = "in the" if session.in_transaction else "no"
                    self._send(session, f"done, {held} transaction", request_id)
                case str():
                    self._send(session, entry, request_id)
                case _:
                    raise AssertionError(f"No entry of an answer is {entry}.")

    def _send(self, session: Session, frame: str, request_id: int) -> None:
        # Only a session that asked hears that a stopping server drained its statement.
        if "STATEMENT_DRAINED" not in frame or session.features & Features.STATEMENT_DRAINED:
            session.write(self._frame(frame, request_id))

    def _frame(self, name: str, request_id: int) -> bytes:
        frame = bytes.fromhex(self._kit["frames"][name])
        return frame if frame[4] < 0x80 else frame[:5] + struct.pack("<I", request_id) + frame[9:]


def _received(body: bytes) -> Received:
    flags = body[4]
    at = 5 + (8 if flags & 0x04 else 0) + (16 if flags & 0x10 else 0)
    declared: tuple[int, int | None] | None = None
    if flags & 0x20:
        age, position = struct.unpack_from("<Iq", body, at)
        declared = age, None if position < 0 else position
        at += 12
    (length,) = struct.unpack_from("<i", body, at)
    text = body[at + 4 : at + 4 + length].decode()
    return Received(text, declared, bool(flags & 0x10), bool(flags & 0x08))


class ScriptedGroup:
    """The servers of one scenario, and what they tell of each other."""

    def __init__(self, scenario: Json, kit: Json) -> None:
        self._across = set(scenario.get("countsAnswersAcross", ()))
        self._arrivals: dict[tuple[str, str], int] = {}
        self._lock = threading.Lock()
        scripts = scenario["servers"]
        self.servers = {
            name: ScriptedServer(name, script, kit, self) for name, script in scripts.items() if "leadsTo" not in script
        }
        self.addresses = {
            name: Relay(self.servers[script["leadsTo"]].port) for name, script in scripts.items() if "leadsTo" in script
        }
        """The addresses that lead to a server and are none."""
        for server in self.servers.values():
            server.serve()

    def addressed(self, text: str) -> str:
        """A text with `{a}` replaced by the address of server `a`."""
        ports = {name: server.port for name, server in self.servers.items()}
        ports |= {name: relay.port for name, relay in self.addresses.items()}
        for name, port in ports.items():
            text = text.replace(f"{{{name}}}", f"127.0.0.1:{port}")
        return text

    def lead(self, name: str, to: str) -> None:
        """Have an address lead to another server from now on; the connections it has stay as they are."""
        self.addresses[name].target = self.servers[to].port

    def report(self, name: str, tells: Json, number: int) -> ServerGroup:
        return report_of(
            {"from": name, **tells},
            self.servers,
            number,
            lambda letter: HostPort("127.0.0.1", self.servers[letter].port),
        )

    def change(self, changes: Json, watched: bool = False) -> None:
        """Have servers take new reports. With `watched` it waits a while for the client to watch each, so that it is
        told of the change and does not only find it at its next check."""
        for name, tells in changes.items():
            server = self.servers[name]
            until = time.monotonic() + (1 if watched else 0)
            while not server.watched and time.monotonic() < until:
                time.sleep(0.001)
            server.change(tells)

    def arrived(self, name: str, word: str) -> int:
        """How often a statement had arrived before, where the scenario counts."""
        with self._lock:
            key = "" if name in self._across else name, word
            before = self._arrivals.get(key, 0)
            self._arrivals[key] = before + 1
            return before

    @property
    def open(self) -> dict[str, int]:
        """The connections open now, of each server that has any."""
        return {name: server.open for name, server in self.servers.items() if server.open}

    def received(self, names: str) -> list[Received]:
        """What the servers `a or b` received."""
        return [each for name in names.split(" or ") for each in self.servers[name].received]

    def __enter__(self) -> Self:
        return self

    def __exit__(
        self, kind: type[BaseException] | None, value: BaseException | None, traceback: TracebackType | None
    ) -> None:
        for relay in self.addresses.values():
            relay.close()
        for server in self.servers.values():
            server.close()
        for server in self.servers.values():
            assert not server.errors, server.errors
