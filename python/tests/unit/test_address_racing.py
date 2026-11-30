# SPDX-License-Identifier: Apache-2.0
"""A name's addresses are raced, as RFC 8305 has it, by the blocking client and the asyncio client alike: the families
interleaved, and the next attempt started 250 milliseconds after the last, so an address that never answers holds the
next one back for a moment only, never for the connect timeout."""

from __future__ import annotations

import asyncio
import socket
import time
from typing import Any

import pytest

from mnemic import _sync
from mnemic._url import parse_url

# TEST-NET-1 (RFC 5737): routed, and answered by no host, so a connect to it waits for its timeout.
SILENT = "192.0.2.1"


def _two_addresses(port: int) -> list[tuple[Any, ...]]:
    return [
        (socket.AF_INET, socket.SOCK_STREAM, socket.IPPROTO_TCP, "", (SILENT, port)),
        (socket.AF_INET, socket.SOCK_STREAM, socket.IPPROTO_TCP, "", ("127.0.0.1", port)),
    ]


def test_an_address_that_never_answers_holds_the_next_one_back(monkeypatch: pytest.MonkeyPatch) -> None:
    with socket.create_server(("127.0.0.1", 0)) as listener:
        port = listener.getsockname()[1]
        monkeypatch.setattr(_sync, "_resolve", lambda host, at, timeout: _two_addresses(port))
        address = parse_url(f"tcp://app:secret@db.example:{port}/shop")

        started = time.monotonic()
        sock = _sync._tcp_connect(address, 5.0)
        took = time.monotonic() - started
        try:
            assert sock.getpeername()[:2] == ("127.0.0.1", port)
        finally:
            sock.close()
        assert took < 2.0, f"the answering address waited {took:.2f}s"


def test_the_families_are_interleaved_in_the_first_familys_order() -> None:
    six_a = (socket.AF_INET6, socket.SOCK_STREAM, 6, "", ("::1", 1, 0, 0))
    six_b = (socket.AF_INET6, socket.SOCK_STREAM, 6, "", ("fe80::1", 1, 0, 0))
    four_a = (socket.AF_INET, socket.SOCK_STREAM, 6, "", ("127.0.0.1", 1))
    four_b = (socket.AF_INET, socket.SOCK_STREAM, 6, "", ("127.0.0.2", 1))
    assert _sync._interleave([six_a, six_b, four_a, four_b]) == [six_a, four_a, six_b, four_b]
    assert _sync._interleave([four_a, four_b, six_a]) == [four_a, six_a, four_b]


def test_the_asyncio_client_races_the_addresses_too(monkeypatch: pytest.MonkeyPatch) -> None:
    captured: dict[str, Any] = {}

    async def run() -> None:
        loop = asyncio.get_running_loop()

        async def create_connection(*arguments: Any, **keywords: Any) -> Any:
            captured.update(keywords)
            raise ConnectionRefusedError("refused")

        monkeypatch.setattr(loop, "create_connection", create_connection)
        import mnemic

        with pytest.raises(mnemic.ConnectionFailedError):
            await mnemic.AsyncConnection.connect("tcp://app:secret@127.0.0.1:1/shop")

    asyncio.run(run())
    assert captured.get("happy_eyeballs_delay") == 0.25
    assert captured.get("interleave") == 1
