# SPDX-License-Identifier: Apache-2.0
"""Every case of the kit's `results.json`, offline: the schema decodes to the expected schema, each row to the expected
row, a polymorphic row's envelope to its extension fields, and the whole answer through a connection to its end."""

from __future__ import annotations

from typing import Any

import pytest

from mnemic.errors import ProtocolError
from mnemic.protocol.events import RowReceived, SchemaReceived
from mnemic.protocol.frames import RequestOptions, ResultEnd
from mnemic.protocol.rows import RowDecoder
from mnemic.protocol.schema import decode_result_schema
from support import harness
from support.kit import expected_extensions, expected_rows, load, row_matches, same, schema_json

CASES: list[dict[str, Any]] = load("results.json")["cases"]


def _ids(case: dict[str, Any]) -> str:
    return str(case["name"])


@pytest.mark.parametrize("case", CASES, ids=_ids)
def test_schema_decodes_to_the_expected_schema(case: dict[str, Any]) -> None:
    schema = decode_result_schema(bytes.fromhex(case["schema"]))
    assert schema_json(schema) == case["expected"]["schema"]


@pytest.mark.parametrize("case", CASES, ids=_ids)
def test_rows_decode_to_the_expected_rows(case: dict[str, Any]) -> None:
    schema = decode_result_schema(bytes.fromhex(case["schema"]))
    decoder = RowDecoder(schema)
    rows = [decoder.decode(bytes.fromhex(document)) for document in case["rows"]]
    expected = expected_rows(schema, case["expected"]["rows"])
    assert len(rows) == len(expected)
    for row, want in zip(rows, expected, strict=True):
        assert row_matches(row, want), (row, want)
    if "extensions" in case["expected"]:
        extensions = expected_extensions(schema, case["expected"]["extensions"])
        assert all(same(row.extension, want) for row, want in zip(rows, extensions, strict=True))
    else:
        assert all(row.extension is None for row in rows)


def _options(case: dict[str, Any]) -> RequestOptions:
    options = case["options"]
    return RequestOptions(
        include_total_count=options["includeTotalCount"],
        read_sources=options["readSources"],
        page_offset=options.get("pageOffset"),
        page_limit=options.get("pageLimit"),
    )


@pytest.mark.parametrize("case", CASES, ids=_ids)
def test_answer_streams_through_a_connection(case: dict[str, Any]) -> None:
    scenario = harness.Scenario()
    scenario.connected("Kit")
    request_id = scenario.execute(case["mql"], options=_options(case))
    scenario.written()
    end = case["end"]
    events = scenario.server(
        harness.result_schema(request_id, bytes.fromhex(case["schema"])),
        *(harness.row(request_id, bytes.fromhex(document)) for document in case["rows"]),
        harness.result_end(request_id, outcome=int(end["statementOutcome"]), total=int(end["totalCount"])),
    )
    assert isinstance(events[0], SchemaReceived)
    assert len([event for event in events if isinstance(event, RowReceived)]) == len(case["rows"])
    assert isinstance(events[-1], ResultEnd)
    assert events[-1].total_count == int(end["totalCount"])
    assert events[-1].statement_outcome is end["statementOutcome"]
    assert scenario.protocol.pending_requests == 0


MALFORMED: list[dict[str, Any]] = load("results.json")["malformed"]


@pytest.mark.parametrize("entry", MALFORMED, ids=_ids)
def test_decoders_refuse_a_malformed_result(entry: dict[str, Any]) -> None:
    if not entry["rows"]:
        with pytest.raises(ProtocolError):
            decode_result_schema(bytes.fromhex(entry["schema"]))
        return
    decoder = RowDecoder(decode_result_schema(bytes.fromhex(entry["schema"])))
    (document,) = entry["rows"]
    with pytest.raises(ProtocolError):
        decoder.decode(bytes.fromhex(document))
