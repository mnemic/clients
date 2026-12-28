# SPDX-License-Identifier: Apache-2.0
"""The state of one connection, without I/O: requests become bytes to write, bytes read become events.

`ClientProtocol` owns no socket, timer or thread. A transport calls `connect`, `execute`, `reset_session`, `cancel`
and `ping`, writes what `data_to_send` returns, feeds what it reads to `receive_data` and the end of the stream to
`receive_eof`, and acts on the events they return. A request is written once `data_to_send` returned its frame: one
the connection's end meets before that never reached the server. The core keeps the protocol's rules: nonzero request
identifiers that are never reused, the pending-request window of 64 requests and 16 MiB, the answer grammar of each
request and the order answers arrive in, the session state, subscription routes, the heartbeat's echoes, and the
faults that end a connection.
"""

from __future__ import annotations

import enum
import struct
from collections import deque
from collections.abc import Callable, Iterable, Mapping
from dataclasses import dataclass, field, replace
from typing import Final

from mnemic._secret import Secret
from mnemic.errors import (
    ConnectionClosedError,
    ConnectionLostError,
    ErrorClass,
    InterfaceError,
    MnemicError,
    ProtocolError,
)
from mnemic.protocol._wire import malformed
from mnemic.protocol.connect import Features, SessionParameter, order_session_parameters
from mnemic.protocol.events import (
    ConnectionClosed,
    ConnectRepeated,
    Event,
    RequestFailed,
    RouteClosed,
    RowReceived,
    SchemaReceived,
)
from mnemic.protocol.frames import (
    ConnectOk,
    ErrorFrame,
    MqlOk,
    Opcode,
    RequestOptions,
    ResetOk,
    ResultEnd,
    ServerGroup,
    SessionEnded,
    SessionTerminated,
    SubscriptionKind,
    encode_cancel_request,
    encode_connect,
    encode_execute_mql,
    encode_ping,
    encode_reset_session,
    frame,
    parse_change_notification,
    parse_connect_ok,
    parse_error,
    parse_mql_ok,
    parse_plugin_notification,
    parse_pong,
    parse_reset_ok,
    parse_result_end,
    parse_schema_changed,
    parse_server_group,
    parse_session_ended,
    parse_session_terminated,
    parse_statement_annotations,
    parse_subscription_ended,
)
from mnemic.protocol.framing import MAX_FRAME_LENGTH, MAX_UNAUTHENTICATED_FRAME_LENGTH, FrameReader
from mnemic.protocol.rows import RowDecoder
from mnemic.protocol.schema import decode_result_schema, is_blank
from mnemic.types import SessionState

__all__ = [
    "MAX_PENDING_BYTES",
    "MAX_PENDING_REQUESTS",
    "ClientProtocol",
    "ConnectionState",
    "RequestKind",
    "SubscriptionKind",
]

MAX_PENDING_REQUESTS: Final = 64
MAX_PENDING_BYTES: Final = 16_777_216
MAX_REQUEST_ID: Final = 0xFFFFFFFF
MAX_PING_ECHO: Final = 64

_U32: Final = struct.Struct("<I")


class ConnectionState(enum.Enum):
    """Where a connection is in its life."""

    OPEN = "open"
    """Requests may be sent."""
    TERMINATED = "terminated"
    """The server ended the session with SessionTerminated; every request fails with it."""
    FAULTED = "faulted"
    """The server broke the protocol; the connection is closed."""
    CLOSED = "closed"
    """The stream ended, a session reset failed, or the connection was closed here."""


class RequestKind(enum.Enum):
    """The three requests; each has its own answer grammar."""

    CONNECT = "Connect"
    RESET_SESSION = "ResetSession"
    EXECUTE_MQL = "ExecuteMql"


class _Request:
    __slots__ = (
        "annotated",
        "body",
        "cancel",
        "connect",
        "decoder",
        "flags",
        "id",
        "kind",
        "opcode",
        "size",
        "written",
    )

    def __init__(self, request_id: int, kind: RequestKind, opcode: int, body: bytes) -> None:
        self.id = request_id
        self.kind = kind
        self.opcode = opcode
        self.body = body
        self.size = len(body)
        self.written = False
        self.cancel = False
        self.decoder: RowDecoder | None = None
        self.flags = 0
        self.connect: _Connect | None = None
        """What a Connect carries, held until its answer, in place of which it may go again."""
        self.annotated = False
        """Whether the answer's StatementAnnotations was read, behind which only its terminal frame comes."""


@dataclass(frozen=True, slots=True)
class _Connect:
    """What a Connect carries."""

    db_name: str
    user: str
    password: Secret = field(repr=False)
    features: int
    parameters: tuple[SessionParameter, ...]

    def without(self, refusal: ErrorFrame) -> _Connect | None:
        """The Connect to send in place of this one once a server refused it with `refusal`, or `None` for none.

        A server that predates ConnectWithSessionParameters refuses its opcode, and one of the 1.0 releases the features
        as a malformed request, and each keeps the connection open. So parameters that are all optional are left out,
        since the session may start without them, and then the features, and the session reads what that server
        answers. Any other refusal, and that of a required parameter, is the server's answer.
        """
        if refusal.error_class is not ErrorClass.USER:
            return None
        if self.parameters:
            if refusal.code == "UNKNOWN_OPCODE" and all(parameter.optional for parameter in self.parameters):
                return replace(self, parameters=())
            return None
        if self.features and refusal.code == "MALFORMED_REQUEST":
            return replace(self, features=0)
        return None


class ClientProtocol:
    """The protocol state machine of one client connection."""

    def __init__(self) -> None:
        self._reader = FrameReader()
        self._out = bytearray()
        self._next_id = 1
        self._in_flight: dict[int, _Request] = {}
        self._in_flight_bytes = 0
        self._deferred: deque[_Request] = deque()
        self._queued: list[_Request] = []
        """Requests in the window whose frames are in `_out`, which the transport has not taken yet."""
        self._state = ConnectionState.OPEN
        self._end: MnemicError | TimeoutError | None = None
        self._terminated: SessionTerminated | SessionEnded | None = None
        self._features = 0
        self._authenticated = False
        self._bound = False
        self._db_name: str | None = None
        """The database the last Connect-Ok bound, byte for byte as its Connect named it."""
        self._server_version: str | None = None
        self._schema_level = 0
        self._schema_floor = 0
        self._session_state = SessionState.NONE
        self._session_dirty = False
        self._routes: dict[str, SubscriptionKind] = {}
        self._pings: deque[bytes] = deque()
        self._server_group: ServerGroup | None = None
        self._replaced: deque[bytes] = deque(maxlen=4)

    # State

    @property
    def state(self) -> ConnectionState:
        return self._state

    @property
    def authenticated(self) -> bool:
        """Whether a Connect succeeded on this connection."""
        return self._authenticated

    @property
    def bound(self) -> bool:
        """Whether the last successful Connect bound a database, rather than opening a server-level connection."""
        return self._bound

    @property
    def server_version(self) -> str | None:
        """The server's release, from the last Connect-Ok; for diagnostics only."""
        return self._server_version

    @property
    def schema_level(self) -> int:
        """The bound database's schema level: from the Connect-Ok, raised by every SchemaChanged and Reset-Ok."""
        return self._schema_level

    @property
    def session_state(self) -> SessionState:
        """The session state the last terminal answer reported."""
        return self._session_state

    @property
    def session_dirty(self) -> bool:
        """Whether any answer since the last successful Connect or ResetSession reported a nonzero session state.

        A pool resets such a session before it hands the connection to another caller.
        """
        return self._session_dirty

    @property
    def pending_requests(self) -> int:
        """Requests still awaiting their terminal answer, written or waiting for room in the window."""
        return len(self._in_flight) + len(self._deferred)

    @property
    def exhausted(self) -> bool:
        """Whether every request identifier was used, so the connection can send no further request."""
        return self._next_id > MAX_REQUEST_ID

    @property
    def subscriptions(self) -> dict[str, SubscriptionKind]:
        """The subscriptions the core routes pushes for, by identifier, with the kind each one's MqlOk named."""
        return dict(self._routes)

    @property
    def error(self) -> MnemicError | TimeoutError | None:
        """Why the connection is no longer open, when it ended on a failure or the client closed it because one of its
        bounds passed; `None` once the application closed it or the stream ended behind a SessionTerminated notice."""
        return self._end

    @property
    def features(self) -> int:
        """The features the last successful Connect asked for: none once a server refused them and it went again without
        them."""
        return self._features

    @property
    def server_group(self) -> ServerGroup | None:
        """The newest report the session's server wrote of its group, or `None` when it told of none."""
        return self._server_group

    # Requests

    def connect(
        self,
        db_name: str,
        user: str,
        password: str,
        features: int = 0,
        parameters: Iterable[SessionParameter] = (),
    ) -> int:
        """Queue a Connect; an empty or white-space database name opens a server-level connection.

        It asks for `features` and gives the session `parameters` to start with. A Connect that carries something its
        server does not know is sent again without it, as the event `ConnectRepeated` says.
        """
        self._check_open()
        asked = _Connect(db_name, user, Secret(password), features, order_session_parameters(parameters))
        return self._submit(self._connect_request(asked))

    def _connect_request(self, asked: _Connect) -> _Request:
        request_id = self._allocate()
        request = _Request(
            request_id,
            RequestKind.CONNECT,
            Opcode.CONNECT_WITH_SESSION_PARAMETERS if asked.parameters else Opcode.CONNECT,
            encode_connect(
                request_id, asked.db_name, asked.user, asked.password.text, asked.features, asked.parameters
            ),
        )
        request.connect = asked
        return request

    def reset_session(self) -> int:
        """Queue a ResetSession, which returns the session to the state a successful Connect leaves."""
        self._check_open()
        request_id = self._allocate()
        return self._submit(
            _Request(request_id, RequestKind.RESET_SESSION, Opcode.RESET_SESSION, encode_reset_session(request_id))
        )

    def execute(
        self,
        mql: str,
        parameters: Mapping[str, object] | None = None,
        options: RequestOptions | None = None,
    ) -> int:
        """Queue an ExecuteMql; it is written as soon as the pending-request window has room for it."""
        self._check_open()
        request_id = self._allocate()
        request = _Request(
            request_id,
            RequestKind.EXECUTE_MQL,
            Opcode.EXECUTE_MQL,
            encode_execute_mql(request_id, mql, parameters, options),
        )
        request.flags = options.flags if options is not None else 0
        return self._submit(request)

    def cancel(self, request_id: int) -> bool:
        """Ask the server to stop an ExecuteMql still awaiting its answer.

        Returns whether a CancelRequest was queued: nothing is sent for a request that is settled, unknown, already
        cancelled, or a Connect or ResetSession, which cannot be cancelled. The request's own terminal answer settles
        it. Before a Connect succeeded a CancelRequest would close the connection, so it is refused.
        """
        self._check_open()
        if not self._authenticated:
            raise InterfaceError("A request cannot be cancelled before a Connect succeeded.")
        request = self._in_flight.get(request_id)
        if request is None:
            request = next((waiting for waiting in self._deferred if waiting.id == request_id), None)
        if request is None or request.kind is not RequestKind.EXECUTE_MQL or request.cancel:
            return False
        request.cancel = True
        if request_id in self._in_flight:
            # Its frame is queued or written already, so the CancelRequest follows it.
            self._write(Opcode.CANCEL_REQUEST, encode_cancel_request(request_id))
        return True

    def ping(self, payload: bytes = b"") -> None:
        """Queue a Ping; its Pong echoes the payload's first 64 bytes, and Pongs arrive in the order of the Pings."""
        self._check_open()
        body = encode_ping(payload)
        self._check_size(len(body))
        self._pings.append(body[:MAX_PING_ECHO])
        self._write(Opcode.PING, body)

    def release_subscription(self, subscription_id: str) -> bool:
        """Stop routing a subscription, as once its UNSUBSCRIBE was answered; later pushes for it are ignored."""
        if subscription_id not in self._routes:
            return False
        del self._routes[subscription_id]
        return True

    @property
    def unsent(self) -> bool:
        """Whether bytes wait that the transport has not taken."""
        return bool(self._out)

    def data_to_send(self) -> bytes:
        """The bytes to write, in order; each call returns what accumulated since the last.

        The requests whose frames they hold are written from now on: the transport writes the bytes whatever it reads
        meanwhile, so a request the connection's end fails afterwards may have run.
        """
        for request in self._queued:
            request.written = True
        self._queued.clear()
        data = bytes(self._out)
        self._out.clear()
        return data

    def close(self, reason: TimeoutError | None = None) -> list[Event]:
        """Close the connection here: every request still awaiting its answer fails, and nothing more is sent.

        `reason` is the bound of the client's that passed when the client closes the connection for one, such as a
        reset that went unanswered; it causes every failure the close makes and every later refusal, which report it.
        Without one, the close is the application's.
        """
        if self._state is not ConnectionState.OPEN and self._state is not ConnectionState.TERMINATED:
            return []
        events: list[Event] = []
        # Closing here ends the session's subscriptions as the application's own doing, without an error.
        self._drop_routes(events, None)
        error = ConnectionClosedError("The connection was closed before the request was answered.")
        error.__cause__ = reason

        def unwritten() -> MnemicError:
            failure = ConnectionClosedError("The connection was closed before the request was written.")
            failure.__cause__ = reason
            return failure

        self._fail_all(events, lambda: ConnectionClosedError(str(error)), error, unwritten=unwritten)
        self._state = ConnectionState.CLOSED
        self._end = reason
        self._out.clear()
        events.append(ConnectionClosed(None))
        return events

    # Bytes read

    def receive_data(self, data: bytes) -> list[Event]:
        """Feed bytes read from the stream; returns the events of every frame they complete."""
        events: list[Event] = []
        if self._state is ConnectionState.FAULTED or self._state is ConnectionState.CLOSED:
            return events
        self._reader.feed(data)
        try:
            # A connection a frame closed, such as a failed reset, reads nothing behind that frame.
            while self._state is ConnectionState.OPEN or self._state is ConnectionState.TERMINATED:
                cut = self._reader.next_frame()
                if cut is None:
                    break
                self._receive_frame(cut[0], cut[1], events)
        except ProtocolError as error:
            self._fault(error, events)
        return events

    def receive_eof(self) -> list[Event]:
        """The server's stream ended."""
        events: list[Event] = []
        if self._state is ConnectionState.FAULTED or self._state is ConnectionState.CLOSED:
            return events
        try:
            self._reader.end_of_stream()
        except ProtocolError as error:
            self._fault(error, events)
            return events
        if self._state is ConnectionState.TERMINATED:
            self._state = ConnectionState.CLOSED
            events.append(ConnectionClosed(None))
            return events
        lost = ConnectionLostError("The server closed the connection before the request was answered.")
        self._end_stream(lost, events)
        return events

    def connection_lost(self, cause: BaseException) -> list[Event]:
        """The transport failed: the stream can no longer be read or written."""
        events: list[Event] = []
        if self._state is ConnectionState.FAULTED or self._state is ConnectionState.CLOSED:
            return events
        lost = ConnectionLostError(f"The connection failed before the request was answered: {cause}")
        lost.__cause__ = cause
        self._end_stream(lost, events)
        return events

    # Internals

    def _check_open(self) -> None:
        """Refuse a request on a connection that is no longer open, by its end: the notice that ended the session fails
        every later request, also once the stream behind it ended or the client closed the connection after it; any
        other end is the cause of the `ConnectionClosedError` that refuses it."""
        if self._state is ConnectionState.OPEN:
            return
        if self._terminated is not None:
            raise self._terminated.to_exception()
        if self._state is ConnectionState.FAULTED:
            raise ConnectionClosedError("The connection faulted and is closed.") from self._end
        raise ConnectionClosedError("The connection is closed.") from self._end

    def _allocate(self) -> int:
        request_id = self._next_id
        if request_id > MAX_REQUEST_ID:
            raise InterfaceError("The connection used every request identifier; open a new connection.")
        self._next_id = request_id + 1
        return request_id

    def _check_size(self, body_length: int) -> None:
        limit = MAX_FRAME_LENGTH if self._authenticated else MAX_UNAUTHENTICATED_FRAME_LENGTH
        if body_length + 1 > limit:
            raise ValueError(f"The frame would be {body_length + 1} bytes long, above the {limit} in force.")

    def _submit(self, request: _Request) -> int:
        self._check_size(len(request.body))
        self._deferred.append(request)
        self._pump()
        return request.id

    def _pump(self) -> None:
        deferred = self._deferred
        while deferred and self._state is ConnectionState.OPEN:
            request = deferred[0]
            size = len(request.body)
            if len(self._in_flight) >= MAX_PENDING_REQUESTS or (
                self._in_flight and self._in_flight_bytes + size > MAX_PENDING_BYTES
            ):
                return
            deferred.popleft()
            self._queued.append(request)
            self._in_flight[request.id] = request
            self._in_flight_bytes += size
            self._write(request.opcode, request.body)
            request.body = b""
            if request.cancel:
                self._write(Opcode.CANCEL_REQUEST, encode_cancel_request(request.id))

    def _write(self, opcode: int, body: bytes) -> None:
        self._out += frame(opcode, body)

    def _settle(self, request: _Request, state: SessionState | None) -> None:
        del self._in_flight[request.id]
        self._in_flight_bytes -= request.size
        if state is not None:
            self._session_state = state
            if state:
                self._session_dirty = True
        self._pump()

    def _receive_frame(self, opcode: int, body: bytes, events: list[Event]) -> None:
        if self._state is ConnectionState.TERMINATED:
            malformed(f"A frame with the opcode {opcode:#04x} follows the notice that ended the session.")
        if opcode in _CORRELATED:
            self._receive_answer(opcode, body, events)
        elif opcode == Opcode.PONG:
            pong = parse_pong(body)
            if not self._pings:
                malformed("A Pong answers no Ping.")
            if pong.echo != self._pings.popleft():
                malformed("A Pong does not echo the payload of the Ping it answers.")
            events.append(pong)
        elif opcode == Opcode.CHANGE_NOTIFICATION:
            notification = parse_change_notification(body)
            kind = SubscriptionKind.CHANGE if notification.source_collection is None else SubscriptionKind.DEPENDENCY
            if self._route(notification.subscription_id, kind):
                events.append(notification)
        elif opcode == Opcode.PLUGIN_NOTIFICATION:
            plugin = parse_plugin_notification(body)
            if self._route(plugin.subscription_id, SubscriptionKind.PLUGIN):
                events.append(plugin)
        elif opcode == Opcode.SUBSCRIPTION_ENDED:
            ended = parse_subscription_ended(body)
            routed = self._routes.get(ended.subscription_id)
            if routed is SubscriptionKind.PLUGIN:
                malformed("A SubscriptionEnded names a plugin subscription, which never gets one.")
            if routed is not None:
                del self._routes[ended.subscription_id]
                events.append(ended)
        elif opcode == Opcode.SCHEMA_CHANGED:
            changed = parse_schema_changed(body)
            if not self._bound:
                malformed("A SchemaChanged arrived on a connection bound to no database.")
            if changed.schema_level <= self._schema_floor:
                malformed(
                    f"A SchemaChanged reports level {changed.schema_level}, not above the {self._schema_floor} "
                    "already reported."
                )
            self._schema_floor = changed.schema_level
            self._schema_level = changed.schema_level
            events.append(changed)
        elif opcode == Opcode.SERVER_GROUP:
            report = parse_server_group(body)
            if not self._features & Features.SERVER_GROUP:
                malformed("A ServerGroup arrived on a session that did not ask for it.")
            if self._is_newer(report):
                self._server_group = report
                events.append(report)
        elif opcode == Opcode.SESSION_TERMINATED:
            self._end_session(parse_session_terminated(body), events)
        elif opcode == Opcode.SESSION_ENDED:
            ended_by_plugin = parse_session_ended(body)
            if not self._features & Features.SESSION_ENDED:
                malformed("A SessionEnded arrived on a session that did not ask for it.")
            self._end_session(ended_by_plugin, events)
        else:
            malformed(f"{opcode:#04x} is no opcode a server sends.")

    def _is_newer(self, report: ServerGroup) -> bool:
        """Whether a report is newer than the one read before it: by its number within one start of the server, and by
        its arrival otherwise, unless it is of a start another replaced, which never comes back."""
        known = self._server_group
        if known is None:
            return True
        if report.instance == known.instance:
            return report.number > known.number
        if report.instance in self._replaced:
            return False
        if report.own is not None:
            self._replaced.append(known.instance)
        return True

    def _end_session(self, notice: SessionTerminated | SessionEnded, events: list[Event]) -> None:
        self._terminated = notice
        events.append(notice)
        failure = notice.to_exception
        self._fail_all(events, failure, failure(), unwritten=failure)
        self._state = ConnectionState.TERMINATED
        self._out.clear()

    def _route(self, subscription_id: str, kind: SubscriptionKind) -> bool:
        """Whether a push reaches a routed subscription; one its subscription's kind does not allow is malformed."""
        known = self._routes.get(subscription_id)
        if known is None:
            return False
        if known is not kind:
            malformed(f"The {known.name.lower()} subscription {subscription_id!r} got a {kind.name.lower()} push.")
        return True

    def _receive_answer(self, opcode: int, body: bytes, events: list[Event]) -> None:
        if len(body) < 4:
            malformed("An answer is too short to carry a request identifier.")
        if opcode == Opcode.STATEMENT_ANNOTATIONS and not self._features & Features.STATEMENT_ANNOTATIONS:
            malformed("A StatementAnnotations arrived on a session that did not ask for it.")
        request_id: int = _U32.unpack_from(body, 0)[0]
        request = self._in_flight.get(request_id)
        if request is None:
            malformed(f"An answer names request {request_id}, which awaits no answer.")
        error: ErrorFrame | None = None
        if opcode == Opcode.ERROR:
            error = parse_error(body, with_outcome=bool(request.flags & 0x08))
        if request_id != next(iter(self._in_flight)) and not (
            error is not None
            and error.error_class is ErrorClass.RESOURCE_PRESSURE
            and error.code == "REQUEST_QUEUE_FULL"
        ):
            malformed(f"Request {request_id} was answered before the requests sent ahead of it.")
        if error is not None:
            again = request.connect.without(error) if request.connect is not None and not self.exhausted else None
            if again is not None:
                # Ahead of every request that waits, since the Connect answers them all.
                repeated = self._connect_request(again)
                self._deferred.appendleft(repeated)
                events.append(ConnectRepeated(request.id, repeated.id))
                self._settle(request, error.session_state)
                return
            self._settle(request, error.session_state)
            events.append(error)
            if request.kind is RequestKind.RESET_SESSION:
                self._reset_failed(error, events)
            return
        if request.kind is RequestKind.EXECUTE_MQL:
            self._receive_statement_answer(request, opcode, body, events)
        elif opcode != Opcode.OK:
            malformed(f"A {request.kind.value} is answered with the opcode {opcode:#04x}.")
        elif request.kind is RequestKind.CONNECT:
            assert request.connect is not None
            with_group = bool(request.connect.features & Features.SERVER_GROUP)
            self._connected(request, parse_connect_ok(body, with_group=with_group), events)
        else:
            self._reset(request, parse_reset_ok(body), events)

    def _receive_statement_answer(self, request: _Request, opcode: int, body: bytes, events: list[Event]) -> None:
        if request.annotated and opcode not in (Opcode.RESULT_END, Opcode.MQL_OK):
            malformed("A frame other than its terminal one follows an answer's StatementAnnotations.")
        if opcode == Opcode.STATEMENT_ANNOTATIONS:
            events.append(parse_statement_annotations(body))
            request.annotated = True
        elif opcode == Opcode.ROW:
            if request.decoder is None:
                malformed("A Row arrived before its ResultSchema.")
            events.append(RowReceived(request.id, request.decoder.decode(body, 4), len(body)))
        elif opcode == Opcode.RESULT_SCHEMA:
            if request.decoder is not None:
                malformed("A second ResultSchema arrived for one request.")
            schema = decode_result_schema(body, 4)
            request.decoder = RowDecoder(schema)
            events.append(SchemaReceived(request.id, schema))
        elif opcode == Opcode.RESULT_END:
            if request.decoder is None:
                malformed("A ResultEnd arrived before its ResultSchema.")
            end: ResultEnd = parse_result_end(body)
            if not request.flags & 0x01 and end.total_count != -1:
                malformed("A ResultEnd carries a total count the request did not ask for.")
            self._settle(request, end.session_state)
            events.append(end)
        elif opcode == Opcode.MQL_OK:
            if request.decoder is not None:
                malformed("An MqlOk arrived after a ResultSchema.")
            ok: MqlOk = parse_mql_ok(body)
            if ok.subscription_id is not None:
                if ok.subscription_id in self._routes:
                    malformed(f"An MqlOk names the subscription {ok.subscription_id!r}, which is routed already.")
                # Route the subscription, with its kind, before the next frame is read: its first push can follow at
                # once.
                assert ok.subscription_kind is not None
                self._routes[ok.subscription_id] = ok.subscription_kind
            self._settle(request, ok.session_state)
            events.append(ok)
        else:
            malformed(f"An ExecuteMql is answered with the opcode {opcode:#04x}.")

    def _connected(self, request: _Request, ok: ConnectOk, events: list[Event]) -> None:
        # A Connect naming, byte for byte, the database the connection is bound to binds it again, whose level never
        # falls; any other binding starts its levels anew.
        assert request.connect is not None
        db_name = request.connect.db_name
        again = self._bound and db_name == self._db_name
        if again and ok.schema_level < self._schema_floor:
            malformed(
                f"A Connect-Ok of the database already bound reports level {ok.schema_level}, below the "
                f"{self._schema_floor} read before it."
            )
        self._settle(request, None)
        self._session_state = SessionState.NONE
        self._session_dirty = False
        self._authenticated = True
        self._features = request.connect.features
        self._bound = not is_blank(db_name)
        self._db_name = db_name
        self._server_version = ok.server_version
        self._server_group = ok.server_group
        self._replaced.clear()
        self._schema_level = ok.schema_level
        self._schema_floor = max(self._schema_floor, ok.schema_level) if again else ok.schema_level
        events.append(ok)
        # The new session replaces the old one, whose subscriptions end without SubscriptionEnded.
        self._drop_routes(events, None)

    def _reset(self, request: _Request, ok: ResetOk, events: list[Event]) -> None:
        if self._bound and ok.schema_level < self._schema_floor:
            malformed(f"A Reset-Ok reports level {ok.schema_level}, below the {self._schema_floor} read before it.")
        self._settle(request, None)
        self._session_state = SessionState.NONE
        self._session_dirty = False
        self._schema_level = max(self._schema_level, ok.schema_level)
        self._schema_floor = max(self._schema_floor, ok.schema_level)
        events.append(ok)
        self._drop_routes(events, None)

    def _reset_failed(self, error: ErrorFrame, events: list[Event]) -> None:
        reason = ConnectionClosedError(f"The session reset failed, so the connection is closed: {error.message}")
        reason.__cause__ = error.to_exception()
        self._fail_all(events, lambda: ConnectionClosedError(str(reason)), reason)
        self._state = ConnectionState.CLOSED
        self._end = reason
        self._out.clear()
        events.append(ConnectionClosed(reason))

    def _drop_routes(self, events: list[Event], error: MnemicError | None) -> None:
        events.extend(RouteClosed(subscription_id, error) for subscription_id in self._routes)
        self._routes.clear()

    def _fail_all(
        self,
        events: list[Event],
        make: Callable[[], MnemicError],
        error: MnemicError,
        *,
        unwritten: Callable[[], MnemicError] | None = None,
    ) -> None:
        """Fail every request still awaiting its answer: a written one with `make()`, which may leave its outcome
        unknown, and one never written, which never ran, with `unwritten()`, by default the `ConnectionClosedError` of
        a request the end kept from being sent, caused by `error`, as every later request is refused."""
        for request in list(self._in_flight.values()) + list(self._deferred):
            if request.written:
                failure = make()
                if failure is not error:
                    failure.__cause__ = error.__cause__
            elif unwritten is not None:
                failure = unwritten()
            else:
                failure = ConnectionClosedError("The connection ended before the request was written, so it never ran.")
                failure.__cause__ = error
            events.append(RequestFailed(request.id, failure, request.written))
        self._in_flight.clear()
        self._deferred.clear()
        self._queued.clear()
        self._in_flight_bytes = 0
        self._pings.clear()
        self._drop_routes(events, error)

    def _fault(self, error: ProtocolError, events: list[Event]) -> None:
        def make() -> MnemicError:
            failure = ProtocolError(str(error))
            failure.__cause__ = error
            return failure

        self._fail_all(events, make, error)
        self._state = ConnectionState.FAULTED
        self._end = error
        self._out.clear()
        events.append(ConnectionClosed(error))

    def _end_stream(self, lost: ConnectionLostError, events: list[Event]) -> None:
        def make() -> MnemicError:
            failure = ConnectionLostError(str(lost))
            failure.__cause__ = lost.__cause__
            return failure

        self._fail_all(events, make, lost)
        self._state = ConnectionState.CLOSED
        self._end = lost
        self._out.clear()
        events.append(ConnectionClosed(lost))


_CORRELATED: Final = frozenset(
    {
        Opcode.OK,
        Opcode.ERROR,
        Opcode.RESULT_SCHEMA,
        Opcode.ROW,
        Opcode.RESULT_END,
        Opcode.MQL_OK,
        Opcode.STATEMENT_ANNOTATIONS,
    }
)
