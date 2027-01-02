# SPDX-License-Identifier: Apache-2.0
"""A scenario harness over the sans-I/O core: feed server bytes, collect the bytes written and the events.

A scenario is a list of steps: client actions (connect, execute, cancel, ping, reset) whose bytes `written()`
collects, and server frames `server()` feeds, whose events it collects. The conformance kit's session scenarios replay
through `Scenario` unchanged: each of their steps maps to one call here.
"""

from __future__ import annotations

import struct
from collections.abc import Mapping
from typing import Any

from mnemic.errors import ErrorClass
from mnemic.protocol.connect import FEATURES_READ
from mnemic.protocol.connection import ClientProtocol
from mnemic.protocol.events import ConnectionClosed, Event, RequestFailed
from mnemic.protocol.frames import Opcode, RequestOptions, frame
from mnemic.types import SessionState


def server_frame(opcode: int, body: bytes) -> bytes:
    return frame(opcode, body)


def connect_ok(request_id: int, schema_level: int = 0, server_version: str = "1.0.0") -> bytes:
    version = server_version.encode()
    return server_frame(
        Opcode.OK,
        struct.pack("<IiHH", request_id, schema_level, 1, len(version)) + version,
    )


def reset_ok(request_id: int, schema_level: int = 0) -> bytes:
    return server_frame(Opcode.OK, struct.pack("<Ii", request_id, schema_level))


def mql_ok(
    request_id: int,
    *,
    state: int = 0,
    kind: int = 2,
    count: int = 0,
    message: str = "",
    tx_id: bytes | None = None,
    subscription_id: str | None = None,
    subscription_kind: int = 1,
) -> bytes:
    text = message.encode()
    body = struct.pack("<IBBqH", request_id, state, kind, count, len(text)) + text
    body += b"\x01" + tx_id if tx_id is not None else b"\x00"
    if subscription_id is None:
        body += b"\x00"
    else:
        raw = subscription_id.encode()
        body += b"\x01" + struct.pack("<H", len(raw)) + raw + bytes((subscription_kind,))
    return server_frame(Opcode.MQL_OK, body)


def error(
    request_id: int,
    code: str = "SYNTAX_ERROR",
    *,
    error_class: ErrorClass = ErrorClass.USER,
    state: int = 0,
    message: str = "Refused.",
) -> bytes:
    text = message.encode()
    raw = code.encode()
    body = struct.pack("<IBH", request_id, state, len(text)) + text + bytes((error_class, len(raw))) + raw
    return server_frame(Opcode.ERROR, body)


def result_end(request_id: int, *, state: int = 0, outcome: int = 0, total: int = -1) -> bytes:
    return server_frame(Opcode.RESULT_END, struct.pack("<IBBq", request_id, state, outcome, total))


def result_schema(request_id: int, schema: bytes) -> bytes:
    return server_frame(Opcode.RESULT_SCHEMA, struct.pack("<I", request_id) + schema)


def row(request_id: int, document: bytes) -> bytes:
    return server_frame(Opcode.ROW, struct.pack("<I", request_id) + document)


def pong(echo: bytes) -> bytes:
    return server_frame(Opcode.PONG, echo)


def session_terminated(message: str = "The server is shutting down.", code: str = "SESSION_TERMINATED") -> bytes:
    text = message.encode()
    raw = code.encode()
    return server_frame(
        Opcode.SESSION_TERMINATED,
        struct.pack("<H", len(text)) + text + bytes((ErrorClass.CANCELLATION, len(raw))) + raw,
    )


def schema_changed(level: int) -> bytes:
    return server_frame(Opcode.SCHEMA_CHANGED, struct.pack("<i", level))


def change_notification(
    subscription_id: str,
    key: int = 42,
    *,
    source: bool = False,
    change_type: str = "Insert",
    collection: str = "[Shop].[Orders]",
) -> bytes:
    """A ChangeNotification of an INT32 key; with `source`, a dependency push whose source is `[Shop].[Products]` 7."""
    raw = subscription_id.encode()
    name = collection.encode()
    kind = change_type.encode()
    body = struct.pack("<H", len(raw)) + raw + struct.pack("<H", len(name)) + name + b"\x02" + struct.pack("<i", key)
    body += struct.pack("<H", len(kind)) + kind + struct.pack("<q", 638540370000000000)
    if source:
        body += b"\x01\x11\x00[Shop].[Products]" + b"\x02" + struct.pack("<i", 7)
    else:
        body += b"\x00"
    return server_frame(Opcode.CHANGE_NOTIFICATION, body)


PLUGIN_ID = bytes(range(16))
"""The plugin identity `plugin_notification` names, in RFC 9562 byte order."""


def plugin_notification(subscription_id: str, payload: bytes = b"\x07", channel: str = "events") -> bytes:
    raw = subscription_id.encode()
    name = channel.encode()
    body = struct.pack("<H", len(raw)) + raw + PLUGIN_ID + struct.pack("<H", len(name)) + name
    body += struct.pack("<i", len(payload)) + payload
    return server_frame(Opcode.PLUGIN_NOTIFICATION, body)


def subscription_ended(subscription_id: str) -> bytes:
    raw = subscription_id.encode()
    message = b"Collection '[Shop].[Orders]' was dropped."
    code = b"COLLECTION_NOT_FOUND"
    body = struct.pack("<H", len(raw)) + raw + struct.pack("<H", len(message)) + message + bytes((0, len(code))) + code
    return server_frame(Opcode.SUBSCRIPTION_ENDED, body)


INT32_ID_SCHEMA = bytes.fromhex("ff01010000000000010001020002004964")
"""The kit's one-column schema: `[Id] INT32 PRIMARY KEY`."""


def int32_row(value: int) -> bytes:
    return b"\x00" + struct.pack("<i", value)


class Scenario:
    """One connection's core, with everything it wrote and every event it raised."""

    def __init__(self) -> None:
        self.protocol = ClientProtocol()
        self.events: list[Event] = []
        self._sent = bytearray()
        """What the transport took to write and `written` has not returned yet."""

    # Client actions

    def connect(self, db_name: str = "shop", user: str = "app", password: str = "s3cret") -> int:
        return self.protocol.connect(db_name, user, password, FEATURES_READ)

    def execute(
        self,
        mql: str = "FROM [Kit].[Scalars]",
        parameters: Mapping[str, object] | None = None,
        options: RequestOptions | None = None,
    ) -> int:
        return self.protocol.execute(mql, parameters, options)

    def written(self) -> bytes:
        """What the core wrote since the last call: what a server's bytes found taken already, and what is queued."""
        self._take()
        sent = bytes(self._sent)
        self._sent.clear()
        return sent

    def _take(self) -> None:
        """Hand what the core queued to the transport, as a transport does before it reads the server's next bytes,
        which can only answer what was written."""
        self._sent += self.protocol.data_to_send()

    def connected(self, db_name: str = "shop", schema_level: int = 0) -> int:
        """Connect and answer the Connect with Connect-Ok; returns the Connect's identifier."""
        request_id = self.connect(db_name)
        self.written()
        self.server(connect_ok(request_id, schema_level))
        return request_id

    # Server bytes

    def server(self, *frames: bytes) -> list[Event]:
        """Feed whole frames, once what the core queued was written; returns, and records, the events they raised."""
        self._take()
        events = self.protocol.receive_data(b"".join(frames))
        self.events.extend(events)
        return events

    def server_bytes(self, data: bytes) -> list[Event]:
        self._take()
        events = self.protocol.receive_data(data)
        self.events.extend(events)
        return events

    def eof(self) -> list[Event]:
        self._take()
        events = self.protocol.receive_eof()
        self.events.extend(events)
        return events

    # Reading the outcome

    def of_type(self, kind: type[Any]) -> list[Any]:
        return [event for event in self.events if isinstance(event, kind)]

    @property
    def faulted(self) -> bool:
        return any(isinstance(event, ConnectionClosed) and event.error is not None for event in self.events)

    def failures(self) -> dict[int, RequestFailed]:
        return {event.request_id: event for event in self.events if isinstance(event, RequestFailed)}

    @property
    def session_state(self) -> SessionState:
        return self.protocol.session_state
