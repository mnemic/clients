# SPDX-License-Identifier: Apache-2.0
"""A small engine on loopback that speaks the protocol well enough to test pools, cancellation and transactions.

Each connection has a reader, which answers Ping at once, unless the engine's `hang_pings` is set, and records
CancelRequest as it arrives, and a worker, which runs the connection's requests one at a time in order, as the server
does. A statement is a command:

| Text | Answer |
|---|---|
| `BEGIN TRANSACTION …` | MqlOk with a transaction id, `begun_id` of its number; the session holds a transaction |
| `JOIN …` | MqlOk with a transaction id, `begun_id(200)`; the session joined a transaction |
| `COMMIT`, `ROLLBACK` | MqlOk; the transaction ends; `COMMIT` of an aborted one is `User / TX_ABORTED` |
| `ROLLBACK` | without a transaction or a migration of its own to end, `User / INVALID_TRANSACTION_STATE` |
| `BEGIN MIGRATION` | MqlOk; the session holds a migration, which `ROLLBACK` ends too |
| `COMMIT MIGRATION`, `ABORT MIGRATION` | MqlOk; the migration ends |
| `SET …` | MqlOk; the session holds settings |
| `SLEEP <ms>` | MqlOk after the time, or `Cancellation / CANCELLED` when cancelled first |
| `WRITE <ms>` | MqlOk with count 1 after the time, whether cancelled or not: a write that completed |
| `ROWS <n> [<ms per row>]` | n INT32 rows; a cancel stops them with `Cancellation / CANCELLED` |
| `SCAN <n>` | once a cancel arrived, n INT32 rows and the end of a query, which aborts nothing |
| `ROWS_FAIL <n> <class> <code>` | n INT32 rows, then that Error, which aborts an open transaction |
| `RETURNING <n> <ms> [<gap>]` | the schema after the time, n rows of outcome 1 `gap` ms later, cancelled or not |
| `FLOOD <n> <ms per row>` | n INT32 rows whether cancelled or not, then no terminal frame until the connection ends |
| `READ_FAIL <class> <code>` | that Error, as a read fails, which leaves an open transaction to be committed |
| `FAIL <class> <code> [<ms>]` | that Error, then a pause before the next request; it aborts an open transaction |
| `CONFLICT <key> <times>` | `Conflict / TX_CONFLICT_FWW` the first `times` times for `key`, then MqlOk |
| `HANG` | no answer until the connection ends |
| `CLOSE` | the connection ends without an answer |
| `TERMINATE` | a SessionTerminated notice, which fails the statement, and the connection ends |
| `FAULT` | a frame of an opcode no server sends, on which the client faults the connection |
| `SUBSCRIBE NOTHING` | MqlOk naming no subscription |
| `SUBSCRIBE …` | MqlOk naming `sub_<n>`: kind 3 for `TO PLUGIN`, 2 for `TO DEPENDENCY`, 1 else |
| `UNSUBSCRIBE @id` | MqlOk for a subscription the session holds, otherwise `User / UNKNOWN_OBJECT` |
| `PUSH <sub> <n>` | n pushes to the subscription, changes of keys 1 to n or plugin events, then MqlOk |
| `END <sub>` | SubscriptionEnded for the subscription, then MqlOk |
| anything else | MqlOk with count 0 |

A command is the statement's leading word in any case, as the client's lexer reads it past white space and comments
(`mnemic._lexer.leading_word`), and its arguments the words after it. A session holding subscriptions reports state
`0x10`; a reset or a new Connect ends them without SubscriptionEnded.

A statement inside an aborted transaction is refused with `User / TX_ABORTED`. `log` records every request.
"""

from __future__ import annotations

import contextlib
import queue
import re
import socket
import struct
import threading
import time
import uuid
from collections import defaultdict
from dataclasses import dataclass, field
from types import TracebackType
from typing import TYPE_CHECKING, Final, Self

from mnemic._lexer import first_token, leading_word
from mnemic.errors import ErrorClass
from mnemic.protocol.frames import Opcode, frame
from support import harness

if TYPE_CHECKING:
    from mnemic import Connection

INT32_SCHEMA = harness.INT32_ID_SCHEMA

RESET_MARK: Final = "(ResetSession)"
"""What stands for a ResetSession in `Log.history`."""


@dataclass
class Log:
    """What the engine saw, across all its connections."""

    connects: int = 0
    resets: int = 0
    pings: int = 0
    cancels: list[int] = field(default_factory=list)
    statements: list[tuple[int, str]] = field(default_factory=list)
    closed_connections: int = 0
    named: list[tuple[int, uuid.UUID | None]] = field(default_factory=list)
    """Every statement's flags and the transaction it named, if any."""
    history: list[tuple[int, str]] = field(default_factory=list)
    """Every statement's text and every ResetSession, as `RESET_MARK`, with its connection, in the order each
    connection read them."""

    def texts(self) -> list[str]:
        return [text for _, text in self.statements]

    def after_resets(self) -> list[str]:
        """What each connection read right after each of its ResetSessions: a statement's text, or `RESET_MARK` for
        another ResetSession; nothing for a ResetSession a connection read last."""
        by_connection: dict[int, list[str]] = defaultdict(list)
        for index, entry in self.history:
            by_connection[index].append(entry)
        return [
            read[position + 1]
            for read in by_connection.values()
            for position in range(len(read) - 1)
            if read[position] == RESET_MARK
        ]


def begun_id(number: int) -> uuid.UUID:
    """The id of the transaction a connection began as its `number`th, counted from 1."""
    return uuid.UUID(int=uuid.UUID(bytes=bytes(range(16))).int + (number - 1 << 96))


class _Session:
    def __init__(self, engine: FakeEngine, sock: socket.socket, index: int) -> None:
        self.engine = engine
        self.sock = sock
        self.index = index
        self.write_lock = threading.Lock()
        self.held_back = b""
        """An answer that goes out with the next one."""
        self.requests: queue.Queue[tuple[int, int, bytes] | None] = queue.Queue()
        self.cancelled: dict[int, threading.Event] = defaultdict(threading.Event)
        self.state = 0
        self.aborted = False
        self.begun = 0
        """The transactions the session began."""
        self.ended = threading.Event()
        self.subscriptions: dict[str, int] = {}
        self.next_subscription = 0
        self.parameter: str | None = None
        """The first STRING parameter of the statement running."""

    def send(self, data: bytes) -> None:
        data, self.held_back = self.held_back + data, b""
        with self.write_lock:
            try:
                self.sock.sendall(data)
            except OSError:
                self.ended.set()

    def end(self) -> None:
        """End the connection. It is shut down first: closing a socket the reader is still reading on Linux leaves the
        connection open until that read returns, so the client would never see it end."""
        with contextlib.suppress(OSError):
            self.sock.shutdown(socket.SHUT_RDWR)
        self.sock.close()

    # The reader

    def read(self) -> None:
        buffer = b""
        try:
            while True:
                data = self.sock.recv(65536)
                if not data:
                    break
                buffer += data
                while len(buffer) >= 4:
                    (length,) = struct.unpack_from("<i", buffer)
                    if len(buffer) < 4 + length:
                        break
                    opcode, body = buffer[4], buffer[5 : 4 + length]
                    buffer = buffer[4 + length :]
                    self.frame(opcode, body)
        except OSError:
            pass
        finally:
            self.ended.set()
            self.requests.put(None)

    def frame(self, opcode: int, body: bytes) -> None:
        if opcode == Opcode.PING:
            with self.engine.lock:
                self.engine.log.pings += 1
            if not self.engine.hang_pings:
                self.send(frame(Opcode.PONG, body[:64]))
        elif opcode == Opcode.CANCEL_REQUEST:
            (target,) = struct.unpack("<I", body)
            with self.engine.lock:
                self.engine.log.cancels.append(target)
            self.cancelled[target].set()
        else:
            (request_id,) = struct.unpack_from("<I", body)
            self.requests.put((opcode, request_id, body))

    # The worker

    def work(self) -> None:
        while True:
            item = self.requests.get()
            if item is None:
                return
            opcode, request_id, body = item
            if opcode == Opcode.CONNECT:
                with self.engine.lock:
                    self.engine.log.connects += 1
                self.state = 0
                self.subscriptions.clear()
                self.next_subscription = 0
                self.send(harness.connect_ok(request_id, self.engine.schema_level))
            elif opcode == Opcode.RESET_SESSION:
                with self.engine.lock:
                    self.engine.log.resets += 1
                    self.engine.log.history.append((self.index, RESET_MARK))
                if self.engine.hang_resets:
                    self.ended.wait()
                    return
                if self.engine.refuse_resets:
                    self._error(request_id, ErrorClass.INTERNAL, "RESET_FAILED", "The reset failed.")
                    continue
                self.state = 0
                self.aborted = False
                self.subscriptions.clear()
                self.send(harness.reset_ok(request_id, self.engine.schema_level))
            else:
                flags = body[4]
                start = 5 + (8 if flags & 0x04 else 0)
                name = uuid.UUID(bytes=body[start : start + 16]) if flags & 0x10 else None
                start += 16 if flags & 0x10 else 0
                (length,) = struct.unpack_from("<i", body, start)
                text = body[start + 4 : start + 4 + length].decode()
                with self.engine.lock:
                    self.engine.log.named.append((flags, name))
                    self.engine.log.statements.append((self.index, text))
                    self.engine.log.history.append((self.index, text))
                self.parameter = _first_string_parameter(body, start + 4 + length)
                if not self.statement(request_id, text):
                    return

    def _ok(
        self, request_id: int, count: int | None = None, tx_id: bytes | None = None, *, waits: bool = False
    ) -> None:
        kind, value = (2, 0) if count is None else (1, count)
        answer = harness.mql_ok(request_id, state=self.state, kind=kind, count=value, tx_id=tx_id)
        if waits:
            self.held_back = answer
        else:
            self.send(answer)

    def _error(self, request_id: int, error_class: ErrorClass, code: str, message: str = "Refused.") -> None:
        self.send(harness.error(request_id, code, error_class=error_class, state=self.state, message=message))

    def _wait(self, request_id: int, milliseconds: float) -> bool:
        """Wait, returning whether a cancel for the request arrived first."""
        return self.cancelled[request_id].wait(milliseconds / 1000)

    def _terminate(self, before: bytes = b"") -> bool:
        """End the session with a SessionTerminated notice, which fails every request still unanswered, behind `before`
        in the same write, so a client reads both at once."""
        self.send(before + harness.session_terminated("The database was closed."))
        # End the stream behind the notice and let the client close first: closing a socket with the client's bytes
        # unread resets the connection, which would race the notice.
        with contextlib.suppress(OSError):
            self.sock.shutdown(socket.SHUT_WR)
        self.ended.wait()
        return False

    def _spared(self, command: str) -> bool:
        """Whether the statement is one of those `spare` still lets the engine answer as usual."""
        with self.engine.lock:
            if not self.engine.spare.get(command):
                return False
            self.engine.spare[command] -= 1
            return True

    def statement(self, request_id: int, text: str) -> bool:
        words = _command(text)
        command = words[0].upper() if words else ""
        in_transaction = bool(self.state & 0x01)
        spared = self._spared(command)
        if command == "COMMIT" and self.engine.hang_commits and not spared:
            self.ended.wait()
            return False
        if self.cancelled[request_id].is_set() and command not in ("WRITE", "RETURNING", "SCAN"):
            self._error(request_id, ErrorClass.CANCELLATION, "CANCELLED", "Statement cancelled.")
            if in_transaction:
                self.aborted = True
            return True
        time.sleep(self.engine.delays.get(command, 0.0))
        if command == "CLOSE":
            self.end()
            return False
        if command == "HANG":
            self.ended.wait()
            return False
        if command == "TERMINATE":
            return self._terminate()
        if command == "FAULT":
            self.send(frame(0x99, b""))
            return True
        if in_transaction and self.aborted and command not in ("ROLLBACK", "COMMIT"):
            self._error(request_id, ErrorClass.USER, "TX_ABORTED", "Current transaction is aborted.")
            return True
        if command == "BEGIN" and self.engine.lose_begins and not spared:
            with self.engine.lock:
                self.engine.lose_begins -= 1
            self.end()
            return False
        if words[1:2] == ["MIGRATION"]:
            self.state = self.state & ~0x04 | (0x04 if command == "BEGIN" else 0)
            self._ok(request_id)
        elif command == "BEGIN" and self.state & 0x05:
            self._error(request_id, ErrorClass.USER, "INVALID_TRANSACTION_STATE", "A transaction is in progress.")
        elif command == "BEGIN":
            self.state |= 0x01
            self.aborted = False
            self.begun += 1
            self._ok(request_id, tx_id=begun_id(self.begun).bytes)
        elif command in ("COMMIT", "ROLLBACK"):
            if command == "COMMIT" and not spared:
                time.sleep(self.engine.delay_commits)
            aborted = self.aborted
            if command == "ROLLBACK" and not self.state & 0x05:
                self._error(request_id, ErrorClass.USER, "INVALID_TRANSACTION_STATE", "There is nothing to roll back.")
                return True
            self.state &= ~0x05
            self.aborted = False
            if command == "COMMIT" and aborted:
                self._error(request_id, ErrorClass.USER, "TX_ABORTED", "COMMIT refused: the transaction was aborted.")
            elif command == "COMMIT" and self.engine.doubt_commits and not spared:
                self._error(request_id, ErrorClass.CANCELLATION, "COMMIT_OUTCOME_UNKNOWN", "The outcome is not known.")
            elif command == "COMMIT" and self.engine.refuse_commits and not spared:
                refusal = harness.error(
                    request_id,
                    "TX_CONFLICT_SERIALIZABLE",
                    error_class=ErrorClass.CONFLICT,
                    state=self.state,
                    message="What it read has changed.",
                )
                if self.engine.refusals_wait:
                    self.held_back = refusal
                else:
                    self.send(refusal)
            elif command == "COMMIT" and self.engine.lose_commits and not spared:
                self.end()
                return False
            elif command == "COMMIT" and self.engine.terminate_commits and not spared:
                with self.engine.lock:
                    self.engine.terminate_commits -= 1
                return self._terminate()
            elif command == "COMMIT" and self.engine.refuse_then_terminate_commits:
                with self.engine.lock:
                    self.engine.refuse_then_terminate_commits -= 1
                refusal = harness.error(
                    request_id, "TX_CONFLICT_FWW", error_class=ErrorClass.CONFLICT, message="Another wrote first."
                )
                return self._terminate(refusal)
            elif command == "ROLLBACK" and self.engine.terminate_rollbacks:
                return self._terminate()
            elif command == "ROLLBACK" and self.engine.end_rollbacks:
                self.end()
                return False
            elif command == "ROLLBACK" and self.engine.fail_rollbacks is not None:
                self.state |= 0x01
                self.aborted = aborted
                self._error(request_id, ErrorClass.INTERNAL, self.engine.fail_rollbacks, "The rollback failed.")
            else:
                waits = command == "COMMIT" and self.engine.commits_wait
                self.engine.commits_wait = self.engine.commits_wait and not waits
                self._ok(request_id, waits=waits)
        elif command == "JOIN":
            self.state |= 0x02
            self._ok(request_id, tx_id=begun_id(200).bytes)
        elif command == "SET":
            self.state |= 0x08
            self._ok(request_id)
        elif command == "SUBSCRIBE" and words[1:] == ["NOTHING"]:
            self._ok(request_id)
        elif command == "SUBSCRIBE":
            self.next_subscription += 1
            name = f"sub_{self.next_subscription}"
            kind = 3 if "PLUGIN" in words[:3] else 2 if "DEPENDENCY" in words[:3] else 1
            self.subscriptions[name] = kind
            self.state |= 0x10
            self.send(
                harness.mql_ok(request_id, state=self.state, kind=2, subscription_id=name, subscription_kind=kind)
            )
        elif command == "UNSUBSCRIBE":
            if self.subscriptions.pop(str(self.parameter), None) is None:
                self._error(request_id, ErrorClass.USER, "UNKNOWN_OBJECT", "No such subscription.")
            else:
                if not self.subscriptions:
                    self.state &= ~0x10
                self._ok(request_id)
        elif command == "PUSH":
            name = words[1]
            for key in range(1, int(words[2]) + 1):
                if self.subscriptions.get(name) == 3:
                    self.send(harness.plugin_notification(name, bytes([key])))
                else:
                    self.send(harness.change_notification(name, key, source=self.subscriptions.get(name) == 2))
            self._ok(request_id)
        elif command == "END":
            name = words[1]
            self.subscriptions.pop(name, None)
            if not self.subscriptions:
                self.state &= ~0x10
            self.send(harness.subscription_ended(name))
            self._ok(request_id)
        elif command == "SLEEP":
            if self._wait(request_id, float(words[1])):
                self._error(request_id, ErrorClass.CANCELLATION, "CANCELLED", "Statement cancelled.")
                if in_transaction:
                    self.aborted = True
            else:
                self._ok(request_id)
        elif command == "WRITE":
            time.sleep(float(words[1]) / 1000)
            self._ok(request_id, count=1)
        elif command == "ROWS":
            count = int(words[1])
            pause = float(words[2]) if len(words) > 2 else 0.0
            self.send(harness.result_schema(request_id, INT32_SCHEMA))
            for value in range(1, count + 1):
                if (pause and self._wait(request_id, pause)) or self.cancelled[request_id].is_set():
                    self._error(request_id, ErrorClass.CANCELLATION, "CANCELLED", "Statement cancelled.")
                    return True
                self.send(harness.row(request_id, harness.int32_row(value)))
            self.send(harness.result_end(request_id, state=self.state))
        elif command == "SCAN":
            self.cancelled[request_id].wait()
            self.send(harness.result_schema(request_id, INT32_SCHEMA))
            for value in range(1, int(words[1]) + 1):
                self.send(harness.row(request_id, harness.int32_row(value)))
            self.send(harness.result_end(request_id, state=self.state))
        elif command == "ROWS_FAIL":
            self.send(harness.result_schema(request_id, INT32_SCHEMA))
            for value in range(1, int(words[1]) + 1):
                self.send(harness.row(request_id, harness.int32_row(value)))
            if in_transaction:
                self.aborted = True
            self._error(request_id, ErrorClass[words[2]], words[3])
        elif command == "FLOOD":
            self.send(harness.result_schema(request_id, INT32_SCHEMA))
            for value in range(1, int(words[1]) + 1):
                if self.ended.is_set():
                    return False
                self.send(harness.row(request_id, harness.int32_row(value)))
                time.sleep(float(words[2]) / 1000)
            self.ended.wait()
            return False
        elif command == "RETURNING":
            time.sleep(float(words[2]) / 1000)
            self.send(harness.result_schema(request_id, INT32_SCHEMA))
            if len(words) > 3:
                time.sleep(float(words[3]) / 1000)
            for value in range(1, int(words[1]) + 1):
                self.send(harness.row(request_id, harness.int32_row(value)))
            self.send(harness.result_end(request_id, state=self.state, outcome=1))
        elif command == "READ_FAIL":
            self._error(request_id, ErrorClass[words[1]], words[2])
        elif command == "FAIL":
            if in_transaction:
                self.aborted = True
            self._error(request_id, ErrorClass[words[1]], words[2])
            if len(words) > 3:
                # Hold the next request back, so a client reads this failure before the next answers arrive.
                time.sleep(float(words[3]) / 1000)
        elif command == "CONFLICT":
            with self.engine.lock:
                seen = self.engine.conflicts[words[1]]
                self.engine.conflicts[words[1]] = seen + 1
            if seen < int(words[2]):
                if in_transaction:
                    self.aborted = True
                self._error(request_id, ErrorClass.CONFLICT, "TX_CONFLICT_FWW", "Another transaction wrote first.")
            else:
                self._ok(request_id, count=1)
        else:
            self._ok(request_id, count=0)
        return True


def _command(text: str) -> list[str]:
    """A statement's command word and its arguments: the leading word the lexer reads, and the words after it, which
    the white space MQL skips separates, as it separates tokens."""
    word = leading_word(text)
    start = first_token(text)
    if word is None or start is None:
        return []
    return [word, *_ARGUMENTS.findall(text, start + len(word))]


_ARGUMENTS: Final = re.compile("[^ \t\n\v\f\r]+")
"""An argument of a command: a run of characters other than the six MQL skips between tokens."""


def _first_string_parameter(body: bytes, position: int) -> str | None:
    """The first `STRING` parameter of an ExecuteMql body, read from where its parameters begin, or `None`."""
    (count,) = struct.unpack_from("<H", body, position)
    position += 2
    for _ in range(count):
        name_length = body[position]
        position += 1 + name_length
        tag = body[position]
        position += 1
        if tag != 1:
            return None
        (length,) = struct.unpack_from("<i", body, position)
        return body[position + 4 : position + 4 + length].decode()
    return None


class FakeEngine:
    """The engine: accepts connections on loopback until closed."""

    def __init__(self, schema_level: int = 0) -> None:
        self.schema_level = schema_level
        self.lock = threading.Lock()
        self.log = Log()
        self.conflicts: dict[str, int] = defaultdict(int)
        self.spare: dict[str, int] = {}
        """The `BEGIN`s and `COMMIT`s still to answer as usual before `lose_begins` and what is set for a COMMIT count,
        by the word."""
        self.delays: dict[str, float] = {}
        """Seconds a statement that began takes, whether cancelled meanwhile or not, by its first word."""
        self.refuse_commits = False
        """When set, a COMMIT is answered `Conflict / TX_CONFLICT_SERIALIZABLE`."""
        self.refusals_wait = False
        """When set, that refusal goes out in one write with the answer to the statement behind the COMMIT."""
        self.commits_wait = False
        """When set, the answer of the next COMMIT that succeeds does."""
        self.delay_commits = 0.0
        """Seconds a COMMIT that began takes, whether cancelled meanwhile or not."""
        self.doubt_commits = False
        """When set, a COMMIT is answered `COMMIT_OUTCOME_UNKNOWN`."""
        self.lose_begins = 0
        """`BEGIN TRANSACTION`s still to close the connection without an answer."""
        self.lose_commits = False
        """When set, a COMMIT closes the connection without an answer: its outcome is unknown."""
        self.hang_commits = False
        """When set, a COMMIT gets no answer until the connection ends, whether cancelled or not."""
        self.terminate_commits = 0
        """COMMITs still to answer with a SessionTerminated notice, which fails the COMMIT the session never ran."""
        self.refuse_then_terminate_commits = 0
        """COMMITs still to refuse with `Conflict / TX_CONFLICT_FWW`, committing nothing, and then end the session with
        a SessionTerminated notice in the same write."""
        self.terminate_rollbacks = False
        """When set, a ROLLBACK is failed by a SessionTerminated notice, as a session that ends under it is."""
        self.fail_rollbacks: str | None = None
        """When set, a ROLLBACK is refused with `Internal /` this code and the session keeps its transaction."""
        self.end_rollbacks = False
        """When set, a ROLLBACK ends the connection without an answer, as a session that ends under it does."""
        self.refuse_resets = False
        """When set, a ResetSession is answered with `Internal / RESET_FAILED`, which closes the client's connection."""
        self.hang_resets = False
        """When set, a ResetSession gets no answer until the connection ends."""
        self.hang_pings = False
        """When set, a Ping gets no Pong."""
        self.refuse_connections = False
        self._listener = socket.create_server(("127.0.0.1", 0))
        self.port = self._listener.getsockname()[1]
        self._sessions: list[_Session] = []
        self._threads: list[threading.Thread] = []
        self._accepting = threading.Thread(target=self._accept, daemon=True)
        self._accepting.start()

    @property
    def url(self) -> str:
        return f"tcp://app:secret@127.0.0.1:{self.port}/shop"

    def _accept(self) -> None:
        index = 0
        while True:
            try:
                sock, _ = self._listener.accept()
            except OSError:
                return
            if self.refuse_connections:
                sock.close()
                continue
            session = _Session(self, sock, index)
            index += 1
            with self.lock:
                self._sessions.append(session)
            for target in (session.read, session.work):
                thread = threading.Thread(target=target, daemon=True)
                thread.start()
                self._threads.append(thread)

    def drop_all(self) -> None:
        """End every connection from the server's side, as a server going away does."""
        with self.lock:
            sessions = list(self._sessions)
        for session in sessions:
            session.end()

    def drop_before_the_next_write(self, connection: Connection) -> None:
        """End every connection from the server's side, and have `connection` read that end after it queued its next
        request and before it hands the request to the socket, as its heartbeat thread, or a thread reading another
        answer, can: the request then never reaches the stream."""
        self.drop_all()
        flush = connection._flush
        holding = False
        held = False

        def read_the_end_first() -> None:
            nonlocal holding, held
            if holding:
                # A read while the end is awaited writes nothing either, so the request stays queued.
                return
            if not held:
                holding = held = True
                deadline = time.monotonic() + 5
                try:
                    while not connection.closed:
                        if time.monotonic() > deadline:
                            raise AssertionError("The connection did not read the end of its stream in time.")
                        connection._poll()
                        time.sleep(0.005)
                finally:
                    holding = False
            flush()

        connection._flush = read_the_end_first  # type: ignore[method-assign]

    def close(self) -> None:
        # Shut down first, as in `_Session.end`: an accept still waiting on a listener closed under it on Linux takes
        # one more connection, which nothing would close.
        with contextlib.suppress(OSError):
            self._listener.shutdown(socket.SHUT_RDWR)
        self._listener.close()
        self._accepting.join(10)
        self.drop_all()

    def __enter__(self) -> Self:
        return self

    def __exit__(
        self, kind: type[BaseException] | None, value: BaseException | None, traceback: TracebackType | None
    ) -> None:
        self.close()
