# SPDX-License-Identifier: Apache-2.0
"""Both transports against a scripted server: the handshake, streamed rows, refusals, faults and the end of stream."""

from __future__ import annotations

import asyncio
import gc
import pathlib
import socket
import struct
import time
from collections.abc import Callable
from typing import Any

import pytest

import mnemic
from mnemic._tls import build_context
from mnemic.protocol.frames import Opcode, frame
from support import harness
from support.fake_server import FakeServer, Peer


def _connected(peer: Peer) -> None:
    peer.send(harness.connect_ok(peer.request_id(), server_version="9.9.9"))


def _answers_with_rows(peer: Peer) -> None:
    _connected(peer)
    request_id = peer.request_id()
    peer.send(
        harness.result_schema(request_id, harness.INT32_ID_SCHEMA),
        *(harness.row(request_id, harness.int32_row(value)) for value in range(1, 4)),
        harness.result_end(request_id, outcome=1),
    )
    peer.end()


def _refuses_the_connect(peer: Peer) -> None:
    peer.send(harness.error(peer.request_id(), "AUTHENTICATION_FAILED", message="Authentication failed."))
    peer.end()


def _ends_mid_answer(peer: Peer) -> None:
    _connected(peer)
    request_id = peer.request_id()
    peer.send(harness.result_schema(request_id, harness.INT32_ID_SCHEMA), harness.row(request_id, harness.int32_row(1)))
    peer.end()


def _sends_a_malformed_frame(peer: Peer) -> None:
    _connected(peer)
    peer.request_id()
    peer.send(frame(Opcode.SCHEMA_CHANGED, b"\x01"))
    peer.end()


def _terminates(peer: Peer) -> None:
    _connected(peer)
    peer.request_id()
    peer.send(harness.session_terminated("The database was dropped."))
    peer.end()


def _silent(peer: Peer) -> None:
    peer.listen()


def _sync(script: Callable[[Peer], None], work: Callable[[mnemic.Connection], Any]) -> Any:
    with FakeServer(script) as server, mnemic.connect(server.url, heartbeat_interval=None) as connection:
        return work(connection)


def _async(script: Callable[[Peer], None], work: Callable[[mnemic.AsyncConnection], Any]) -> Any:
    async def run() -> Any:
        with FakeServer(script) as server:
            async with await mnemic.AsyncConnection.connect(server.url, heartbeat_interval=None) as connection:
                return await work(connection)

    return asyncio.run(run())


def test_sync_connection_streams_rows() -> None:
    def work(connection: mnemic.Connection) -> tuple[list[object], mnemic.Outcome | None, str | None]:
        with connection.query("FROM [Shop].[Orders]") as rows:
            values = [row["Id"] for row in rows]
        return values, rows.outcome, connection.server_version

    values, outcome, version = _sync(_answers_with_rows, work)
    assert values == [1, 2, 3]
    assert outcome is not None
    assert (outcome.row_count, outcome.statement_outcome) == (3, True)
    assert version == "9.9.9"


def test_async_connection_streams_rows() -> None:
    async def work(connection: mnemic.AsyncConnection) -> list[int]:
        async with await connection.query("FROM [Shop].[Orders]") as rows:
            return [row["Id"] async for row in rows]

    assert _async(_answers_with_rows, work) == [1, 2, 3]


def test_refused_connect_raises_its_error() -> None:
    with FakeServer(_refuses_the_connect) as server, pytest.raises(mnemic.UserError, match="AUTHENTICATION_FAILED"):
        mnemic.connect(server.url)

    async def run() -> None:
        with FakeServer(_refuses_the_connect) as server:
            await mnemic.AsyncConnection.connect(server.url)

    with pytest.raises(mnemic.UserError, match="AUTHENTICATION_FAILED"):
        asyncio.run(run())


def test_resolving_and_connecting_share_one_bound(monkeypatch: pytest.MonkeyPatch) -> None:
    real = socket.getaddrinfo

    def slow(*arguments: Any, **keywords: Any) -> Any:
        time.sleep(2)
        return real(*arguments, **keywords)

    monkeypatch.setattr(socket, "getaddrinfo", slow)
    url = "tcp://app:secret@resolves.slowly.invalid:1/shop"

    started = time.monotonic()
    with pytest.raises(mnemic.ConnectionFailedError) as failed:
        mnemic.connect(url, connect_timeout=0.2)
    assert time.monotonic() - started < 1.5
    assert isinstance(failed.value.__cause__, TimeoutError)

    async def open_async() -> tuple[float, BaseException]:
        # Timed inside the loop: closing the loop waits for the resolver's thread, which the client stopped awaiting.
        started = time.monotonic()
        with pytest.raises(mnemic.ConnectionFailedError) as failed:
            await mnemic.AsyncConnection.connect(url, connect_timeout=0.2)
        return time.monotonic() - started, failed.value

    elapsed, error = asyncio.run(open_async())
    assert elapsed < 1.5
    assert isinstance(error.__cause__, TimeoutError)


@pytest.mark.parametrize("host", ["a..b.invalid", "x" * 64 + ".invalid"], ids=["empty-label", "label-over-63"])
@pytest.mark.parametrize("connect_timeout", [None, 0.5], ids=["unbounded", "bounded"])
def test_a_host_the_resolver_cannot_encode_fails_the_connection(host: str, connect_timeout: float | None) -> None:
    """A host name the URL grammar accepts but the resolver's IDNA encoding refuses, with an empty label or a label
    longer than 63 characters, resolves to no address: opening the connection fails with `ConnectionFailedError`, the
    resolver's `UnicodeError` its cause, through both APIs, whether the name is resolved on a thread of its own or
    not."""
    url = f"tcp://app:secret@{host}:1/shop"
    with pytest.raises(mnemic.ConnectionFailedError) as failed:
        mnemic.connect(url, connect_timeout=connect_timeout)
    assert isinstance(failed.value.__cause__, UnicodeError)

    async def open_async() -> BaseException:
        with pytest.raises(mnemic.ConnectionFailedError) as failed:
            await mnemic.AsyncConnection.connect(url, connect_timeout=connect_timeout)
        return failed.value

    assert isinstance(asyncio.run(open_async()).__cause__, UnicodeError)


@pytest.mark.parametrize("tls", [False, True], ids=["connect-answer", "tls-handshake"])
def test_an_unanswered_open_fails_within_its_own_bound(tls: bool) -> None:
    def open_sync(url: str, options: dict[str, Any]) -> None:
        mnemic.connect(url, heartbeat_interval=None, **options).close()

    def open_async(url: str, options: dict[str, Any]) -> None:
        async def run() -> None:
            await (await mnemic.AsyncConnection.connect(url, heartbeat_interval=None, **options)).close()

        asyncio.run(run())

    # Each bound is its own: a TCP bound of minutes stretches neither the handshake nor the Connect answer.
    options: dict[str, Any] = (
        {"tls": mnemic.TlsOptions(handshake_timeout=0.2), "connect_timeout": 300.0}
        if tls
        else {"connect_answer_timeout": 0.2, "connect_timeout": 300.0}
    )
    for opener in (open_sync, open_async):
        with FakeServer(_silent) as server:
            url = server.url.replace("tcp://", "tcps://") if tls else server.url
            started = time.monotonic()
            with pytest.raises(mnemic.ConnectionFailedError, match="TLS handshake" if tls else "Connect") as failed:
                opener(url, options)
            assert time.monotonic() - started < 3
            assert isinstance(failed.value.__cause__, TimeoutError)


def test_end_of_stream_mid_answer_leaves_the_outcome_unknown() -> None:
    def work(connection: mnemic.Connection) -> None:
        rows = connection.query("FROM [Shop].[Orders]")
        assert next(rows)["Id"] == 1
        with pytest.raises(mnemic.ConnectionLostError):
            next(rows)
        assert connection.closed
        with pytest.raises(mnemic.InterfaceError, match="closed"):
            connection.execute("FROM [Shop].[Orders]")

    _sync(_ends_mid_answer, work)

    async def async_work(connection: mnemic.AsyncConnection) -> None:
        rows = await connection.query("FROM [Shop].[Orders]")
        assert (await rows.__anext__())["Id"] == 1
        with pytest.raises(mnemic.ConnectionLostError):
            await rows.__anext__()
        assert connection.closed

    _async(_ends_mid_answer, async_work)


def test_malformed_frame_faults_the_connection() -> None:
    def work(connection: mnemic.Connection) -> None:
        with pytest.raises(mnemic.ProtocolError, match="SchemaChanged"):
            connection.execute("FROM [Shop].[Orders]")
        assert connection.closed

    _sync(_sends_a_malformed_frame, work)

    async def async_work(connection: mnemic.AsyncConnection) -> None:
        with pytest.raises(mnemic.ProtocolError, match="SchemaChanged"):
            await connection.execute("FROM [Shop].[Orders]")

    _async(_sends_a_malformed_frame, async_work)


def test_session_terminated_fails_the_request_with_its_notice() -> None:
    def work(connection: mnemic.Connection) -> None:
        with pytest.raises(mnemic.SessionTerminatedError, match="dropped"):
            connection.execute("FROM [Shop].[Orders]")
        with pytest.raises(mnemic.SessionTerminatedError):
            connection.execute("FROM [Shop].[Orders]")

    _sync(_terminates, work)

    async def async_work(connection: mnemic.AsyncConnection) -> None:
        with pytest.raises(mnemic.SessionTerminatedError, match="dropped"):
            await connection.execute("FROM [Shop].[Orders]")

    _async(_terminates, async_work)


def test_tls_options_need_a_tls_url() -> None:
    with pytest.raises(ValueError, match="tcps"):
        mnemic.connect("tcp://a:b@127.0.0.1:1/db", tls=mnemic.TlsOptions(fingerprint="00" * 32))


def _abandoned_then_answered(peer: Peer) -> None:
    _connected(peer)
    first = peer.request_id()
    peer.send(harness.result_schema(first, harness.INT32_ID_SCHEMA), harness.row(first, harness.int32_row(1)))
    opcode, body = peer.frame()
    assert (opcode, struct.unpack_from("<I", body)[0]) == (Opcode.CANCEL_REQUEST, first)
    second = peer.request_id()
    peer.send(
        harness.row(first, harness.int32_row(2)),
        harness.result_end(first),
        harness.mql_ok(second, kind=1, count=4),
    )
    peer.end()


def test_result_dropped_unread_is_cancelled_and_its_rows_discarded() -> None:
    def work(connection: mnemic.Connection) -> mnemic.Outcome:
        rows = connection.query("FROM [Shop].[Orders]")
        del rows
        gc.collect()
        return connection.execute("DELETE FROM [Shop].[Orders]")

    outcome = _sync(_abandoned_then_answered, work)
    assert (outcome.kind, outcome.affected_count) == (mnemic.OutcomeKind.AFFECTED, 4)

    async def async_work(connection: mnemic.AsyncConnection) -> mnemic.Outcome:
        rows = await connection.query("FROM [Shop].[Orders]")
        del rows
        gc.collect()
        return await connection.execute("DELETE FROM [Shop].[Orders]")

    outcome = _async(_abandoned_then_answered, async_work)
    assert outcome.affected_count == 4


def test_client_certificate_is_loaded_for_mutual_tls(tmp_path: pathlib.Path) -> None:
    missing = tmp_path / "client.pem"
    with pytest.raises(FileNotFoundError):
        build_context(mnemic.TlsOptions(client_certificate=missing))
    with pytest.raises(ValueError, match="client_certificate"):
        mnemic.TlsOptions(client_key=missing)
