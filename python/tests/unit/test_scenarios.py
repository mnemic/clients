# SPDX-License-Identifier: Apache-2.0
"""The repository's `scenarios/`, whose `server.json` says how to read them, played to the blocking pool and to the
asyncio one."""

from __future__ import annotations

import asyncio
import contextlib
import json
import socket
import struct
import threading
import time
from collections import deque
from pathlib import Path
from typing import Any

import pytest

import mnemic
from mnemic import AsyncConnectionPool, ConnectionPool, RetryPolicy
from mnemic.errors import ConnectionLostError, ProtocolError, RollbackFailedError, ServerError
from mnemic.protocol.frames import Opcode, frame

FOLDER = Path(__file__).parents[3] / "scenarios"
SERVER = json.loads((FOLDER / "server.json").read_text("utf-8"))
SCENARIOS = {
    scenario["name"]: scenario
    for file in sorted(FOLDER.glob("*.json"))
    for scenario in json.loads(file.read_text("utf-8")).get("scenarios", ())
}
TIMEOUT = 0.3
GRACE = 1.0
BOUND = 10.0
QUIET = 0.1
"""Seconds without a frame that end a `(wait)`."""


class Frames:
    """Reads whole frames from a socket, as long as one may take."""

    def __init__(self, sock: socket.socket) -> None:
        self._sock = sock
        self._read = bytearray()

    def next(self, within: float = BOUND) -> bytes | None:
        """The next frame behind its length, `None` at the end of the stream; `TimeoutError` when `within` seconds bring
        nothing, so that a script whose server waits for what the client never writes fails and does not hang."""
        self._sock.settimeout(within)
        try:
            while len(self._read) < 4 or len(self._read) < 4 + int.from_bytes(self._read[:4], "little"):
                data = self._sock.recv(65536)
                if not data:
                    return None
                self._read += data
        finally:
            self._sock.settimeout(None)
        end = 4 + int.from_bytes(self._read[:4], "little")
        frame_read = bytes(self._read[4:end])
        del self._read[:end]
        return frame_read


class Server:
    """Plays one scenario's server on loopback."""

    def __init__(self, scenario: dict[str, Any]) -> None:
        self.differences: list[dict[str, Any]] = scenario.get("connections", [])
        self.received: list[list[str]] = []
        self.answered: dict[str, int] = {}
        self.ended = threading.Event()
        self.lock = threading.Lock()
        self.connects = any(
            entry.startswith("Connect") for entries in scenario["then"]["received"] for entry in entries
        )
        self.listener = socket.create_server(("127.0.0.1", 0))
        self.port = self.listener.getsockname()[1]
        threading.Thread(target=self._accept, daemon=True).start()

    def close(self) -> None:
        with contextlib.suppress(OSError):
            self.listener.shutdown(socket.SHUT_RDWR)
        self.listener.close()

    def _accept(self) -> None:
        while True:
            try:
                sock, _ = self.listener.accept()
            except OSError:
                return
            with self.lock:
                index = len(self.received)
                self.received.append([])
            answers = SERVER["server"] | (self.differences[index] if index < len(self.differences) else {})
            threading.Thread(target=self._serve, args=(sock, self.received[index], answers), daemon=True).start()

    def _serve(self, sock: socket.socket, received: list[str], answers: dict[str, Any]) -> None:
        unanswered: dict[int, str] = {}
        waiting: deque[tuple[int, str]] = deque()
        frames = Frames(sock)

        def note(data: bytes) -> None:
            """Note what was received, to be answered in its turn."""
            opcode, body = data[0], data[1:]
            (request_id,) = struct.unpack_from("<I", body)
            if opcode == Opcode.PING:
                sock.sendall(frame(Opcode.PONG, body))
                return
            if opcode == Opcode.CANCEL_REQUEST:
                received.append("(cancel)")
                key = f"(cancel) {unanswered.pop(request_id, '')}"
            elif opcode in (Opcode.CONNECT, Opcode.CONNECT_WITH_SESSION_PARAMETERS):
                key = "Connect" if opcode == Opcode.CONNECT else "ConnectWithSessionParameters"
                if self.connects:
                    received.append(key)
            elif opcode == Opcode.RESET_SESSION:
                key = "ResetSession"
            else:
                start = 5 + (8 if body[4] & 0x04 else 0) + (16 if body[4] & 0x10 else 0)
                (length,) = struct.unpack_from("<i", body, start)
                text = body[start + 4 : start + 4 + length].decode()
                key = text if text in answers else text.split(" ")[0]
                received.append(key)
            waiting.append((request_id, key))

        with contextlib.suppress(OSError), sock:
            while True:
                if not waiting:
                    if (data := frames.next()) is None:
                        return
                    note(data)
                    continue
                request_id, key = waiting.popleft()
                actions = self._answer(key, answers.get(key, []))
                if not actions or actions[-1] == "row":
                    unanswered[request_id] = key
                for action in actions:
                    if action == "(wait)":
                        with contextlib.suppress(TimeoutError):
                            while (data := frames.next(QUIET)) is not None:
                                note(data)
                        received.append("(answer)")
                        continue
                    if action == "(close)":
                        sock.shutdown(socket.SHUT_RDWR)
                        self.ended.set()
                        return
                    answer = bytearray.fromhex(SERVER["frames"][action])
                    if answer[4] >= 0x80:
                        answer[5:9] = request_id.to_bytes(4, "little")
                    sock.sendall(answer)

    def _answer(self, key: str, actions: list[Any]) -> list[str]:
        if not actions or isinstance(actions[0], str):
            return actions
        with self.lock:
            time_answered = self.answered[key] = self.answered.get(key, 0) + 1
        answer: list[str] = actions[min(time_answered, len(actions)) - 1]
        return answer


def outcome_of(error: BaseException | None) -> str:
    """The outcome an error stands for, in the script's words."""
    if error is None:
        return "success"
    if isinstance(error, RollbackFailedError):
        return outcome_of(error.exceptions[0])
    if isinstance(error, mnemic.TransactionOutcomeUnknownError):
        return "unknown"
    if isinstance(error, mnemic.BatchError):
        return outcome_of(error.error)
    if isinstance(error, (mnemic.CancellationError, mnemic.RequestTimeoutError)):
        return "cancellation"
    if isinstance(error, ServerError):
        return f"{error.error_class.name.title()}/{error.code}"
    kind = "connection" if isinstance(error, ConnectionLostError) else "fault"
    assert isinstance(error, (ConnectionLostError, ProtocolError)), repr(error)
    if "outcome of the commit is unknown" in str(error) and "apply it twice" in str(error):
        return f"{kind}, may have committed"
    return kind


def options(scenario: dict[str, Any], server: Server) -> tuple[str, dict[str, Any]]:
    url = f"tcp://app:secret@127.0.0.1:{server.port}/Shop"
    if "url" in scenario:
        url += f"?{scenario['url']}"
    given = scenario.get("options", {})
    unknown = given.get("reportUnknownCommitOutcomes", False)
    return url, {"cancel_grace": GRACE, "report_unknown_commit_outcomes": unknown}


def play(scenario: dict[str, Any], server: Server) -> tuple[int, BaseException | None]:
    runs = 0

    def steps(target: Any, given: list[dict[str, Any]]) -> None:
        for step in given:
            timeout = TIMEOUT if step.get("timeout") else None
            if "pause" in step:
                assert server.ended.wait(BOUND)
                time.sleep(0.1)
            elif "call" in step:
                getattr(target, step["call"])()
            elif "query" in step:
                with target.query(step["query"], timeout=timeout) as rows:
                    for _ in rows:
                        if step.get("leave"):
                            break
            else:
                with contextlib.suppress(mnemic.MnemicError) if step.get("catch") else contextlib.nullcontext():
                    target.execute(step["execute"], timeout=timeout)

    def work(transaction: mnemic.Transaction) -> None:
        nonlocal runs
        runs += 1
        steps(transaction, run["transaction"])

    run = scenario["run"]
    url, given = options(scenario, server)
    with ConnectionPool(url, **given) as pool:
        try:
            if "transaction" in run:
                pool.run_transaction(work, retry=RetryPolicy(attempts=3, initial_delay=0))
            elif "batch" in run:
                pool.batch(run["batch"], timeout=TIMEOUT if run.get("timeout") else None)
            else:
                steps(pool, [run])
        except mnemic.MnemicError as error:
            return runs, error
    return runs, None


async def play_async(scenario: dict[str, Any], server: Server) -> tuple[int, BaseException | None]:
    runs = 0

    async def steps(target: Any, given: list[dict[str, Any]]) -> None:
        for step in given:
            timeout = TIMEOUT if step.get("timeout") else None
            if "pause" in step:
                assert await asyncio.to_thread(server.ended.wait, BOUND)
                await asyncio.sleep(0.1)
            elif "call" in step:
                await getattr(target, step["call"])()
            elif "query" in step:
                async with await target.query(step["query"], timeout=timeout) as rows:
                    async for _ in rows:
                        if step.get("leave"):
                            break
            else:
                with contextlib.suppress(mnemic.MnemicError) if step.get("catch") else contextlib.nullcontext():
                    await target.execute(step["execute"], timeout=timeout)

    async def work(transaction: mnemic.AsyncTransaction) -> None:
        nonlocal runs
        runs += 1
        await steps(transaction, run["transaction"])

    run = scenario["run"]
    url, given = options(scenario, server)
    async with AsyncConnectionPool(url, **given) as pool:
        try:
            if "transaction" in run:
                await pool.run_transaction(work, retry=RetryPolicy(attempts=3, initial_delay=0))
            elif "batch" in run:
                await pool.batch(run["batch"], timeout=TIMEOUT if run.get("timeout") else None)
            else:
                await steps(pool, [run])
        except mnemic.MnemicError as error:
            return runs, error
    return runs, None


@pytest.mark.parametrize("api", ["blocking", "asyncio"])
@pytest.mark.parametrize("name", SCENARIOS)
def test_the_client_answers_a_scenario_as_every_client_does(name: str, api: str) -> None:
    scenario = SCENARIOS[name]
    server = Server(scenario)
    try:
        if api == "blocking":
            runs, error = play(scenario, server)
        else:
            runs, error = asyncio.run(asyncio.wait_for(play_async(scenario, server), BOUND))
    finally:
        server.close()
    then = scenario["then"]
    outcome = outcome_of(error)
    if then["outcome"].startswith("stopped at ") and isinstance(error, mnemic.BatchError):
        outcome, error = f"stopped at {error.index}, {outcome}", error.error
    if then["outcome"] == "any failure":
        assert error is not None
        outcome = then["outcome"]
    played: dict[str, Any] = {"outcome": outcome, "received": server.received}
    if "runs" in then:
        played["runs"] = runs
    if "transaction" in then:
        played["transaction"] = str(getattr(error, "tx_id", None))
    assert played == then, repr(error)
