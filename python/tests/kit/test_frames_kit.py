# SPDX-License-Identifier: Apache-2.0
"""Every frame of the kit's `frames.json`: client frames build to their bytes, server frames parse to their fields,
and every malformed payload is refused, by its parser and by a connection, which it faults."""

from __future__ import annotations

import struct
import uuid
from collections.abc import Callable
from typing import Any

import pytest

from mnemic.errors import ProtocolError
from mnemic.protocol import frames as f
from mnemic.protocol.events import ConnectionClosed, RequestFailed
from mnemic.protocol.frames import Opcode, RequestOptions
from mnemic.types import DateTime, MqlType, Typed
from support import harness
from support.kit import ANSWERS_OUTCOME, asked_for, client_field, kit_value, load, server_group_json
from support.sessions import declared_read_of, session_parameters_of

KIT = load("frames.json")
CLIENT = [frame for frame in KIT["frames"] if frame["direction"] == "client" and asked_for(frame)]
SERVER = [frame for frame in KIT["frames"] if frame["direction"] == "server" and asked_for(frame)]
MALFORMED: list[dict[str, Any]] = [frame for frame in KIT["malformed"] if asked_for(frame)]


def _ids(entry: dict[str, Any]) -> str:
    return str(entry["name"])


def _build(opcode: int, fields: dict[str, Any]) -> bytes:
    if opcode in (Opcode.CONNECT, Opcode.CONNECT_WITH_SESSION_PARAMETERS):
        parameters = session_parameters_of(fields)
        assert bool(parameters) == (opcode == Opcode.CONNECT_WITH_SESSION_PARAMETERS)
        return f.encode_connect(
            fields["requestId"],
            fields["dbName"],
            fields["user"],
            fields["password"],
            fields.get("features", 0),
            parameters,
        )
    if opcode == Opcode.RESET_SESSION:
        return f.encode_reset_session(fields["requestId"])
    if opcode == Opcode.CANCEL_REQUEST:
        return f.encode_cancel_request(fields["targetRequestId"])
    if opcode == Opcode.PING:
        return f.encode_ping(bytes.fromhex(fields["payload"]))
    if opcode == Opcode.EXECUTE_MQL:
        options = RequestOptions(
            include_total_count=fields["includeTotalCount"],
            read_sources=fields["readSources"],
            page_offset=fields.get("pageOffset"),
            page_limit=fields.get("pageLimit"),
            report_commit_outcome=bool(fields["flags"] & 0x08),
            tx_id=uuid.UUID(fields["txId"]) if "txId" in fields else None,
            read=declared_read_of(fields),
        )
        assert options.flags == fields["flags"]
        bound = {
            parameter["name"]: Typed(MqlType[parameter["type"]], kit_value(parameter["type"], parameter["value"]))
            for parameter in fields["parameters"]
        }
        return f.encode_execute_mql(fields["requestId"], fields["mql"], bound, options)
    raise AssertionError(f"No client frame {opcode:#04x}")


@pytest.mark.parametrize("entry", CLIENT, ids=_ids)
def test_client_frame_builds_to_its_bytes(entry: dict[str, Any]) -> None:
    body = _build(entry["opcode"], entry["fields"])
    assert body.hex() == entry["payload"]
    assert f.frame(entry["opcode"], body).hex() == entry["frame"]


_PARSERS: dict[int, Callable[[bytes], object]] = {
    Opcode.ERROR: f.parse_error,
    Opcode.RESULT_END: f.parse_result_end,
    Opcode.MQL_OK: f.parse_mql_ok,
    Opcode.PONG: f.parse_pong,
    Opcode.CHANGE_NOTIFICATION: f.parse_change_notification,
    Opcode.SCHEMA_CHANGED: f.parse_schema_changed,
    Opcode.PLUGIN_NOTIFICATION: f.parse_plugin_notification,
    Opcode.SUBSCRIPTION_ENDED: f.parse_subscription_ended,
    Opcode.SESSION_TERMINATED: f.parse_session_terminated,
    Opcode.SESSION_ENDED: f.parse_session_ended,
    Opcode.STATEMENT_ANNOTATIONS: f.parse_statement_annotations,
    Opcode.SERVER_GROUP: f.parse_server_group,
}


def _parse(opcode: int, fields: dict[str, Any], body: bytes, answers: str | None = None) -> object:
    if answers == ANSWERS_OUTCOME:
        return f.parse_error(body, with_outcome=True)
    if opcode == Opcode.OK:
        if "protocolVersion" not in fields:
            return f.parse_reset_ok(body)
        return f.parse_connect_ok(body, with_group="serverGroup" in fields)
    return _PARSERS[opcode](body)


def _decoded(frame_name: str, kit_name: str, expected: Any, actual: Any) -> tuple[Any, Any]:
    """The kit's value and the client's, in one comparable form."""
    if kit_name in ("key", "sourceKey"):
        if expected is None:
            return None, actual
        return kit_value(expected["type"], expected["value"]), actual
    if kit_name in ("affectedCount", "totalCount"):
        return int(expected), actual
    if kit_name == "timestamp":
        assert isinstance(actual, DateTime)
        return int(expected), actual.utc_ticks
    if kit_name in ("txId", "pluginId"):
        return (None if expected is None else uuid.UUID(expected)), actual
    if kit_name in ("payload", "echo"):
        return bytes.fromhex(expected), actual
    if kit_name in ("sessionState", "resultKind", "errorClass", "subscriptionKind"):
        return expected, (None if actual is None else int(actual))
    if kit_name == "serverGroup":
        return expected, server_group_json(actual)
    if kit_name == "annotations":
        return [(value["name"], kit_value(value["type"], value["value"])) for value in expected], list(actual)
    return expected, actual


@pytest.mark.parametrize("entry", SERVER, ids=_ids)
def test_server_frame_parses_to_its_fields(entry: dict[str, Any]) -> None:
    body = bytes.fromhex(entry["payload"])
    assert f.frame(entry["opcode"], body).hex() == entry["frame"]
    parsed = _parse(entry["opcode"], entry["fields"], body, entry.get("answers"))
    frame_name = type(parsed).__name__
    if isinstance(parsed, f.ServerGroup):
        assert server_group_json(parsed) == entry["fields"]
        return
    for kit_name, expected in entry["fields"].items():
        actual = getattr(parsed, client_field(frame_name, kit_name))
        want, got = _decoded(frame_name, kit_name, expected, actual)
        assert got == want, kit_name
    if isinstance(parsed, f.ChangeNotification):
        assert parsed.key_type.name == entry["fields"]["key"]["type"]
        source = entry["fields"]["sourceKey"]
        assert (parsed.source_key_type.name if parsed.source_key_type else None) == (source and source["type"])


def _malformed_parser(entry: dict[str, Any]) -> Callable[[bytes], object]:
    """The parser of a malformed entry: an Ok's by the request it `answers`, which decides its layout."""
    if entry["opcode"] == Opcode.OK:
        if entry["answers"] != "Connect":
            return f.parse_reset_ok
        return lambda body: f.parse_connect_ok(body, with_group="ServerGroup" in entry.get("requires", ()))
    if entry.get("answers") == ANSWERS_OUTCOME:
        return lambda body: f.parse_error(body, with_outcome=True)
    return _PARSERS[entry["opcode"]]


@pytest.mark.parametrize("entry", MALFORMED, ids=_ids)
def test_parser_refuses_malformed_payload(entry: dict[str, Any]) -> None:
    with pytest.raises(ProtocolError):
        _malformed_parser(entry)(bytes.fromhex(entry["payload"]))


def _awaiting(scenario: harness.Scenario, request_id: int) -> None:
    """Bring a connected scenario to where `request_id` is the ExecuteMql awaiting its answer."""
    while True:
        current = scenario.execute()
        scenario.written()
        if current == request_id:
            return
        scenario.server(harness.mql_ok(current))


@pytest.mark.parametrize("entry", MALFORMED, ids=_ids)
def test_malformed_payload_faults_the_connection(entry: dict[str, Any]) -> None:
    scenario = harness.Scenario()
    body = bytes.fromhex(entry["payload"])
    opcode = entry["opcode"]
    if opcode == Opcode.OK and entry["answers"] == "Connect":
        request_id = scenario.connect()
        scenario.written()
    else:
        scenario.connected()
    if opcode == Opcode.OK and entry["answers"] == "ResetSession":
        request_id = scenario.protocol.reset_session()
        scenario.written()
    elif opcode == Opcode.OK:
        pass
    elif opcode in (Opcode.MQL_OK, Opcode.RESULT_END, Opcode.ERROR, Opcode.STATEMENT_ANNOTATIONS):
        request_id = struct.unpack_from("<I", body)[0]
        _awaiting(scenario, request_id)
        if opcode == Opcode.RESULT_END:
            scenario.server(harness.result_schema(request_id, harness.INT32_ID_SCHEMA))
    elif opcode == Opcode.SERVER_GROUP:
        request_id = scenario.execute()
        scenario.written()
    else:
        # Route the subscription the payload names, of the kind its push needs, so the push reaches the routing;
        # an identifier no MqlOk can carry routes another one, and the push is refused on its own.
        name_length = struct.unpack_from("<H", body)[0]
        subscription_id = body[2 : 2 + name_length].decode() if 1 <= name_length <= 255 else "s"
        kind = 3 if opcode == Opcode.PLUGIN_NOTIFICATION else 1
        request_id = scenario.execute("SUBSCRIBE TO [Shop].[Orders]")
        scenario.written()
        scenario.server(harness.mql_ok(request_id, state=0x10, subscription_id=subscription_id, subscription_kind=kind))
        request_id = scenario.execute()
        scenario.written()
    events = scenario.server(f.frame(opcode, body))
    assert isinstance(events[-1], ConnectionClosed)
    assert isinstance(events[-1].error, ProtocolError)
    failed = [event for event in events if isinstance(event, RequestFailed)]
    assert [event.request_id for event in failed] == [request_id]
    assert isinstance(failed[0].error, ProtocolError)
