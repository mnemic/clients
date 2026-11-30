# SPDX-License-Identifier: Apache-2.0
"""Integration fixtures: the servers the environment names, and databases created for one run and dropped after it.

The tests run only with `-m integration`, and fail, never skip, when `MNEMIC_TEST_URL`, `MNEMIC_TEST_TLS_URL` or
`MNEMIC_TEST_TLS_FINGERPRINT` is missing.
"""

from __future__ import annotations

import os
from collections.abc import Iterator
from pathlib import Path

import pytest

import mnemic
from support.kit import load
from support.server import unique_name, with_database

_HERE = Path(__file__).resolve().parent


def pytest_collection_modifyitems(config: pytest.Config, items: list[pytest.Item]) -> None:
    for item in items:
        if _HERE in item.path.parents:
            item.add_marker(pytest.mark.integration)


def _environment(name: str) -> str:
    value = os.environ.get(name, "").strip()
    if not value:
        pytest.fail(f"{name} is not set: the integration tests need a running Mnemic server (see python/AGENTS.md).")
    return value


@pytest.fixture(scope="session")
def server_url() -> str:
    """A `tcp://` URL of a plaintext server, without a database segment, whose user may create databases."""
    return _environment("MNEMIC_TEST_URL")


@pytest.fixture(scope="session")
def tls_url() -> str:
    """A `tcps://` URL of a TLS server with a self-signed certificate, without a database segment."""
    return _environment("MNEMIC_TEST_TLS_URL")


@pytest.fixture(scope="session")
def tls_fingerprint() -> str:
    """The fingerprint of that server's certificate, the SHA-256 of its public key, as its startup log prints it."""
    return _environment("MNEMIC_TEST_TLS_FINGERPRINT")


def _created(url: str, db_name: str, tls: mnemic.TlsOptions | None = None) -> None:
    with mnemic.connect(with_database(url, ""), tls=tls) as server:
        server.execute(f"CREATE DATABASE [{db_name}]")


def _dropped(url: str, db_name: str, tls: mnemic.TlsOptions | None = None) -> None:
    with mnemic.connect(with_database(url, ""), tls=tls) as server:
        server.execute(f"DROP DATABASE [{db_name}]")


@pytest.fixture
def database(server_url: str) -> Iterator[str]:
    """A fresh, empty database on the plaintext server, dropped when the test ends."""
    db_name = unique_name("py")
    _created(server_url, db_name)
    try:
        yield db_name
    finally:
        _dropped(server_url, db_name)


@pytest.fixture(scope="module")
def kit_database(server_url: str) -> Iterator[str]:
    """A fresh database holding what the kit's `results.json` setup creates."""
    db_name = unique_name("py_kit")
    _created(server_url, db_name)
    try:
        with mnemic.connect(with_database(server_url, db_name)) as connection:
            for statement in load("results.json")["setup"]:
                connection.execute(statement)
        yield db_name
    finally:
        _dropped(server_url, db_name)
