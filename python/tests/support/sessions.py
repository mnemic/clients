# SPDX-License-Identifier: Apache-2.0
"""Replaying the kit's `sessions.json` scenarios through the protocol core, one `ClientProtocol` per connection.

Each `send` step issues the command its fields describe and checks the bytes the core writes; each `receive` step
feeds the core the bytes; each `close` step ends a side. After every such step the outcomes the core's events amount
to, by the conformance page's outcome table and the cancellation table of the requests page, are compared with the
`expect` steps that follow it, in any order. The kit's field names meet the client's here and in `support.kit`.
"""

from __future__ import annotations

import uuid
from dataclasses import dataclass, field
from typing import Any

from mnemic.errors import ConnectionLostError, InterfaceError, ProtocolError, ServerError, answers_cancellation
from mnemic.protocol.connect import SessionParameter
from mnemic.protocol.connection import ClientProtocol
from mnemic.protocol.events import ConnectionClosed, ConnectRepeated, RequestFailed, RowReceived, SchemaReceived
from mnemic.protocol.frames import (
    ChangeNotification,
    ConnectOk,
    DeclaredRead,
    ErrorFrame,
    MqlOk,
    Opcode,
    PluginNotification,
    Pong,
    RequestOptions,
    ResetOk,
    ResultEnd,
    SchemaChanged,
    ServerGroup,
    SessionEnded,
    SessionTerminated,
    StatementAnnotations,
    SubscriptionEnded,
)
from mnemic.protocol.rows import Row
from mnemic.protocol.schema import ResultSchema
from mnemic.types import MqlType, Typed
from support.kit import expected_rows, kit_value, load, row_matches, same, server_group_json

SESSIONS: dict[str, Any] = load("sessions.json")
SCENARIOS: list[dict[str, Any]] = SESSIONS["scenarios"]
NOT_ISSUED: list[tuple[str, int]] = []
"""The send steps of replayed scenarios that the client's API never issues, by scenario and step."""


def has_raw_step(scenario: dict[str, Any]) -> bool:
    return any(step.get("raw") for step in scenario["steps"])


def options_of(fields: dict[str, Any]) -> RequestOptions:
    return RequestOptions(
        include_total_count=fields["includeTotalCount"],
        read_sources=fields["readSources"],
        page_offset=fields.get("pageOffset"),
        page_limit=fields.get("pageLimit"),
        report_commit_outcome=bool(fields["flags"] & 0x08),
        tx_id=uuid.UUID(fields["txId"]) if fields.get("txId") else None,
        read=declared_read_of(fields),
    )


def declared_read_of(fields: dict[str, Any]) -> DeclaredRead | None:
    """What an ExecuteMql's fields say of a declared read, or `None` when it declares none."""
    if "maxStalenessMs" not in fields:
        return None
    position = int(fields["minPosition"])
    return DeclaredRead(fields["maxStalenessMs"], None if position == -1 else position)


def session_parameters_of(fields: dict[str, Any]) -> list[SessionParameter]:
    """The session parameters a Connect's fields give, in the other order, since the frame orders them by name."""
    return [
        SessionParameter(entry["name"], entry["value"], optional=entry["flags"] == 1)
        for entry in reversed(fields.get("parameters", []))
    ]


def parameters_of(fields: dict[str, Any]) -> dict[str, object]:
    return {
        parameter["name"]: Typed(MqlType[parameter["type"]], kit_value(parameter["type"], parameter["value"]))
        for parameter in fields["parameters"]
    }


@dataclass
class _Request:
    kind: str
    cancelled: bool = False
    schema: ResultSchema | None = None
    rows: list[Row] = field(default_factory=list)


@dataclass
class Connection:
    """One connection of a scenario: its core and what it knows about the requests it sent."""

    core: ClientProtocol = field(default_factory=ClientProtocol)
    requests: dict[int, _Request] = field(default_factory=dict)
    closed_here: bool = False
    ended: bool = False
    annotations: dict[int, dict[str, Any]] = field(default_factory=dict)
    """The values of a StatementAnnotations, until the answer it came before."""
    repeated: bool = False
    """Whether the core sent a Connect on its own in place of a refused one."""

    def send(self, fields: dict[str, Any], opcode: int) -> bool:
        """Issue the command a `send` step describes; whether the client's API issues such a frame at all."""
        core = self.core
        if opcode in (Opcode.CONNECT, Opcode.CONNECT_WITH_SESSION_PARAMETERS):
            request_id = core.connect(
                fields["dbName"],
                fields["user"],
                fields["password"],
                fields.get("features", 0),
                session_parameters_of(fields),
            )
            self.requests[request_id] = _Request("connect")
        elif opcode == Opcode.RESET_SESSION:
            self.requests[core.reset_session()] = _Request("reset")
        elif opcode == Opcode.CANCEL_REQUEST:
            target = fields["targetRequestId"]
            if not core.cancel(target):
                # The client never cancels a request that awaits no answer, so its API cannot issue this frame.
                return False
            self.requests[target].cancelled = True
        elif opcode == Opcode.PING:
            core.ping(bytes.fromhex(fields["payload"]))
        elif opcode == Opcode.EXECUTE_MQL:
            request_id = core.execute(fields["mql"], parameters_of(fields), options_of(fields))
            self.requests[request_id] = _Request("execute")
        else:
            raise AssertionError(f"No client frame {opcode:#04x}")
        if "requestId" in fields and opcode != Opcode.CANCEL_REQUEST:
            assert max(self.requests) == fields["requestId"], "The core chose another request identifier."
        return True

    def outcomes(self, events: list[object]) -> list[dict[str, Any]]:
        """The outcomes a step's events amount to."""
        reached: list[dict[str, Any]] = []
        for event in events:
            if isinstance(event, ConnectRepeated):
                self.repeated = True
                self.requests[event.repeated_as] = self.requests[event.request_id]
                continue
            if isinstance(event, StatementAnnotations):
                self.annotations[event.request_id] = {
                    name: {"type": _ANNOTATION_TYPES[type(value)], "value": str(value) if type(value) is int else value}
                    for name, value in event.annotations
                }
                continue
            outcome = self._outcome(event)
            if outcome is not None and "sessionState" in outcome and outcome["answer"] in self.annotations:
                outcome["annotations"] = self.annotations.pop(outcome["answer"])
            if outcome is not None and not self.closed_here:
                reached.append(outcome)
        return reached

    def _outcome(self, event: object) -> dict[str, Any] | None:
        if isinstance(event, ConnectOk):
            connected: dict[str, Any] = {
                "answer": event.request_id,
                "result": "connected",
                "schemaLevel": event.schema_level,
                "serverVersion": event.server_version,
            }
            if event.server_group is not None:
                connected["serverGroup"] = server_group_json(event.server_group)
            return connected
        if isinstance(event, ServerGroup):
            return {"pushed": "ServerGroup", **server_group_json(event)}
        if isinstance(event, ResetOk):
            return {"answer": event.request_id, "result": "reset", "schemaLevel": event.schema_level}
        if isinstance(event, SchemaReceived):
            self.requests[event.request_id].schema = event.schema
            return None
        if isinstance(event, RowReceived):
            self.requests[event.request_id].rows.append(event.row)
            return None
        if isinstance(event, ResultEnd):
            request = self.requests[event.request_id]
            if request.cancelled and not event.statement_outcome:
                return {"answer": event.request_id, "result": "cancelled", "sessionState": int(event.session_state)}
            outcome: dict[str, Any] = {
                "answer": event.request_id,
                "result": "rows",
                "sessionState": int(event.session_state),
                "rows": (request.schema, request.rows),
            }
            if event.total_count != -1:
                outcome["totalCount"] = str(event.total_count)
            return outcome
        if isinstance(event, MqlOk):
            ok: dict[str, Any] = {
                "answer": event.request_id,
                "result": "ok",
                "sessionState": int(event.session_state),
                "resultKind": int(event.result_kind),
                "affectedCount": str(event.affected_count),
            }
            if event.tx_id is not None:
                ok["txId"] = str(event.tx_id)
            if event.subscription_id is not None:
                assert event.subscription_kind is not None
                ok["subscriptionId"] = event.subscription_id
                ok["subscriptionKind"] = int(event.subscription_kind)
            return ok
        if isinstance(event, ErrorFrame):
            request = self.requests[event.request_id]
            if request.cancelled and answers_cancellation(event.to_exception()):
                return {"answer": event.request_id, "result": "cancelled", "sessionState": int(event.session_state)}
            return {
                "answer": event.request_id,
                "result": "error",
                "sessionState": int(event.session_state),
                "errorClass": int(event.error_class),
                "code": event.code,
            }
        if isinstance(event, RequestFailed):
            error = event.error
            if isinstance(error, ServerError):
                return {
                    "answer": event.request_id,
                    "result": "error",
                    "errorClass": int(error.error_class),
                    "code": error.code,
                }
            return {"answer": event.request_id, "result": "unknown"}
        if isinstance(event, Pong):
            return {"pong": event.echo.hex()}
        if isinstance(event, ChangeNotification):
            return {
                "pushed": "ChangeNotification",
                "subscriptionId": event.subscription_id,
                "collection": event.collection,
                "key": (event.key_type, event.key),
                "changeType": str(event.change_type),
                "timestamp": str(event.timestamp.utc_ticks),
                "sourceCollection": event.source_collection,
                "sourceKey": None if event.source_key_type is None else (event.source_key_type, event.source_key),
            }
        if isinstance(event, PluginNotification):
            return {
                "pushed": "PluginNotification",
                "subscriptionId": event.subscription_id,
                "pluginId": str(event.plugin_id),
                "channel": event.channel,
                "payload": event.payload.hex(),
            }
        if isinstance(event, SubscriptionEnded):
            return {
                "pushed": "SubscriptionEnded",
                "subscriptionId": event.subscription_id,
                "errorClass": int(event.error_class),
                "code": event.code,
            }
        if isinstance(event, SchemaChanged):
            return {"pushed": "SchemaChanged", "schemaLevel": event.schema_level}
        if isinstance(event, SessionTerminated):
            self.ended = True
            return {"terminated": True, "errorClass": int(event.error_class), "code": event.code}
        if isinstance(event, SessionEnded):
            self.ended = True
            return {
                "terminated": True,
                "errorClass": int(event.error_class),
                "code": event.code,
                "reason": event.reason,
            }
        if isinstance(event, ConnectionClosed):
            if isinstance(event.error, ProtocolError):
                self.ended = True
                return {"fault": True}
            if isinstance(event.error, InterfaceError) and not self.closed_here:
                # The client ended its side on its own, as after a failed ResetSession.
                self.ended = True
                return {"closes": True}
            if isinstance(event.error, ConnectionLostError) and not self.ended:
                self.ended = True
                return {"closed": True}
            return None
        return None


_ANNOTATION_TYPES = {str: "STRING", int: "INT64", bool: "BOOL"}


def _key_matches(expected: Any, actual: Any) -> bool:
    if expected is None or actual is None:
        return expected is None and actual is None
    key_type, value = actual
    return bool(key_type.name == expected["type"] and same(value, kit_value(expected["type"], expected["value"])))


def matches(expected: dict[str, Any], actual: dict[str, Any]) -> bool:
    """Whether a reached outcome is the one a scenario expects."""
    if "fault" in expected:
        return "fault" in actual
    if set(expected) != set(actual):
        return False
    for name, want in expected.items():
        got = actual[name]
        if name == "rows":
            schema, rows = got
            if schema is None or len(rows) != len(want):
                return False
            if not all(
                row_matches(row, row_want) for row, row_want in zip(rows, expected_rows(schema, want), strict=True)
            ):
                return False
        elif name in ("key", "sourceKey"):
            if not _key_matches(want, got):
                return False
        elif name == "txId":
            if uuid.UUID(want) != uuid.UUID(got):
                return False
        elif want != got:
            return False
    return True


def compare(name: str, step: int, expected: list[dict[str, Any]], reached: list[dict[str, Any]]) -> None:
    """Every expected outcome is reached and nothing else is, in any order."""
    remaining = list(reached)
    for want in expected:
        found = next((index for index, got in enumerate(remaining) if matches(want, got)), None)
        assert found is not None, f"{name}, step {step}: {want} was not reached; reached {reached}."
        remaining.pop(found)
    assert not remaining, f"{name}, step {step}: reached {remaining} besides {expected}."


def replay(scenario: dict[str, Any]) -> None:
    """Replay one scenario without raw steps through the core, asserting every frame written and every outcome."""
    connections: dict[int, Connection] = {}
    steps: list[dict[str, Any]] = scenario["steps"]
    index = 0
    while index < len(steps):
        step = steps[index]
        connection = connections.setdefault(step.get("connection", 1), Connection())
        events: list[object] = []
        if "send" in step:
            send = step["send"]
            # The Connect the core sent on its own in place of a refused one is the next send step.
            issued = connection.repeated or connection.send(send["fields"], send["opcode"])
            connection.repeated = False
            written = connection.core.data_to_send()
            want = send["frame"] if issued else ""
            assert written.hex() == want, f"{scenario['name']}, step {index}: the frame written"
            if not issued:
                NOT_ISSUED.append((scenario["name"], index))
        elif "receive" in step:
            receive = step["receive"]
            data = bytes.fromhex(receive["frame"] if "frame" in receive else receive["bytes"])
            events = list(connection.core.receive_data(data))
        elif "close" in step:
            if step["close"] == "client":
                connection.closed_here = True
                events = list(connection.core.close())
            else:
                events = list(connection.core.receive_eof())
        else:
            raise AssertionError(f"{scenario['name']}, step {index}: an expect step without a step before it")
        reached = connection.outcomes(events)
        expected = []
        index += 1
        while index < len(steps) and "expect" in steps[index]:
            expected.append(steps[index]["expect"])
            index += 1
        compare(scenario["name"], index - len(expected) - 1, expected, reached)
