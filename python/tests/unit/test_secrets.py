# SPDX-License-Identifier: Apache-2.0
"""No view of what the client holds shows a password: not a representation, a dataclass turned into a dictionary, a
copy, the attributes a debugger lists, a pickle or a traceback that prints the variables of its frames."""

from __future__ import annotations

import asyncio
import copy
import dataclasses
import pickle
import traceback
from collections.abc import Callable
from pathlib import Path
from typing import Any, Final

import pytest

import mnemic
from mnemic._options import ConnectOptions, address_of
from mnemic._secret import Secret
from support.fake_server import FakeServer

PASSWORD: Final = "correct-horse"
"""No test holds it in a variable of its own frame, whose traceback would show it."""


def _views(value: object) -> list[str]:
    """What the ways to look at a value print."""
    views = [repr(value), str(value), f"{value}", repr(copy.copy(value)), repr(copy.deepcopy(value))]
    if dataclasses.is_dataclass(value) and not isinstance(value, type):
        views += [repr(dataclasses.asdict(value)), repr(dataclasses.astuple(value))]
    views += [repr(vars(value))] if hasattr(value, "__dict__") else []
    names = [name for cls in type(value).__mro__ for name in getattr(cls, "__slots__", ())]
    return views + [repr(getattr(value, name, None)) for name in names]


def _options() -> ConnectOptions:
    address = address_of(Secret(f"tcps://app:{PASSWORD}@db.example.com/shop"), None, None, None)
    return ConnectOptions(address, _tls())


def _tls() -> mnemic.TlsOptions:
    return mnemic.TlsOptions(client_certificate="c.pem", client_key="k.pem", client_key_password=PASSWORD)


@pytest.mark.parametrize(
    "make",
    [
        pytest.param(lambda: Secret(PASSWORD), id="secret"),
        pytest.param(lambda: Secret(PASSWORD.encode()), id="secret-of-bytes"),
        pytest.param(_tls, id="tls-options"),
        pytest.param(_options, id="connect-options"),
        pytest.param(lambda: _options().address, id="address"),
        pytest.param(lambda: _options().tls_options, id="trust"),
    ],
)
def test_no_view_of_the_options_shows_a_password(make: Callable[[], object]) -> None:
    value = make()
    assert [view for view in _views(value) if PASSWORD in view] == []


def test_a_password_goes_on_through_a_copy_and_a_replacement() -> None:
    options = _options()
    for held in (copy.copy(options), copy.deepcopy(options), dataclasses.replace(options, cancel_grace=1.0)):
        assert held.address.password == Secret(PASSWORD)
        assert held.tls_options.client_key_password == Secret(PASSWORD)
    assert Secret(Secret(PASSWORD)).reveal() == PASSWORD
    assert Secret(PASSWORD) != Secret(PASSWORD + "s")
    assert (Secret(PASSWORD) == PASSWORD) is False
    assert hash(Secret(PASSWORD)) == hash(Secret(PASSWORD))
    assert (bool(Secret("")), bool(Secret("p"))) == (False, True)


@pytest.mark.parametrize("make", [_tls, _options, lambda: Secret(PASSWORD)], ids=["tls", "options", "secret"])
def test_a_password_is_not_pickled(make: Callable[[], object]) -> None:
    """Refused rather than left out, which would connect without it where the options are read again."""
    with pytest.raises(TypeError, match="password is not pickled"):
        pickle.dumps(make())


def test_options_without_a_password_are_pickled() -> None:
    options = mnemic.TlsOptions(ca_file="ca.pem", client_certificate="c.pem")
    assert pickle.loads(pickle.dumps(options)) == options


@pytest.mark.parametrize("kind", [mnemic.ConnectionPool, mnemic.AsyncConnectionPool])
def test_no_view_of_a_pool_shows_a_password(kind: Callable[..., Any]) -> None:
    pool = kind(f"tcps://app:{PASSWORD}@db.example.com/shop", tls=_tls())
    assert PASSWORD not in repr(pool)
    for name, value in vars(pool).items():
        assert PASSWORD not in repr(value), name
        if dataclasses.is_dataclass(value) and not isinstance(value, type):
            assert PASSWORD not in repr(dataclasses.asdict(value)), name


# A traceback that prints the variables of its frames, as an error reporter's does


def _shown(error: BaseException) -> str:
    """The traceback of an error and of those behind it with the variables of every frame but the test's own."""
    held = traceback.TracebackException.from_exception(error, capture_locals=True)
    return "".join(held.format())


def _closed_port() -> int:
    with FakeServer(lambda peer: None) as server:
        port: int = server.port
        with pytest.raises(mnemic.MnemicError):
            mnemic.connect(f"tcp://127.0.0.1:{port}/shop", connect_timeout=5.0)
    return port


async def _open_async(url: Callable[[], str], **options: Any) -> None:
    await mnemic.AsyncConnection.connect(url(), **options)


async def _acquire_async(url: Callable[[], str], **options: Any) -> None:
    async with mnemic.AsyncConnectionPool(url(), **options) as pool:
        await pool.acquire()


def _acquire(url: Callable[[], str], **options: Any) -> None:
    with mnemic.ConnectionPool(url(), **options) as pool:
        pool.acquire()


_WAYS: Final[dict[str, Callable[..., Any]]] = {
    "connect": lambda url, **options: mnemic.connect(url(), **options),
    "connection": lambda url, **options: mnemic.Connection.connect(url(), **options),
    "pool": _acquire,
    "asyncio": lambda url, **options: asyncio.run(_open_async(url, **options)),
    "asyncio-pool": lambda url, **options: asyncio.run(_acquire_async(url, **options)),
}


@pytest.mark.parametrize("way", _WAYS.values(), ids=_WAYS)
@pytest.mark.parametrize(
    ("make", "options"),
    [
        pytest.param(lambda port: f"tcp://app:{PASSWORD}@127.0.0.1:{port}/shop", {}, id="nobody-listens"),
        pytest.param(lambda port: f"tcp://app:{PASSWORD}@127.0.0.1:{port}/shop?x=1", {}, id="refused-url"),
        pytest.param(lambda port: f"tcp://app:{PASSWORD}%ff@127.0.0.1:{port}/shop", {}, id="no-utf-8"),
        pytest.param(lambda port: f"tcp://app@127.0.0.1:{port}/shop", {"password": 1}, id="no-text"),
        pytest.param(lambda port: f"tcp://app:{PASSWORD}@127.0.0.1:{port}/shop", {"cancel_grace": 0}, id="bad-option"),
        pytest.param(lambda port: f"tcp://app:{PASSWORD * 1300}@127.0.0.1:{port}/shop", {}, id="too-long"),
    ],
)
def test_no_traceback_shows_the_password(
    way: Callable[..., Any], make: Callable[[int], str], options: dict[str, Any]
) -> None:
    port = _closed_port()
    with pytest.raises((mnemic.MnemicError, ValueError, TypeError)) as failed:
        way(lambda: make(port), **options)
    assert PASSWORD not in _shown(failed.value)


@pytest.mark.parametrize("way", _WAYS.values(), ids=_WAYS)
def test_no_traceback_of_a_connection_cut_during_its_connect_shows_the_password(way: Callable[..., Any]) -> None:
    def cut(peer: Any) -> None:
        peer.frame()

    with FakeServer(cut) as server, pytest.raises(mnemic.MnemicError) as failed:
        way(lambda: f"tcp://app:{PASSWORD}@127.0.0.1:{server.port}/shop")
    assert PASSWORD not in _shown(failed.value)


def test_no_traceback_of_refused_tls_options_shows_the_key_password() -> None:
    with pytest.raises(ValueError, match="client_certificate") as failed:
        mnemic.TlsOptions(client_key="k.pem", client_key_password="".join(PASSWORD))
    assert PASSWORD not in _shown(failed.value).replace("PASSWORD", "")


def test_no_traceback_of_a_key_that_cannot_be_read_shows_its_password(tmp_path: Path) -> None:
    pem = tmp_path / "client.pem"
    pem.write_text("no certificate")
    tls = mnemic.TlsOptions(client_certificate=pem, client_key=pem, client_key_password=PASSWORD)
    for way in _WAYS.values():
        with pytest.raises(OSError, match="PEM") as failed:
            way(lambda: "tcps://app@127.0.0.1:1/shop", tls=tls)
        assert PASSWORD not in _shown(failed.value)
