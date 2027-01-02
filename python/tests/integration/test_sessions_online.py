# SPDX-License-Identifier: Apache-2.0
"""The kit's server scenarios without a `gate`, against the live server, over raw sockets: each `send` step's bytes
are written as they are, each frame read is compared with the scenario's next `receive` step of its connection, and
the stream ends where a `close` step names the server.

A frame is compared byte for byte unless it holds a value the scenario's `varies` lists, such as the server's version,
a schema level, a transaction or subscription identifier or a timestamp; then it is compared field by field, binding
each such value at its first place and requiring it at every later place that holds the same value in the kit. The
kit's root password is the test server's own in each Connect, and the run's own database takes the place of the
kit's `setup.database` in each Connect's `dbName` and each statement that names it, as the conformance page's
database's name section allows, each such frame rebuilt from its fields; the `setup` users and the database are
created on the server first.
"""

from __future__ import annotations

import json
import socket
import struct
import urllib.parse
import uuid
from collections.abc import Callable
from typing import Any, Final

import pytest

import mnemic
from mnemic.errors import ServerError
from mnemic.protocol import frames as f
from mnemic.protocol.frames import Opcode
from support.kit import kit_value, same
from support.server import unique_name, with_database
from support.sessions import SCENARIOS, SESSIONS, session_parameters_of

ONLINE: Final = [scenario for scenario in SCENARIOS if scenario["kind"] == "server" and "gate" not in scenario]
SETUP: Final[dict[str, Any]] = SESSIONS["setup"]
_KIT_ROOT_PASSWORD: Final = next(user["password"] for user in SETUP["users"] if user["administrator"])
_TIMEOUT: Final = 15.0
_KIT_DATABASE: Final[str] = SETUP["database"]
DATABASE: Final = unique_name("py_kit")
"""The run's own database, letters, digits and `_`, in place of the kit's."""

_PARSERS: Final[dict[int, Callable[[bytes], object]]] = {
    Opcode.ERROR: f.parse_error,
    Opcode.RESULT_END: f.parse_result_end,
    Opcode.MQL_OK: f.parse_mql_ok,
    Opcode.PONG: f.parse_pong,
    Opcode.CHANGE_NOTIFICATION: f.parse_change_notification,
    Opcode.SCHEMA_CHANGED: f.parse_schema_changed,
    Opcode.PLUGIN_NOTIFICATION: f.parse_plugin_notification,
    Opcode.SUBSCRIPTION_ENDED: f.parse_subscription_ended,
    Opcode.SESSION_TERMINATED: f.parse_session_terminated,
}


def _ids(scenario: dict[str, Any]) -> str:
    return str(scenario["name"])


@pytest.fixture(scope="module")
def server(server_url: str) -> tuple[str, int, str]:
    """The plaintext server's host, port and root password, with the setup's users and server statements run."""
    parts = urllib.parse.urlsplit(server_url)
    assert parts.hostname is not None
    assert parts.port is not None
    password = urllib.parse.unquote(parts.password or "")
    with mnemic.connect(with_database(server_url, "")) as connection:
        for statement in SETUP["server"]:
            try:
                connection.execute(statement)
            except ServerError as error:
                # A user an earlier run created stays; everything else is a failure.
                if "USER" not in statement or error.error_class is not mnemic.ErrorClass.USER:
                    raise
    return parts.hostname, parts.port, password


def _fresh_database(server_url: str) -> None:
    name = DATABASE
    with mnemic.connect(with_database(server_url, "")) as connection:
        if name in {row["Name"] for row in connection.query("LIST DATABASE")}:
            connection.execute(f"DROP DATABASE [{name}]")
        connection.execute(f"CREATE DATABASE [{name}]")
    with mnemic.connect(with_database(server_url, name)) as connection:
        for statement in SETUP["statements"]:
            connection.execute(statement)


def _outgoing(step: dict[str, Any], password: str) -> bytes:
    """The bytes a `send` step writes: a Connect with the test server's root password and the run's database, a
    statement naming the run's database, and every other frame as it is."""
    send = step["send"]
    if "bytes" in send:
        return bytes.fromhex(send["bytes"])
    fields = send.get("fields", {})
    if send["opcode"] in (Opcode.CONNECT, Opcode.CONNECT_WITH_SESSION_PARAMETERS) and not step.get("raw"):
        named = fields["dbName"] == _KIT_DATABASE
        if named or fields["password"] == _KIT_ROOT_PASSWORD:
            body = f.encode_connect(
                fields["requestId"],
                DATABASE if named else fields["dbName"],
                fields["user"],
                password if fields["password"] == _KIT_ROOT_PASSWORD else fields["password"],
                fields.get("features", 0),
                session_parameters_of(fields),
            )
            return f.frame(send["opcode"], body)
    named_in = f"[{_KIT_DATABASE}]"
    if send["opcode"] == Opcode.EXECUTE_MQL and named_in in fields.get("mql", ""):
        assert not fields["parameters"], "A statement naming the database is rebuilt without parameters."
        options = mnemic.RequestOptions(
            include_total_count=fields["includeTotalCount"],
            read_sources=fields["readSources"],
            page_offset=fields.get("pageOffset"),
            page_limit=fields.get("pageLimit"),
        )
        assert options.flags == fields["flags"]
        mql = fields["mql"].replace(named_in, f"[{DATABASE}]")
        return f.frame(Opcode.EXECUTE_MQL, f.encode_execute_mql(fields["requestId"], mql, None, options))
    return bytes.fromhex(send["frame"])


def _read_frame(sock: socket.socket) -> bytes | None:
    """One whole frame, or `None` at the end of the stream."""
    header = _read_exactly(sock, 4)
    if header is None:
        return None
    (length,) = struct.unpack("<I", header)
    body = _read_exactly(sock, length)
    assert body is not None, "The stream ended inside a frame."
    return header + body


def _read_exactly(sock: socket.socket, count: int) -> bytes | None:
    data = bytearray()
    while len(data) < count:
        chunk = sock.recv(count - len(data))
        if not chunk:
            assert not data, "The stream ended inside a frame."
            return None
        data += chunk
    return bytes(data)


def _canonical(kit_name: str, value: Any) -> Any:
    """A field the client parsed, in the kit's canonical JSON form."""
    if value is None or isinstance(value, bool | str):
        return value
    if isinstance(value, uuid.UUID):
        return str(value)
    if isinstance(value, bytes):
        return value.hex()
    if kit_name in ("affectedCount", "totalCount"):
        return str(value)
    if kit_name == "timestamp":
        return str(value.utc_ticks)
    if isinstance(value, int):
        return int(value)
    return value


class _Bindings:
    """The values a server chose, bound at their first place in `varies`."""

    def __init__(self, varies: list[str]) -> None:
        self.varies = set(varies)
        self.bound: dict[str, Any] = {}

    def check(self, pointer: str, kit: Any, live: Any) -> None:
        if pointer not in self.varies:
            assert live == kit, f"{pointer}: {live!r}, the kit {kit!r}"
            return
        key = json.dumps(kit, sort_keys=True)
        if key in self.bound:
            assert live == self.bound[key], f"{pointer}: {live!r}, bound earlier to {self.bound[key]!r}"
        else:
            self.bound[key] = live


def _compare(pointer: str, receive: dict[str, Any], live: bytes, bindings: _Bindings) -> None:
    holds_varying = any(place.startswith(pointer + "/") for place in bindings.varies)
    if not holds_varying:
        assert live.hex() == receive["frame"], f"{pointer}: the frame {live.hex()}, the kit {receive['frame']}"
        return
    opcode = live[4]
    assert opcode == receive["opcode"], f"{pointer}: the opcode {opcode:#04x}, the kit {receive['opcode']:#04x}"
    body = live[5:]
    kit_fields: dict[str, Any] = receive["fields"]
    if opcode == Opcode.OK:
        parsed: object = f.parse_connect_ok(body) if "protocolVersion" in kit_fields else f.parse_reset_ok(body)
    else:
        parsed = _PARSERS[opcode](body)
    from support.kit import client_field

    frame_name = type(parsed).__name__
    for kit_name, kit in kit_fields.items():
        actual = getattr(parsed, client_field(frame_name, kit_name))
        place = f"{pointer}/fields/{kit_name}"
        if kit_name in ("key", "sourceKey") and isinstance(kit, dict):
            assert parsed is not None
            key_type = getattr(parsed, "key_type" if kit_name == "key" else "source_key_type")
            assert key_type.name == kit["type"], place
            assert same(actual, kit_value(kit["type"], kit["value"])), place
            continue
        bindings.check(place, kit, _canonical(kit_name, actual))


@pytest.mark.parametrize("scenario", ONLINE, ids=_ids)
def test_server_scenario_against_the_live_server(
    scenario: dict[str, Any], server: tuple[str, int, str], server_url: str
) -> None:
    host, port, password = server
    _fresh_database(server_url)
    bindings = _Bindings(scenario.get("varies", []))
    sockets: dict[int, socket.socket] = {}
    try:
        for index, step in enumerate(scenario["steps"]):
            number = step.get("connection", 1)
            if number not in sockets:
                sockets[number] = socket.create_connection((host, port), timeout=_TIMEOUT)
                sockets[number].setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            sock = sockets[number]
            pointer = f"/steps/{index}/receive"
            if "send" in step:
                sock.sendall(_outgoing(step, password))
            elif "receive" in step:
                live = _read_frame(sock)
                assert live is not None, f"{pointer}: the stream ended, the kit has a frame"
                _compare(pointer, step["receive"], live, bindings)
            elif step.get("close") == "client":
                sock.close()
            elif step.get("close") == "server":
                assert _read_frame(sock) is None, f"/steps/{index}: a frame, where the server ends its stream"
    finally:
        for sock in sockets.values():
            sock.close()
        with mnemic.connect(with_database(server_url, "")) as connection:
            if DATABASE in {row["Name"] for row in connection.query("LIST DATABASE")}:
                connection.execute(f"DROP DATABASE [{DATABASE}]")
