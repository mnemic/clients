# SPDX-License-Identifier: Apache-2.0
"""The package's surface: its version agrees with its metadata, every name it exports exists, and every blocking class
has an asyncio twin with the same calls."""

from __future__ import annotations

import importlib.metadata
import inspect
import re
import tomllib
from pathlib import Path
from typing import Final

import pytest

import mnemic


def test_version_agrees_with_the_distribution() -> None:
    assert importlib.metadata.version("mnemic") == mnemic.__version__


def test_every_exported_name_exists() -> None:
    missing = [name for name in mnemic.__all__ if not hasattr(mnemic, name)]
    assert missing == []
    assert sorted(mnemic.__all__) == list(mnemic.__all__)


_TWINS: Final = (
    (mnemic.Connection, mnemic.AsyncConnection),
    (mnemic.Rows, mnemic.AsyncRows),
    (mnemic.Transaction, mnemic.AsyncTransaction),
    (mnemic.Subscription, mnemic.AsyncSubscription),
    (mnemic.ConnectionPool, mnemic.AsyncConnectionPool),
    (mnemic.Lease, mnemic.AsyncLease),
)
"""Each blocking class and its asyncio twin."""

_ASYNC_NAMES: Final = {
    "__iter__": "__aiter__",
    "__next__": "__anext__",
    "__enter__": "__aenter__",
    "__exit__": "__aexit__",
}
"""The protocol methods asyncio names its own way."""

_ASYNC_CLOSE: Final = (mnemic.Rows, mnemic.Subscription)
"""The classes whose twin closes with `aclose`, as an asynchronous iterator does."""


def _members(cls: type) -> dict[str, object]:
    return {
        name: value
        for name, value in inspect.getmembers(cls)
        if not name.startswith("_") or name in _ASYNC_NAMES or name in _ASYNC_NAMES.values()
    }


def _parameters(function: object) -> list[tuple[str, object, object]]:
    assert callable(function)
    return [(p.name, p.kind, p.default) for p in inspect.signature(function).parameters.values()]


@pytest.mark.parametrize(("blocking", "twin"), _TWINS, ids=[blocking.__name__ for blocking, _ in _TWINS])
def test_every_blocking_member_has_an_asyncio_twin_that_takes_the_same_arguments(blocking: type, twin: type) -> None:
    """The two APIs stay twins: a call of one exists in the other, awaited, with the same parameters, its defaults
    included, so a capability such as a cancel handle, a rows' `cancel()` or a ping's timeout is never one API's."""
    members, twins = _members(blocking), _members(twin)
    names = {**_ASYNC_NAMES, **({"close": "aclose"} if blocking in _ASYNC_CLOSE else {})}
    differences: list[str] = []
    for name, member in members.items():
        twin_name = names.get(name, name)
        if twin_name not in twins:
            differences.append(f"{blocking.__name__}.{name} has no twin {twin.__name__}.{twin_name}")
        elif callable(member) and not isinstance(member, type) and _parameters(member) != _parameters(twins[twin_name]):
            differences.append(f"{blocking.__name__}.{name} and {twin.__name__}.{twin_name} take other arguments")
    twin_names = {names.get(name, name) for name in members}
    differences.extend(f"{twin.__name__}.{name} has no blocking twin" for name in twins if name not in twin_names)
    assert differences == []


def test_the_build_backend_is_pinned_by_version_and_by_the_hash_of_each_of_its_files() -> None:
    root = Path(__file__).parents[2]
    (required,) = tomllib.loads((root / "pyproject.toml").read_text("utf-8"))["build-system"]["requires"]
    lines = (root / "build-constraints.txt").read_text("utf-8").splitlines()
    pinned, *hashes = [line.rstrip(" \\").strip() for line in lines if not line.startswith("#")]
    assert re.fullmatch(r"uv_build==\d+\.\d+\.\d+", required)
    assert pinned == required
    assert hashes
    assert all(re.fullmatch(r"--hash=sha256:[0-9a-f]{64}", line) for line in hashes)
