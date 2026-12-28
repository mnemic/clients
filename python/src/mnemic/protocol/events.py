# SPDX-License-Identifier: Apache-2.0
"""The events `ClientProtocol` turns the server's bytes into.

The answers to a request carry its identifier: `ConnectOk`, `ResetOk`, `SchemaReceived`, `RowReceived`,
`ResultEnd`, `MqlOk` and `ErrorFrame` as the server sent them, and `RequestFailed` when the request can no longer get
its answer (a fault, the end of the stream, a terminated session or a local close). The pushes `Pong`,
`ChangeNotification`, `PluginNotification`, `SubscriptionEnded`, `SchemaChanged`, `ServerGroup` and `SessionTerminated`
are the frames themselves; `RouteClosed` says the core stopped routing a subscription without a `SubscriptionEnded`,
and `ConnectionClosed` that the connection is over and its transport closes the socket.
"""

from __future__ import annotations

from dataclasses import dataclass
from typing import TypeAlias

from mnemic.errors import MnemicError
from mnemic.protocol.frames import (
    ChangeNotification,
    ConnectOk,
    ErrorFrame,
    MqlOk,
    PluginNotification,
    Pong,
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

__all__ = [
    "Answer",
    "ConnectRepeated",
    "ConnectionClosed",
    "Event",
    "Push",
    "RequestFailed",
    "RouteClosed",
    "RowReceived",
    "SchemaReceived",
]


@dataclass(frozen=True, slots=True)
class SchemaReceived:
    """The ResultSchema that opens an answer with rows."""

    request_id: int
    schema: ResultSchema


@dataclass(frozen=True, slots=True)
class RowReceived:
    """One row of an answer, decoded by its schema."""

    request_id: int
    row: Row
    size: int = 0
    """The length of the row's frame body, in bytes, which a client holding rows counts against its bound."""


@dataclass(frozen=True, slots=True)
class ConnectRepeated:
    """A Connect the server refused for something it carried that the server does not know, which the client sent again
    without it: the answer to `repeated_as` is the Connect's."""

    request_id: int
    repeated_as: int


@dataclass(frozen=True, slots=True)
class RequestFailed:
    """A request that will get no answer: its connection faulted, ended, was terminated or was closed."""

    request_id: int
    error: MnemicError
    written: bool
    """Whether the transport took the request's frame to write, from `data_to_send`; one it did not never reached the
    server and never ran, and fails with a `ConnectionClosedError`, or the `SessionTerminatedError` of a terminated
    session."""


@dataclass(frozen=True, slots=True)
class RouteClosed:
    """The core stopped routing a subscription: a reset, a rebinding Connect, or the end of the connection."""

    subscription_id: str
    error: MnemicError | None


@dataclass(frozen=True, slots=True)
class ConnectionClosed:
    """The connection is over; `error` says why when it did not end cleanly."""

    error: MnemicError | None


Answer: TypeAlias = ConnectOk | ResetOk | SchemaReceived | RowReceived | ResultEnd | MqlOk | ErrorFrame | RequestFailed
"""An event that carries a request identifier."""

Push: TypeAlias = (
    Pong
    | ChangeNotification
    | PluginNotification
    | SubscriptionEnded
    | SchemaChanged
    | ServerGroup
    | SessionTerminated
    | SessionEnded
)
"""A frame the server sent without a request."""

Event: TypeAlias = Answer | StatementAnnotations | ConnectRepeated | Push | RouteClosed | ConnectionClosed
