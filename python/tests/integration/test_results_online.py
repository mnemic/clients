# SPDX-License-Identifier: Apache-2.0
"""The kit's `results.json` online: its setup on a fresh database, then every case through the synchronous and the
asynchronous API, comparing the schema, the rows and the end with the kit's, except the columns a clock writes and
the values the case's `varies` lists, which the run binds to what the server sent."""

from __future__ import annotations

import asyncio
import copy
import json
from typing import Any

import pytest

import mnemic
from mnemic.protocol.rows import Row
from mnemic.protocol.schema import ResultSchema
from support.kit import expected_extensions, expected_rows, kit_value, load, row_matches, same, schema_json
from support.server import with_database

CASES: list[dict[str, Any]] = load("results.json")["cases"]
CLOCK_WRITTEN = frozenset({"Meta.CreatedAt"})
"""The columns the server's clock writes, which an online run cannot reproduce."""


def _ids(case: dict[str, Any]) -> str:
    return str(case["name"])


def _request(case: dict[str, Any]) -> tuple[dict[str, object], mnemic.RequestOptions]:
    parameters: dict[str, object] = {
        parameter["name"]: mnemic.Typed(
            mnemic.MqlType[parameter["type"]], kit_value(parameter["type"], parameter["value"])
        )
        for parameter in case["parameters"]
    }
    options = case["options"]
    return parameters, mnemic.RequestOptions(
        include_total_count=options["includeTotalCount"],
        read_sources=options["readSources"],
        page_offset=options.get("pageOffset"),
        page_limit=options.get("pageLimit"),
    )


def _bound(case: dict[str, Any], live: dict[str, Any]) -> dict[str, Any]:
    """The case's expected schema with each value `varies` lists bound to the server's: a collection's identity.

    A value bound at its first place must come back at every later place that holds the same value in the kit.
    """
    expected: dict[str, Any] = copy.deepcopy(case["expected"]["schema"])
    bindings: dict[str, Any] = {}
    for pointer in case.get("varies", []):
        segments = pointer.split("/")[1:]
        assert segments[:2] == ["expected", "schema"], pointer
        *parents, last = segments[2:]
        kit_parent: Any = expected
        live_parent: Any = live
        for segment in parents:
            index: Any = int(segment) if isinstance(kit_parent, list) else segment
            kit_parent, live_parent = kit_parent[index], live_parent[index]
        key = json.dumps(kit_parent[last], sort_keys=True)
        bindings.setdefault(key, live_parent[last])
        assert live_parent[last] == bindings[key], f"{pointer}: {live_parent[last]!r}, bound to {bindings[key]!r}"
        kit_parent[last] = live_parent[last]
    return expected


def _check(case: dict[str, Any], schema: ResultSchema | None, rows: list[Row], outcome: mnemic.Outcome | None) -> None:
    assert schema is not None
    live = schema_json(schema)
    assert live == _bound(case, live)
    expected = expected_rows(schema, case["expected"]["rows"])
    assert len(rows) == len(expected)
    for row, want in zip(rows, expected, strict=True):
        assert row_matches(row, want, CLOCK_WRITTEN), (row, want)
    if "extensions" in case["expected"]:
        extensions = expected_extensions(schema, case["expected"]["extensions"])
        assert all(same(row.extension, want) for row, want in zip(rows, extensions, strict=True))
    assert outcome is not None
    end = case["end"]
    assert outcome.statement_outcome is end["statementOutcome"]
    total = int(end["totalCount"])
    assert outcome.total_count == (None if total < 0 else total)
    assert outcome.row_count == len(case["rows"])


@pytest.mark.parametrize("case", CASES, ids=_ids)
def test_case_online_synchronously(case: dict[str, Any], server_url: str, kit_database: str) -> None:
    parameters, options = _request(case)
    with mnemic.connect(with_database(server_url, kit_database)) as connection:
        with connection.query(case["mql"], parameters, options=options) as result:
            rows = list(result)
        _check(case, result.schema, rows, result.outcome)


@pytest.mark.parametrize("case", CASES, ids=_ids)
def test_case_online_asynchronously(case: dict[str, Any], server_url: str, kit_database: str) -> None:
    parameters, options = _request(case)

    async def run() -> None:
        async with await mnemic.AsyncConnection.connect(with_database(server_url, kit_database)) as connection:
            async with await connection.query(case["mql"], parameters, options=options) as result:
                rows = [row async for row in result]
            _check(case, result.schema, rows, result.outcome)

    asyncio.run(run())
