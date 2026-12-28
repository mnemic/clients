# SPDX-License-Identifier: Apache-2.0
"""Every frame of the protocol: the bodies a client builds and the bodies it parses, field by field.

Builders return a frame's body, the bytes after its opcode; `frame()` adds the length and the opcode. Parsers take a
server frame's body and refuse every body the protocol pages call malformed with a `ProtocolError`. Field names follow
the pages, in Python's spelling.
"""

from __future__ import annotations

import enum
import re
import struct
import uuid
from collections.abc import Iterable, Mapping
from dataclasses import dataclass
from typing import Final

from mnemic.errors import ErrorClass, ServerError, SessionEndedError, outcome_unknown, server_error
from mnemic.protocol import _values
from mnemic.protocol._wire import Reader, encode_text, malformed, text_u16
from mnemic.protocol.connect import SessionParameter, order_session_parameters
from mnemic.protocol.group import ServerGroup, parse_server_group, read_server_group
from mnemic.protocol.parameters import TAG_TYPES, ParameterTag, decode_value, encode_parameters
from mnemic.protocol.schema import is_blank
from mnemic.types import DateTime, MqlType, SessionState

__all__ = [
    "PROTOCOL_VERSION",
    "ChangeNotification",
    "ChangeType",
    "ConnectOk",
    "DeclaredRead",
    "ErrorFrame",
    "MqlOk",
    "Opcode",
    "PluginNotification",
    "Pong",
    "RequestOptions",
    "ResetOk",
    "ResultEnd",
    "ResultKind",
    "SchemaChanged",
    "ServerGroup",
    "SessionEnded",
    "SessionTerminated",
    "StatementAnnotations",
    "SubscriptionEnded",
    "SubscriptionKind",
    "encode_cancel_request",
    "encode_connect",
    "encode_execute_mql",
    "encode_ping",
    "encode_reset_session",
    "frame",
    "parse_change_notification",
    "parse_connect_ok",
    "parse_error",
    "parse_mql_ok",
    "parse_plugin_notification",
    "parse_pong",
    "parse_reset_ok",
    "parse_result_end",
    "parse_schema_changed",
    "parse_server_group",
    "parse_session_ended",
    "parse_session_state",
    "parse_session_terminated",
    "parse_statement_annotations",
    "parse_subscription_ended",
]

PROTOCOL_VERSION: Final = 1
MAX_SUBSCRIPTION_ID: Final = 255
MAX_PONG_ECHO: Final = 64
SUBSCRIPTION_ENDED_CODE: Final = "COLLECTION_NOT_FOUND"
"""The one code a SubscriptionEnded carries, with the class `User`."""
SESSION_TERMINATED_CODE: Final = "SESSION_TERMINATED"
"""The one code a SessionTerminated carries, with the class `Cancellation`."""
SESSION_ENDED_CODE: Final = "SESSION_ENDED"
"""The one code a SessionEnded carries, with the class `Transient`."""
MAX_ANNOTATIONS: Final = 16
MAX_ANNOTATIONS_BODY: Final = 4096
MAX_ANNOTATION_TEXT: Final = 256
_ANNOTATION_NAME: Final = re.compile(r"[a-z_][a-z0-9_]{0,62}\.[a-z_][a-z0-9_]{0,62}")
_REASON: Final = re.compile(r"[A-Z][A-Z0-9_]{0,63}")

_U32: Final = struct.Struct("<I")
_I32: Final = struct.Struct("<i")


class Opcode(enum.IntEnum):
    """The opcode byte of each frame."""

    CONNECT = 0x60
    RESET_SESSION = 0x61
    CANCEL_REQUEST = 0x62
    CONNECT_WITH_SESSION_PARAMETERS = 0x63
    PING = 0x70
    EXECUTE_MQL = 0xA0
    PONG = 0x71
    CHANGE_NOTIFICATION = 0x72
    SCHEMA_CHANGED = 0x73
    PLUGIN_NOTIFICATION = 0x74
    SESSION_TERMINATED = 0x75
    SUBSCRIPTION_ENDED = 0x76
    SESSION_ENDED = 0x77
    SERVER_GROUP = 0x78
    OK = 0x80
    ERROR = 0x81
    RESULT_END = 0xA2
    MQL_OK = 0xA3
    ROW = 0xA4
    RESULT_SCHEMA = 0xA5
    STATEMENT_ANNOTATIONS = 0xA6


SERVER_OPCODES: Final = frozenset(
    {
        Opcode.PONG,
        Opcode.CHANGE_NOTIFICATION,
        Opcode.SCHEMA_CHANGED,
        Opcode.PLUGIN_NOTIFICATION,
        Opcode.SESSION_TERMINATED,
        Opcode.SUBSCRIPTION_ENDED,
        Opcode.SESSION_ENDED,
        Opcode.SERVER_GROUP,
        Opcode.STATEMENT_ANNOTATIONS,
        Opcode.OK,
        Opcode.ERROR,
        Opcode.RESULT_END,
        Opcode.MQL_OK,
        Opcode.ROW,
        Opcode.RESULT_SCHEMA,
    }
)


class ResultKind(enum.IntEnum):
    """What an MqlOk reports."""

    AFFECTED_COUNT = 1
    """The statement counts the documents it changed; the count may be zero."""
    DONE = 2
    """Done, with no count."""


class SubscriptionKind(enum.IntEnum):
    """What a subscription receives, as the MqlOk answering its `SUBSCRIBE` names it."""

    CHANGE = 1
    """`SUBSCRIBE TO …`: ChangeNotification without a source, and possibly SubscriptionEnded."""
    DEPENDENCY = 2
    """`SUBSCRIBE TO DEPENDENCY …`: ChangeNotification with a source, and possibly SubscriptionEnded."""
    PLUGIN = 3
    """`SUBSCRIBE TO PLUGIN … CHANNEL …`: PluginNotification, ending only with its session or `UNSUBSCRIBE`."""


class ChangeType(enum.StrEnum):
    """The kind of change a change notification reports, by its exact name."""

    INSERT = "Insert"
    UPDATE = "Update"
    DELETE = "Delete"
    TEMPORAL_END = "TemporalEnd"
    INSERT_VERSION = "InsertVersion"
    VERSION_ACTIVATED = "VersionActivated"
    VERSION_EXPIRED = "VersionExpired"
    SEAL = "Seal"
    UNSEAL = "Unseal"


_CHANGE_TYPES: Final = {change.value: change for change in ChangeType}


@dataclass(frozen=True, slots=True)
class DeclaredRead:
    """What a request that declares its statement a read says of the data it may be answered from."""

    max_staleness_ms: int = 0
    """The milliseconds the data may be behind, 0 to 3,600,000; 0 asks for current data."""
    min_position: int | None = None
    """The position the data must have reached, 0 to 9,223,372,036,854,775,807, or `None` for none."""

    def __post_init__(self) -> None:
        if not 0 <= self.max_staleness_ms <= 3_600_000:
            raise ValueError(f"The age of a read's data lies from 0 to 3600000 ms, not {self.max_staleness_ms}.")
        if self.min_position is not None and not 0 <= self.min_position <= 0x7FFFFFFFFFFFFFFF:
            raise ValueError(f"A position lies from 0 to 9223372036854775807, not {self.min_position}.")


@dataclass(frozen=True, slots=True)
class RequestOptions:
    """How a statement is answered, its total count, its read sources, which page of it and what its failure says of a
    commit, and which transaction it commits in.

    None of them changes what the statement computes.
    """

    include_total_count: bool = False
    """The answer's ResultEnd carries the number of rows the statement returns."""
    read_sources: bool = False
    """The result schema carries the read sources of its columns."""
    page_offset: int | None = None
    """The offset of the page's first row, 0 to 2,147,483,647; given with `page_limit`."""
    page_limit: int | None = None
    """The number of rows in the page, 1 to 2,147,483,647; given with `page_offset`."""
    report_commit_outcome: bool = False
    """An error answering the statement says whether its failure left a commit in doubt, and is then a
    `TransactionOutcomeUnknownError` naming the transaction. A server of the 1.0 releases refuses the statement as
    malformed, so set it only for a server known to take it."""
    tx_id: uuid.UUID | None = None
    """The transaction the statement commits in on its own, so the program knows it before the commit. The server
    refuses it, and ends what the session holds, inside a transaction or a migration. It identifies the commit and
    deduplicates nothing."""
    read: DeclaredRead | None = None
    """Declares that the statement only reads, and how old its data may be: the server refuses a statement that writes
    with `User / INVALID_STATEMENT` before it runs, and one inside a transaction. A server of the 1.0 releases refuses
    the request as malformed, so set it only for a server that told of its server group."""

    def __post_init__(self) -> None:
        if (self.page_offset is None) != (self.page_limit is None):
            raise ValueError("A page needs both page_offset and page_limit.")
        if self.page_offset is not None and not 0 <= self.page_offset <= 0x7FFFFFFF:
            raise ValueError(f"A page offset lies from 0 to 2147483647, not {self.page_offset}.")
        if self.page_limit is not None and not 1 <= self.page_limit <= 0x7FFFFFFF:
            raise ValueError(f"A page limit lies from 1 to 2147483647, not {self.page_limit}.")
        if self.tx_id is not None and not self.tx_id.int:
            raise ValueError("The transaction a statement names is not the all-zero identifier.")
        if self.tx_id is not None and self.read is not None:
            raise ValueError("A declared read commits nothing, so it names no transaction.")

    @property
    def flags(self) -> int:
        """The `flags` byte of the ExecuteMql that carries these options."""
        return (
            (0x01 if self.include_total_count else 0)
            | (0x02 if self.read_sources else 0)
            | (0x04 if self.page_offset is not None else 0)
            | (0x08 if self.report_commit_outcome else 0)
            | (0x10 if self.tx_id is not None else 0)
            | (0x20 if self.read is not None else 0)
        )


DEFAULT_OPTIONS: Final = RequestOptions()


def frame(opcode: int, body: bytes) -> bytes:
    """A whole frame: the length, which counts the opcode and the body, then the opcode, then the body."""
    return _I32.pack(len(body) + 1) + bytes((opcode,)) + body


def _request_id(request_id: int) -> bytes:
    if not 1 <= request_id <= 0xFFFFFFFF:
        raise ValueError(f"A request identifier is a nonzero unsigned 32-bit integer, not {request_id}.")
    return _U32.pack(request_id)


# Client frames


def encode_connect(
    request_id: int,
    db_name: str,
    user: str,
    password: str,
    features: int = 0,
    parameters: Iterable[SessionParameter] = (),
) -> bytes:
    """A Connect body: protocol version 1, then the database name, the user name, the password and the features asked
    for, left out when none is; and with any `parameters` a ConnectWithSessionParameters body, whose features are
    always present and whose parameters follow them in order."""
    ordered = order_session_parameters(parameters)
    parts = [
        _request_id(request_id),
        struct.pack("<H", PROTOCOL_VERSION),
        text_u16(db_name, "The database name"),
        text_u16(user, "The user name"),
        text_u16(password, "The password"),
    ]
    if features or ordered:
        parts.append(_U32.pack(features))
    if ordered:
        parts.append(struct.pack("<H", len(ordered)))
    for parameter in ordered:
        parts.append(b"\x01" if parameter.optional else b"\x00")
        parts.append(text_u16(parameter.name, "A session parameter's name"))
        parts.append(text_u16(parameter.value, "A session parameter's value"))
    return b"".join(parts)


def encode_reset_session(request_id: int) -> bytes:
    """A ResetSession body: the request identifier and nothing else."""
    return _request_id(request_id)


def encode_cancel_request(target_request_id: int) -> bytes:
    """A CancelRequest body: the identifier of the ExecuteMql to cancel."""
    return _request_id(target_request_id)


def encode_ping(payload: bytes = b"") -> bytes:
    """A Ping body: opaque bytes, which the Pong echoes cut to their first 64."""
    return bytes(payload)


def encode_execute_mql(
    request_id: int,
    mql: str,
    parameters: Mapping[str, object] | None = None,
    options: RequestOptions | None = None,
) -> bytes:
    """An ExecuteMql body: the identifier, the delivery options, the statement's text and its parameters."""
    options = options or DEFAULT_OPTIONS
    text = encode_text(mql, "The statement's text")
    parts = [_request_id(request_id), bytes((options.flags,))]
    if options.page_offset is not None:
        assert options.page_limit is not None
        parts.append(struct.pack("<ii", options.page_offset, options.page_limit))
    if options.tx_id is not None:
        parts.append(options.tx_id.bytes)
    if options.read is not None:
        position = options.read.min_position
        parts.append(struct.pack("<Iq", options.read.max_staleness_ms, -1 if position is None else position))
    parts.append(_I32.pack(len(text)))
    parts.append(text)
    parts.append(encode_parameters(parameters))
    return b"".join(parts)


# Server frames


@dataclass(frozen=True, slots=True)
class ConnectOk:
    """The Ok frame answering a successful Connect."""

    request_id: int
    schema_level: int
    protocol_version: int
    server_version: str
    server_group: ServerGroup | None = None
    """The server's report of its group, when it has one and the Connect asked for it."""


@dataclass(frozen=True, slots=True)
class ResetOk:
    """The Ok frame answering a successful ResetSession."""

    request_id: int
    schema_level: int


@dataclass(frozen=True, slots=True)
class ErrorFrame:
    """An Error frame: a request failed or was refused."""

    request_id: int
    session_state: SessionState
    message: str
    error_class: ErrorClass
    code: str
    outcome: int | None = None
    """For a request that asked for its commit outcome, `1` when the commit of `tx_id` may have taken effect and `0`
    when the failure left nothing in doubt; `None` for any other, and for an answer of a server that does not know the
    option."""
    tx_id: uuid.UUID | None = None

    def to_exception(self) -> ServerError:
        """The exception of the error's class, which is a `TransactionOutcomeUnknownError` too when it leaves a commit
        in doubt."""
        if self.tx_id is not None:
            return outcome_unknown(self.message, self.error_class, self.code, self.tx_id, self.session_state)
        return server_error(self.message, self.error_class, self.code, self.session_state)


@dataclass(frozen=True, slots=True)
class ResultEnd:
    """The frame that ends an answer with rows."""

    request_id: int
    session_state: SessionState
    statement_outcome: bool
    """False: the rows of a query. True: the rows of a statement that ran to completion, such as a `RETURNING`."""
    total_count: int
    """The total count when the request asked for it; -1 for none."""


@dataclass(frozen=True, slots=True)
class MqlOk:
    """The frame answering a statement that returns no rows."""

    request_id: int
    session_state: SessionState
    result_kind: ResultKind
    affected_count: int
    message: str
    tx_id: uuid.UUID | None
    subscription_id: str | None
    subscription_kind: SubscriptionKind | None = None
    """The kind of the subscription `subscription_id` names; present exactly when it is."""


@dataclass(frozen=True, slots=True)
class Pong:
    """The answer to a Ping: its payload, cut to its first 64 bytes."""

    echo: bytes


@dataclass(frozen=True, slots=True)
class ChangeNotification:
    """A committed change to a document a change subscription watches: its key, never its contents."""

    subscription_id: str
    collection: str
    key: object
    key_type: MqlType
    change_type: ChangeType
    timestamp: DateTime
    """The instant of the commit, or of the temporal boundary that caused the change, at offset 0."""
    source_collection: str | None
    source_key: object
    source_key_type: MqlType | None


@dataclass(frozen=True, slots=True)
class SchemaChanged:
    """A committed migration raised the bound database's schema level."""

    schema_level: int


@dataclass(frozen=True, slots=True)
class PluginNotification:
    """An event a plugin emitted on a channel a plugin subscription watches."""

    subscription_id: str
    plugin_id: uuid.UUID
    channel: str
    payload: bytes


@dataclass(frozen=True, slots=True)
class SubscriptionEnded:
    """The server ended a change subscription while the session continues."""

    subscription_id: str
    message: str
    error_class: ErrorClass
    code: str

    def to_exception(self) -> ServerError:
        return server_error(self.message, self.error_class, self.code)


@dataclass(frozen=True, slots=True)
class SessionTerminated:
    """The last frame of a connection whose session the server ended."""

    message: str
    error_class: ErrorClass
    code: str

    def to_exception(self) -> ServerError:
        return server_error(self.message, self.error_class, self.code)


@dataclass(frozen=True, slots=True)
class SessionEnded:
    """The last frame of a connection whose session a server plugin ended for a reason of its own, once the session ran
    no request and held no transaction or migration; none of the requests it fails ran."""

    reason: str
    """The plugin's reason, a stable code such as `MAINTENANCE`."""
    message: str
    error_class: ErrorClass
    code: str

    def to_exception(self) -> ServerError:
        """A `SessionEndedError` with the plugin's reason."""
        return SessionEndedError(self.message, error_class=self.error_class, code=self.code, reason=self.reason)


@dataclass(frozen=True, slots=True)
class StatementAnnotations:
    """The values server plugins set on the answer to a statement, each a name and a `str`, an `int` or a `bool`, in the
    order each name was first set; it comes right before the answer's terminal frame and ends nothing."""

    request_id: int
    annotations: tuple[tuple[str, str | int | bool], ...]


def parse_session_state(value: int) -> SessionState:
    """The session-state byte: bits 0x01 to 0x10, with at most one of transaction, joined transaction and migration."""
    if value & ~0x1F or bin(value & 0x07).count("1") > 1:
        malformed(f"{value:#04x} is no session state.")
    return SessionState(value)


def _subscription_id(reader: Reader) -> str:
    length = reader.u16("the subscription identifier's length")
    if not 1 <= length <= MAX_SUBSCRIPTION_ID:
        malformed(f"A subscription identifier is {length} bytes, outside 1 to 255.")
    return reader.text(length, "the subscription identifier")


def _error_class(reader: Reader) -> ErrorClass:
    value = reader.u8("the error class")
    if value > ErrorClass.INTERNAL:
        malformed(f"{value} is no error class.")
    return ErrorClass(value)


def _code(reader: Reader) -> str:
    length = reader.u8("the error code's length")
    if length == 0:
        malformed("An error code is empty.")
    return reader.text(length, "the error code")


def parse_connect_ok(body: bytes, *, with_group: bool = False) -> ConnectOk:
    """A Connect-Ok; `with_group` for one answering a Connect that asked for the server's group, which may end with a
    report."""
    reader = Reader(body, "A Connect-Ok")
    request_id = reader.u32("the request identifier")
    schema_level = reader.i32("the schema level")
    if schema_level < 0:
        malformed(f"A Connect-Ok reports the negative schema level {schema_level}.")
    version = reader.u16("the protocol version")
    if version != PROTOCOL_VERSION:
        malformed(f"A Connect-Ok reports protocol version {version}; this client speaks only version 1.")
    server_version = reader.text_u16("the server version")
    group = read_server_group(reader) if with_group and reader.remaining else None
    reader.finish()
    if is_blank(server_version):
        malformed("A Connect-Ok's server version is empty or white space.")
    return ConnectOk(request_id, schema_level, version, server_version, group)


def parse_reset_ok(body: bytes) -> ResetOk:
    reader = Reader(body, "A Reset-Ok")
    request_id = reader.u32("the request identifier")
    schema_level = reader.i32("the schema level")
    if schema_level < 0:
        malformed(f"A Reset-Ok reports the negative schema level {schema_level}.")
    reader.finish()
    return ResetOk(request_id, schema_level)


def parse_error(body: bytes, *, with_outcome: bool = False) -> ErrorFrame:
    """An Error; `with_outcome` for one answering a request that asked for its commit outcome, which ends with it. One
    that ends after its code, whatever the code, is the answer of a server that does not know the option or had not read
    the request, and names no transaction."""
    reader = Reader(body, "An Error")
    request_id = reader.u32("the request identifier")
    state = parse_session_state(reader.u8("the session state"))
    message = reader.text_u16("the message")
    error_class = _error_class(reader)
    code = _code(reader)
    outcome: int | None = None
    tx_id: uuid.UUID | None = None
    if with_outcome and reader.remaining:
        outcome = int(reader.marker("the commit outcome"))
        if outcome:
            tx_id = reader.guid("the transaction identifier")
            if not tx_id.int:
                malformed("An Error names the all-zero transaction.")
    reader.finish()
    return ErrorFrame(request_id, state, message, error_class, code, outcome, tx_id)


def parse_result_end(body: bytes) -> ResultEnd:
    reader = Reader(body, "A ResultEnd")
    request_id = reader.u32("the request identifier")
    state = parse_session_state(reader.u8("the session state"))
    outcome = reader.u8("the statement outcome")
    if outcome > 1:
        malformed(f"A ResultEnd has the statement outcome {outcome}.")
    total = reader.i64("the total count")
    if total < -1:
        malformed(f"A ResultEnd has the total count {total}.")
    reader.finish()
    return ResultEnd(request_id, state, outcome == 1, total)


def parse_mql_ok(body: bytes) -> MqlOk:
    reader = Reader(body, "An MqlOk")
    request_id = reader.u32("the request identifier")
    state = parse_session_state(reader.u8("the session state"))
    kind = reader.u8("the result kind")
    if kind not in (ResultKind.AFFECTED_COUNT, ResultKind.DONE):
        malformed(f"An MqlOk has the result kind {kind}.")
    count = reader.i64("the affected count")
    if count < 0:
        malformed(f"An MqlOk has the negative affected count {count}.")
    if kind == ResultKind.DONE and count != 0:
        malformed("An MqlOk of kind done has a nonzero count.")
    message = reader.text_u16("the message")
    tx_id = reader.guid("the transaction identifier") if reader.marker("the transaction marker") else None
    subscription_id = None
    subscription_kind = None
    if reader.marker("the subscription marker"):
        subscription_id = _subscription_id(reader)
        value = reader.u8("the subscription kind")
        if value not in _SUBSCRIPTION_KINDS:
            malformed(f"An MqlOk names the subscription kind {value}, which is none of 1, 2 and 3.")
        subscription_kind = SubscriptionKind(value)
    reader.finish()
    return MqlOk(request_id, state, ResultKind(kind), count, message, tx_id, subscription_id, subscription_kind)


_SUBSCRIPTION_KINDS: Final = frozenset(kind.value for kind in SubscriptionKind)


def parse_pong(body: bytes) -> Pong:
    if len(body) > MAX_PONG_ECHO:
        malformed(f"A Pong echoes {len(body)} bytes, more than the 64 the server keeps.")
    return Pong(bytes(body))


_KEY_TAGS: Final = frozenset(
    {
        ParameterTag.INT8,
        ParameterTag.INT16,
        ParameterTag.INT32,
        ParameterTag.INT64,
        ParameterTag.GUID,
        ParameterTag.STRING,
        ParameterTag.BYTES,
    }
)


def _key(reader: Reader) -> tuple[object, MqlType]:
    tag = reader.u8("a document key's tag")
    if tag not in _KEY_TAGS:
        malformed(f"A document key has the tag {tag}, which names no primary-key type.")
    key_type = TAG_TYPES[tag]
    assert key_type is not None
    return decode_value(tag, reader), key_type


def parse_change_notification(body: bytes) -> ChangeNotification:
    reader = Reader(body, "A ChangeNotification")
    subscription_id = _subscription_id(reader)
    collection = reader.text_u16("the collection")
    key, key_type = _key(reader)
    change_name = reader.text_u16("the change type")
    change_type = _CHANGE_TYPES.get(change_name)
    if change_type is None:
        malformed(f"{change_name!r} is no change type.")
    timestamp = DateTime(_values.check_ticks(reader.i64("the timestamp"), "A ChangeNotification"))
    source_collection = None
    source_key: object = None
    source_key_type = None
    if reader.marker("the source marker"):
        source_collection = reader.text_u16("the source collection")
        source_key, source_key_type = _key(reader)
    reader.finish()
    return ChangeNotification(
        subscription_id,
        collection,
        key,
        key_type,
        change_type,
        timestamp,
        source_collection,
        source_key,
        source_key_type,
    )


def parse_schema_changed(body: bytes) -> SchemaChanged:
    reader = Reader(body, "A SchemaChanged")
    level = reader.i32("the schema level")
    if level < 0:
        malformed(f"A SchemaChanged reports the negative schema level {level}.")
    reader.finish()
    return SchemaChanged(level)


def parse_plugin_notification(body: bytes) -> PluginNotification:
    reader = Reader(body, "A PluginNotification")
    subscription_id = _subscription_id(reader)
    plugin_id = reader.guid("the plugin identity")
    channel = reader.text_u16("the channel")
    payload = reader.bytes_i32("the payload")
    reader.finish()
    return PluginNotification(subscription_id, plugin_id, channel, payload)


def parse_subscription_ended(body: bytes) -> SubscriptionEnded:
    reader = Reader(body, "A SubscriptionEnded")
    subscription_id = _subscription_id(reader)
    message = reader.text_u16("the message")
    error_class = _error_class(reader)
    code = _code(reader)
    reader.finish()
    if error_class is not ErrorClass.USER or code != SUBSCRIPTION_ENDED_CODE:
        malformed(f"A SubscriptionEnded carries {error_class.mql_name}/{code}, not User/{SUBSCRIPTION_ENDED_CODE}.")
    return SubscriptionEnded(subscription_id, message, error_class, code)


def parse_session_terminated(body: bytes) -> SessionTerminated:
    reader = Reader(body, "A SessionTerminated")
    message = reader.text_u16("the message")
    error_class = _error_class(reader)
    code = _code(reader)
    reader.finish()
    if error_class is not ErrorClass.CANCELLATION or code != SESSION_TERMINATED_CODE:
        malformed(
            f"A SessionTerminated carries {error_class.mql_name}/{code}, not Cancellation/{SESSION_TERMINATED_CODE}."
        )
    return SessionTerminated(message, error_class, code)


def parse_session_ended(body: bytes) -> SessionEnded:
    reader = Reader(body, "A SessionEnded")
    reason = reader.text_u8("the reason")
    if not _REASON.fullmatch(reason):
        malformed("A SessionEnded's reason is not 1 to 64 of A to Z, 0 to 9 and _, starting with a letter.")
    message = reader.text_u16("the message")
    error_class = _error_class(reader)
    code = _code(reader)
    reader.finish()
    if error_class is not ErrorClass.TRANSIENT or code != SESSION_ENDED_CODE:
        malformed(f"A SessionEnded carries {error_class.mql_name}/{code}, not Transient/{SESSION_ENDED_CODE}.")
    return SessionEnded(reason, message, error_class, code)


def parse_statement_annotations(body: bytes) -> StatementAnnotations:
    if len(body) > MAX_ANNOTATIONS_BODY:
        malformed(f"A StatementAnnotations of {len(body)} bytes is longer than {MAX_ANNOTATIONS_BODY}.")
    reader = Reader(body, "A StatementAnnotations")
    request_id = reader.u32("the request identifier")
    count = reader.u8("the number of values")
    if not 1 <= count <= MAX_ANNOTATIONS:
        malformed(f"A StatementAnnotations carries {count} values, outside 1 to {MAX_ANNOTATIONS}.")
    values: dict[str, str | int | bool] = {}
    for _ in range(count):
        name = reader.text_u8("a value's name")
        if not _ANNOTATION_NAME.fullmatch(name):
            malformed(f"The value name {name!r} is not a namespace, a dot and a name.")
        if name in values:
            malformed(f"A StatementAnnotations names the value {name!r} twice.")
        values[name] = _annotation(reader)
    reader.finish()
    return StatementAnnotations(request_id, tuple(values.items()))


def _annotation(reader: Reader) -> str | int | bool:
    tag = reader.u8("a value's tag")
    if tag == 1:
        length = reader.i32("a value's text length")
        if not 0 <= length <= MAX_ANNOTATION_TEXT:
            malformed(f"A value's text is {length} bytes, outside 0 to {MAX_ANNOTATION_TEXT}.")
        return reader.text(length, "a value's text")
    if tag == 3:
        return reader.i64("a value's integer")
    if tag == 5:
        return reader.marker("a value's flag")
    malformed(f"A value has the tag {tag}, which is none of text, integer and flag.")
