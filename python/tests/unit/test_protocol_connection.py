# SPDX-License-Identifier: Apache-2.0
"""The connection state machine against the rules of the protocol pages, replayed through the scenario harness."""

from __future__ import annotations

import struct
import uuid
from collections.abc import Callable

import pytest

from mnemic.errors import (
    ConnectionClosedError,
    ConnectionLostError,
    ErrorClass,
    InterfaceError,
    ProtocolError,
    ResourcePressureError,
    SessionTerminatedError,
)
from mnemic.protocol.connection import MAX_PENDING_REQUESTS, ConnectionState
from mnemic.protocol.events import ConnectionClosed, RequestFailed, RouteClosed, RowReceived, SchemaReceived
from mnemic.protocol.frames import (
    ChangeNotification,
    ConnectOk,
    DeclaredRead,
    ErrorFrame,
    MqlOk,
    Opcode,
    Pong,
    RequestOptions,
    ResetOk,
    ResultEnd,
    SchemaChanged,
    SessionTerminated,
    SubscriptionEnded,
    SubscriptionKind,
    frame,
)
from mnemic.protocol.framing import MAX_FRAME_LENGTH
from mnemic.types import SessionState
from support import harness
from support.harness import Scenario


def _faulted_with(scenario: Scenario, *request_ids: int) -> None:
    closed = scenario.of_type(ConnectionClosed)
    assert closed, "the connection did not close"
    assert isinstance(closed[-1].error, ProtocolError)
    assert scenario.protocol.state is ConnectionState.FAULTED
    failures = scenario.failures()
    assert sorted(failures) == sorted(request_ids)
    for failure in failures.values():
        if failure.written:
            assert isinstance(failure.error, ProtocolError)
        else:
            # Never written, it never ran: the fault kept it from being sent.
            assert isinstance(failure.error, ConnectionClosedError)
            assert isinstance(failure.error.__cause__, ProtocolError)


def _change(subscription_id: str, *, source: bool = False) -> bytes:
    return harness.change_notification(subscription_id, source=source)


def _plugin(subscription_id: str) -> bytes:
    return harness.plugin_notification(subscription_id)


def _ended(subscription_id: str) -> bytes:
    return harness.subscription_ended(subscription_id)


def _subscribed(
    scenario: Scenario, subscription_id: str = "sub_1", kind: SubscriptionKind = SubscriptionKind.CHANGE
) -> None:
    request_id = scenario.execute("SUBSCRIBE TO [Shop].[Orders]")
    scenario.written()
    scenario.server(
        harness.mql_ok(request_id, state=0x10, subscription_id=subscription_id, subscription_kind=int(kind))
    )


# Request identifiers


def test_request_identifiers_count_up_from_one_across_every_request() -> None:
    scenario = Scenario()
    assert scenario.connect() == 1
    assert scenario.execute() == 2
    assert scenario.protocol.reset_session() == 3
    written = scenario.written()
    assert written[5:9] == struct.pack("<I", 1)


def test_used_identifiers_refuse_the_next_request() -> None:
    scenario = Scenario()
    scenario.connected()
    scenario.protocol._next_id = 0xFFFFFFFF
    assert scenario.execute() == 0xFFFFFFFF
    with pytest.raises(InterfaceError, match="every request identifier"):
        scenario.execute()


# The frame size limits


def test_frame_over_the_limit_before_connect_is_refused_before_it_is_written() -> None:
    scenario = Scenario()
    with pytest.raises(ValueError, match="16384"):
        scenario.connect(password="x" * 16_400)
    with pytest.raises(ValueError, match="16384"):
        scenario.execute("FROM [A].[B] WHERE [X] = '" + "x" * 16_400 + "'")
    assert scenario.written() == b""


def test_frame_limit_rises_once_a_connect_succeeded() -> None:
    scenario = Scenario()
    scenario.connected()
    scenario.execute("FROM [A].[B] WHERE [X] = '" + "x" * 100_000 + "'")
    assert len(scenario.written()) > 100_000
    with pytest.raises(ValueError, match="16777216"):
        scenario.execute("x" * MAX_FRAME_LENGTH)


@pytest.mark.parametrize("length", [0, -1, MAX_FRAME_LENGTH + 1])
def test_length_outside_its_limits_faults_as_soon_as_its_four_bytes_arrive(length: int) -> None:
    scenario = Scenario()
    scenario.connected()
    request_id = scenario.execute()
    scenario.server_bytes(struct.pack("<i", length))
    _faulted_with(scenario, request_id)


# The answer grammar


def test_answer_for_a_request_never_sent_faults() -> None:
    scenario = Scenario()
    scenario.connected()
    request_id = scenario.execute()
    scenario.server(harness.mql_ok(request_id + 5))
    _faulted_with(scenario, request_id)


def test_answer_naming_request_zero_faults() -> None:
    scenario = Scenario()
    scenario.connected()
    request_id = scenario.execute()
    scenario.server(harness.error(0))
    _faulted_with(scenario, request_id)


def test_second_answer_for_a_settled_request_faults() -> None:
    scenario = Scenario()
    scenario.connected()
    first = scenario.execute()
    second = scenario.execute()
    scenario.server(harness.mql_ok(first), harness.mql_ok(first))
    _faulted_with(scenario, second)


def test_answer_too_short_to_carry_a_request_identifier_faults() -> None:
    scenario = Scenario()
    scenario.connected()
    request_id = scenario.execute()
    scenario.server(frame(Opcode.MQL_OK, b"\x01\x00"))
    _faulted_with(scenario, request_id)


@pytest.mark.parametrize(
    "answer",
    [
        pytest.param(lambda rid: [harness.row(rid, harness.int32_row(1))], id="row before schema"),
        pytest.param(lambda rid: [harness.result_end(rid)], id="end before schema"),
        pytest.param(
            lambda rid: [harness.result_schema(rid, harness.INT32_ID_SCHEMA)] * 2,
            id="second schema",
        ),
        pytest.param(
            lambda rid: [harness.result_schema(rid, harness.INT32_ID_SCHEMA), harness.mql_ok(rid)],
            id="MqlOk after schema",
        ),
        pytest.param(lambda rid: [harness.connect_ok(rid)], id="Ok answering an ExecuteMql"),
        pytest.param(
            lambda rid: [harness.result_schema(rid, harness.INT32_ID_SCHEMA), harness.row(rid, b"\x00\x01")],
            id="row that does not fit its schema",
        ),
    ],
)
def test_statement_answer_out_of_its_grammar_faults(answer: Callable[[int], list[bytes]]) -> None:
    scenario = Scenario()
    scenario.connected()
    request_id = scenario.execute()
    scenario.server(*answer(request_id))
    _faulted_with(scenario, request_id)


@pytest.mark.parametrize(
    "answer",
    [
        pytest.param(harness.mql_ok, id="MqlOk"),
        pytest.param(lambda rid: harness.result_schema(rid, harness.INT32_ID_SCHEMA), id="ResultSchema"),
        pytest.param(lambda rid: harness.row(rid, harness.int32_row(1)), id="Row"),
        pytest.param(harness.result_end, id="ResultEnd"),
    ],
)
@pytest.mark.parametrize("control", ["connect", "reset"])
def test_statement_answer_to_a_connect_or_reset_faults(answer: Callable[[int], bytes], control: str) -> None:
    scenario = Scenario()
    if control == "connect":
        request_id = scenario.connect()
    else:
        scenario.connected()
        request_id = scenario.protocol.reset_session()
    scenario.server(answer(request_id))
    _faulted_with(scenario, request_id)


def test_reset_ok_answering_a_connect_faults() -> None:
    scenario = Scenario()
    request_id = scenario.connect()
    scenario.server(harness.reset_ok(request_id))
    _faulted_with(scenario, request_id)


def test_connect_ok_of_another_protocol_version_faults() -> None:
    scenario = Scenario()
    request_id = scenario.connect()
    body = struct.pack("<IiHH", request_id, 0, 2, 5) + b"1.0.0"
    scenario.server(frame(Opcode.OK, body))
    _faulted_with(scenario, request_id)


def test_answer_ahead_of_an_earlier_request_faults() -> None:
    scenario = Scenario()
    scenario.connected()
    first = scenario.execute()
    second = scenario.execute()
    scenario.server(harness.mql_ok(second))
    _faulted_with(scenario, first, second)


def test_queue_full_refusal_may_overtake_earlier_answers() -> None:
    scenario = Scenario()
    scenario.connected()
    first = scenario.execute()
    second = scenario.execute()
    events = scenario.server(
        harness.error(second, "REQUEST_QUEUE_FULL", error_class=ErrorClass.RESOURCE_PRESSURE),
        harness.mql_ok(first),
    )
    assert [type(event) for event in events] == [ErrorFrame, MqlOk]
    assert isinstance(events[0], ErrorFrame)
    assert isinstance(events[0].to_exception(), ResourcePressureError)
    assert not scenario.faulted


def test_total_count_the_request_did_not_ask_for_faults() -> None:
    scenario = Scenario()
    scenario.connected()
    request_id = scenario.execute()
    scenario.server(harness.result_schema(request_id, harness.INT32_ID_SCHEMA), harness.result_end(request_id, total=4))
    _faulted_with(scenario, request_id)


def test_total_count_the_request_asked_for_is_reported() -> None:
    scenario = Scenario()
    scenario.connected()
    request_id = scenario.execute(options=RequestOptions(include_total_count=True))
    events = scenario.server(
        harness.result_schema(request_id, harness.INT32_ID_SCHEMA), harness.result_end(request_id, total=4)
    )
    assert isinstance(events[-1], ResultEnd)
    assert events[-1].total_count == 4


def test_error_after_rows_ends_the_answer() -> None:
    scenario = Scenario()
    scenario.connected()
    request_id = scenario.execute()
    events = scenario.server(
        harness.result_schema(request_id, harness.INT32_ID_SCHEMA),
        harness.row(request_id, harness.int32_row(1)),
        harness.error(request_id, "DIVISION_BY_ZERO"),
    )
    assert [type(event) for event in events] == [SchemaReceived, RowReceived, ErrorFrame]
    assert scenario.protocol.pending_requests == 0


@pytest.mark.parametrize("opcode", [0x00, Opcode.CONNECT, Opcode.EXECUTE_MQL, Opcode.PING, 0xFF])
def test_opcode_a_server_does_not_send_faults(opcode: int) -> None:
    scenario = Scenario()
    scenario.connected()
    request_id = scenario.execute()
    scenario.server(frame(opcode, struct.pack("<I", request_id)))
    _faulted_with(scenario, request_id)


def test_frames_cut_at_every_byte_give_the_same_events() -> None:
    whole = Scenario()
    whole.connected()
    split = Scenario()
    split.connected()
    stream = b""
    for scenario in (whole, split):
        request_id = scenario.execute()
        stream = (
            harness.result_schema(request_id, harness.INT32_ID_SCHEMA)
            + harness.row(request_id, harness.int32_row(7))
            + harness.result_end(request_id)
        )
    whole.server_bytes(stream)
    for index in range(len(stream)):
        split.server_bytes(stream[index : index + 1])
    assert [type(event) for event in whole.events] == [type(event) for event in split.events]
    assert whole.of_type(RowReceived)[-1].row[0] == split.of_type(RowReceived)[-1].row[0] == 7


# The end of the stream


def test_end_of_stream_inside_a_frame_faults() -> None:
    scenario = Scenario()
    scenario.connected()
    request_id = scenario.execute()
    scenario.server_bytes(harness.mql_ok(request_id)[:-1])
    scenario.eof()
    _faulted_with(scenario, request_id)


def test_end_of_stream_between_frames_leaves_the_outcome_unknown() -> None:
    scenario = Scenario()
    scenario.connected()
    first = scenario.execute()
    second = scenario.execute()
    scenario.written()
    scenario.server(harness.mql_ok(first))
    scenario.eof()
    failures = scenario.failures()
    assert list(failures) == [second]
    assert isinstance(failures[second].error, ConnectionLostError)
    assert failures[second].written
    assert scenario.protocol.state is ConnectionState.CLOSED
    with pytest.raises(InterfaceError, match="closed"):
        scenario.execute()


def _end_of_stream(scenario: Scenario) -> None:
    scenario.events.extend(scenario.protocol.receive_eof())


def _transport_failed(scenario: Scenario) -> None:
    scenario.events.extend(scenario.protocol.connection_lost(ConnectionResetError("reset")))


def _fault(scenario: Scenario) -> None:
    scenario.events.extend(scenario.protocol.receive_data(frame(0x99, b"")))


def _terminated(scenario: Scenario) -> None:
    scenario.events.extend(scenario.protocol.receive_data(harness.session_terminated()))


def _closed_here(scenario: Scenario) -> None:
    scenario.events.extend(scenario.protocol.close())


@pytest.mark.parametrize(
    ("end", "written_error", "unwritten_error"),
    [
        pytest.param(_end_of_stream, ConnectionLostError, ConnectionClosedError, id="end-of-stream"),
        pytest.param(_transport_failed, ConnectionLostError, ConnectionClosedError, id="transport-failed"),
        pytest.param(_fault, ProtocolError, ConnectionClosedError, id="fault"),
        pytest.param(_terminated, SessionTerminatedError, SessionTerminatedError, id="session-terminated"),
        pytest.param(_closed_here, ConnectionClosedError, ConnectionClosedError, id="closed-here"),
    ],
)
def test_a_request_is_written_once_the_transport_took_it(
    end: Callable[[Scenario], None], written_error: type[Exception], unwritten_error: type[Exception]
) -> None:
    """A request is written once `data_to_send` handed its frame to the transport, whatever the transport reads
    meanwhile: one whose frame was still queued when the connection ended never reached the server, so it fails as
    kept from being sent, and nothing queued is sent after the end."""
    scenario = Scenario()
    scenario.connected()
    taken = scenario.execute()
    scenario.written()
    queued = scenario.execute()
    scenario.protocol.cancel(queued)
    end(scenario)
    failures = scenario.failures()
    assert (failures[taken].written, failures[queued].written) == (True, False)
    assert isinstance(failures[taken].error, written_error)
    assert type(failures[queued].error) is unwritten_error
    assert scenario.written() == b""


# The pending-request window


def test_window_holds_sixty_four_requests_and_writes_the_next_when_one_settles() -> None:
    scenario = Scenario()
    scenario.connected()
    ids = [scenario.execute() for _ in range(MAX_PENDING_REQUESTS + 1)]
    written = scenario.written()
    assert written.count(b"FROM [Kit].[Scalars]") == MAX_PENDING_REQUESTS
    scenario.server(harness.mql_ok(ids[0]))
    assert scenario.written().count(b"FROM [Kit].[Scalars]") == 1
    assert scenario.protocol.pending_requests == MAX_PENDING_REQUESTS


def test_window_holds_sixteen_mebibytes_of_bodies() -> None:
    scenario = Scenario()
    scenario.connected()
    big = "x" * 9_000_000
    first = scenario.execute(big)
    scenario.execute(big)
    assert scenario.written().count(b"x" * 1000) == 9_000_000 // 1000
    scenario.server(harness.mql_ok(first))
    assert scenario.written().count(b"x" * 1000) == 9_000_000 // 1000


def test_largest_request_is_written_when_nothing_else_is_in_flight() -> None:
    scenario = Scenario()
    scenario.connected()
    overhead = 4 + 1 + 4 + 2
    scenario.execute("x" * (MAX_FRAME_LENGTH - 1 - overhead))
    assert len(scenario.written()) == 4 + MAX_FRAME_LENGTH


def test_cancel_of_a_request_waiting_for_room_follows_it_when_it_is_written() -> None:
    scenario = Scenario()
    scenario.connected()
    ids = [scenario.execute() for _ in range(MAX_PENDING_REQUESTS + 1)]
    scenario.written()
    assert scenario.protocol.cancel(ids[-1])
    assert scenario.written() == b""
    scenario.server(harness.mql_ok(ids[0]))
    written = scenario.written()
    assert written.endswith(frame(Opcode.CANCEL_REQUEST, struct.pack("<I", ids[-1])))


# Cancellation


def test_cancel_before_a_connect_succeeded_is_refused() -> None:
    scenario = Scenario()
    scenario.connect()
    request_id = scenario.execute()
    with pytest.raises(InterfaceError):
        scenario.protocol.cancel(request_id)


def test_cancel_of_a_request_the_transport_has_not_taken_follows_it() -> None:
    scenario = Scenario()
    scenario.connected()
    request_id = scenario.execute()
    assert scenario.protocol.cancel(request_id)
    written = scenario.written()
    assert written.count(b"FROM [Kit].[Scalars]") == 1
    assert written.endswith(frame(Opcode.CANCEL_REQUEST, struct.pack("<I", request_id)))


def test_cancel_sends_one_cancel_request_for_a_pending_statement_only() -> None:
    scenario = Scenario()
    connect_id = scenario.connected()
    request_id = scenario.execute()
    scenario.written()
    assert scenario.protocol.cancel(request_id)
    assert scenario.written() == frame(Opcode.CANCEL_REQUEST, struct.pack("<I", request_id))
    assert not scenario.protocol.cancel(request_id)
    assert not scenario.protocol.cancel(connect_id)
    assert not scenario.protocol.cancel(9_999)
    reset_id = scenario.protocol.reset_session()
    assert not scenario.protocol.cancel(reset_id)
    assert scenario.written() == frame(Opcode.RESET_SESSION, struct.pack("<I", reset_id))


# The session state


def test_session_state_follows_every_terminal_answer_and_a_reset_clears_it() -> None:
    scenario = Scenario()
    scenario.connected()
    begin = scenario.execute("BEGIN TRANSACTION")
    scenario.server(harness.mql_ok(begin, state=0x01, tx_id=bytes(range(16))))
    states = [scenario.session_state]
    commit = scenario.execute("COMMIT")
    scenario.server(harness.mql_ok(commit, state=0x00))
    states.append(scenario.session_state)
    assert states == [SessionState.TRANSACTION, SessionState.NONE]
    assert scenario.protocol.session_dirty
    reset = scenario.protocol.reset_session()
    scenario.server(harness.reset_ok(reset))
    assert not scenario.protocol.session_dirty


def test_failed_reset_closes_the_connection() -> None:
    scenario = Scenario()
    scenario.connected()
    reset = scenario.protocol.reset_session()
    behind = scenario.execute()
    events = scenario.server(harness.error(reset, "SESSION_TERMINATED", error_class=ErrorClass.CANCELLATION))
    assert isinstance(events[0], ErrorFrame)
    assert scenario.failures()[behind].error.__class__ is ConnectionClosedError
    assert scenario.protocol.state is ConnectionState.CLOSED
    with pytest.raises(InterfaceError):
        scenario.execute()


# The heartbeat


def test_pong_echoes_the_first_64_bytes_of_its_ping() -> None:
    scenario = Scenario()
    scenario.protocol.ping(bytes(range(100)))
    assert scenario.written() == frame(Opcode.PING, bytes(range(100)))
    events = scenario.server(harness.pong(bytes(range(64))))
    assert events == [Pong(bytes(range(64)))]


def test_pong_no_ping_asked_for_faults() -> None:
    scenario = Scenario()
    scenario.connected()
    request_id = scenario.execute()
    scenario.server(harness.pong(b"12345678"))
    _faulted_with(scenario, request_id)


def test_pong_with_another_echo_faults() -> None:
    scenario = Scenario()
    scenario.connected()
    scenario.protocol.ping(b"\x01" * 8)
    scenario.server(harness.pong(b"\x02" * 8))
    _faulted_with(scenario)


def test_pong_between_rows_is_delivered_and_the_answer_continues() -> None:
    scenario = Scenario()
    scenario.connected()
    request_id = scenario.execute()
    scenario.protocol.ping(b"p")
    events = scenario.server(
        harness.result_schema(request_id, harness.INT32_ID_SCHEMA),
        harness.row(request_id, harness.int32_row(1)),
        harness.pong(b"p"),
        harness.row(request_id, harness.int32_row(2)),
        harness.result_end(request_id),
    )
    assert [type(event) for event in events] == [SchemaReceived, RowReceived, Pong, RowReceived, ResultEnd]


# Push routing


def test_subscription_is_routed_from_its_mql_ok_and_a_push_arrives_between_rows() -> None:
    scenario = Scenario()
    scenario.connected()
    _subscribed(scenario)
    request_id = scenario.execute()
    events = scenario.server(
        harness.result_schema(request_id, harness.INT32_ID_SCHEMA),
        _change("sub_1"),
        harness.row(request_id, harness.int32_row(1)),
        harness.result_end(request_id),
    )
    assert [type(event) for event in events] == [SchemaReceived, ChangeNotification, RowReceived, ResultEnd]


def test_push_routed_in_the_frame_right_after_the_subscribe_answer() -> None:
    scenario = Scenario()
    scenario.connected()
    request_id = scenario.execute("SUBSCRIBE TO [Shop].[Orders]")
    events = scenario.server(harness.mql_ok(request_id, state=0x10, subscription_id="sub_1"), _change("sub_1"))
    assert [type(event) for event in events] == [MqlOk, ChangeNotification]


def test_push_for_an_unrouted_subscription_is_validated_then_ignored() -> None:
    scenario = Scenario()
    scenario.connected()
    assert scenario.server(_change("sub_9")) == []
    request_id = scenario.execute()
    # Subscription "s", which nothing routes, with a byte after its last field.
    trailing = bytes.fromhex("010073010063022a0000000600496e7365727400b49858158ddc080000")
    scenario.server(frame(Opcode.CHANGE_NOTIFICATION, trailing))
    _faulted_with(scenario, request_id)


def test_subscription_ended_stops_routing() -> None:
    scenario = Scenario()
    scenario.connected()
    _subscribed(scenario)
    events = scenario.server(_ended("sub_1"), _change("sub_1"))
    assert [type(event) for event in events] == [SubscriptionEnded]
    assert scenario.protocol.subscriptions == {}


def _report(instance: int, number: int, *, named: bool = True) -> bytes:
    """A ServerGroup frame of the server `a`, or of one its list does not name."""
    body = (
        uuid.UUID(int=1).bytes
        + struct.pack("<qqq", instance, number, 1)
        + bytes(16)
        + struct.pack("<BIBBBB", 0, 0, 0, 0 if named else 255, 255, 1)
        + b"\x01a\x06a.test"
        + struct.pack("<HB", 5150, 0)
    )
    return harness.server_frame(0x78, body)


def test_a_report_of_a_start_another_replaced_is_ignored() -> None:
    scenario = harness.Scenario()
    scenario.connected()
    kept = [(1, 3), (2, 1), (3, 1), (4, 1), (5, 1)]
    for instance, number in kept:
        assert len(scenario.server(_report(instance, number))) == 1
    for instance, number in ((1, 4), (2, 2), (4, 9), (5, 1)):
        assert scenario.server(_report(instance, number)) == []
    report = scenario.protocol.server_group
    assert report is not None
    assert report.instance == struct.pack("<q", 5)
    # One that names nobody may be another server's, so it replaces no start.
    assert len(scenario.server(_report(6, 1, named=False))) == 1
    assert len(scenario.server(_report(5, 2))) == 1


def test_another_connect_asks_for_the_group_anew() -> None:
    scenario = harness.Scenario()
    scenario.connected()
    scenario.server(_report(1, 3), _report(2, 1))
    again = scenario.connect()
    scenario.written()
    scenario.server(harness.connect_ok(again))
    assert scenario.protocol.server_group is None
    assert len(scenario.server(_report(1, 1))) == 1


@pytest.mark.parametrize(
    "options",
    [
        lambda: DeclaredRead(max_staleness_ms=-1),
        lambda: DeclaredRead(max_staleness_ms=3_600_001),
        lambda: DeclaredRead(min_position=-1),
        lambda: DeclaredRead(min_position=1 << 63),
        lambda: RequestOptions(read=DeclaredRead(), tx_id=uuid.UUID(int=1)),
    ],
)
def test_a_declared_read_out_of_its_bounds_is_refused(options: Callable[[], object]) -> None:
    with pytest.raises(ValueError, match=r"lies from|names no transaction"):
        options()


def test_reset_ok_and_a_rebinding_connect_ok_drop_every_route() -> None:
    scenario = Scenario()
    scenario.connected()
    _subscribed(scenario, "sub_1")
    reset = scenario.protocol.reset_session()
    events = scenario.server(harness.reset_ok(reset))
    assert [type(event) for event in events] == [ResetOk, RouteClosed]
    _subscribed(scenario, "sub_2")
    rebind = scenario.connect("other")
    events = scenario.server(harness.connect_ok(rebind), _change("sub_2"))
    assert [type(event) for event in events] == [ConnectOk, RouteClosed]


def test_change_push_with_a_source_on_a_change_subscription_faults() -> None:
    scenario = Scenario()
    scenario.connected()
    _subscribed(scenario)
    assert scenario.protocol.subscriptions == {"sub_1": SubscriptionKind.CHANGE}
    scenario.server(_change("sub_1", source=True))
    _faulted_with(scenario)


@pytest.mark.parametrize(
    ("kind", "push"),
    [
        pytest.param(SubscriptionKind.DEPENDENCY, lambda: _change("sub_1"), id="change without source to dependency"),
        pytest.param(SubscriptionKind.PLUGIN, lambda: _change("sub_1"), id="change to plugin"),
        pytest.param(SubscriptionKind.CHANGE, lambda: _plugin("sub_1"), id="plugin to change"),
        pytest.param(SubscriptionKind.DEPENDENCY, lambda: _plugin("sub_1"), id="plugin to dependency"),
    ],
)
def test_push_its_subscription_kind_does_not_allow_faults(kind: SubscriptionKind, push: Callable[[], bytes]) -> None:
    scenario = Scenario()
    scenario.connected()
    _subscribed(scenario, kind=kind)
    scenario.server(push())
    _faulted_with(scenario)


def test_push_of_another_kind_than_the_subscription_delivered_faults() -> None:
    scenario = Scenario()
    scenario.connected()
    _subscribed(scenario)
    scenario.server(_change("sub_1"))
    scenario.server(_plugin("sub_1"))
    _faulted_with(scenario)


def test_subscription_ended_for_a_plugin_subscription_faults() -> None:
    scenario = Scenario()
    scenario.connected()
    _subscribed(scenario, kind=SubscriptionKind.PLUGIN)
    scenario.server(_plugin("sub_1"))
    scenario.server(_ended("sub_1"))
    _faulted_with(scenario)


# Schema levels


def test_schema_changed_raises_the_level() -> None:
    scenario = Scenario()
    scenario.connected(schema_level=3)
    events = scenario.server(harness.schema_changed(4), harness.schema_changed(5))
    assert events == [SchemaChanged(4), SchemaChanged(5)]
    assert scenario.protocol.schema_level == 5


@pytest.mark.parametrize("level", [3, 6], ids=["the Connect-Ok's level", "the Reset-Ok's level"])
def test_schema_changed_repeating_a_level_faults(level: int) -> None:
    scenario = Scenario()
    scenario.connected(schema_level=3)
    reset = scenario.protocol.reset_session()
    scenario.server(harness.reset_ok(reset, schema_level=6 if level == 6 else 3), harness.schema_changed(level))
    _faulted_with(scenario)


def test_schema_changed_lowering_the_level_faults() -> None:
    scenario = Scenario()
    scenario.connected(schema_level=3)
    scenario.server(harness.schema_changed(2))
    _faulted_with(scenario)


def test_schema_changed_below_a_reset_level_faults() -> None:
    scenario = Scenario()
    scenario.connected(schema_level=3)
    reset = scenario.protocol.reset_session()
    scenario.server(harness.reset_ok(reset, schema_level=6), harness.schema_changed(5))
    _faulted_with(scenario)


@pytest.mark.parametrize("db_name", ["", "   ", chr(0xA0)])
def test_schema_changed_on_a_server_level_connection_faults(db_name: str) -> None:
    scenario = Scenario()
    scenario.connected(db_name)
    assert not scenario.protocol.bound
    scenario.server(harness.schema_changed(1))
    _faulted_with(scenario)


def test_schema_changed_before_a_connect_succeeded_faults() -> None:
    scenario = Scenario()
    request_id = scenario.connect()
    scenario.server(harness.schema_changed(1))
    _faulted_with(scenario, request_id)


# Session termination


def test_session_terminated_fails_every_request_and_every_later_one() -> None:
    scenario = Scenario()
    scenario.connected()
    _subscribed(scenario)
    first = scenario.execute()
    second = scenario.execute()
    events = scenario.server(harness.session_terminated())
    assert isinstance(events[0], SessionTerminated)
    failures = scenario.failures()
    assert sorted(failures) == [first, second]
    assert all(isinstance(failure.error, SessionTerminatedError) for failure in failures.values())
    assert any(isinstance(event, RouteClosed) for event in events)
    with pytest.raises(SessionTerminatedError):
        scenario.execute()
    assert scenario.eof()[-1] == ConnectionClosed(None)


@pytest.mark.parametrize(
    "after",
    [
        pytest.param(lambda scenario: scenario.protocol.receive_eof(), id="stream-end"),
        pytest.param(lambda scenario: scenario.protocol.close(), id="application-close"),
        pytest.param(lambda scenario: scenario.protocol.connection_lost(ConnectionResetError("reset")), id="lost"),
        pytest.param(lambda scenario: scenario.protocol.receive_data(harness.schema_changed(1)), id="further-frame"),
        pytest.param(
            lambda scenario: scenario.protocol.close(TimeoutError("A bound passed.")), id="closed-for-a-bound"
        ),
    ],
)
def test_every_request_after_a_session_terminated_notice_fails_with_it(after: Callable[[Scenario], object]) -> None:
    """Every request sent after a SessionTerminated notice fails with the notice, whatever ends the connection behind
    it: the stream's end, the client's own close, the transport failing, or a further frame that faults it."""
    scenario = Scenario()
    scenario.connected()
    scenario.server(harness.session_terminated())
    after(scenario)
    assert scenario.protocol.state is not ConnectionState.TERMINATED
    for request in (scenario.execute, scenario.protocol.reset_session, lambda: scenario.protocol.ping(b"p")):
        with pytest.raises(SessionTerminatedError) as refused:
            request()
        assert (refused.value.code, refused.value.answered) == ("SESSION_TERMINATED", True)


def test_frame_after_session_terminated_faults() -> None:
    scenario = Scenario()
    scenario.connected()
    scenario.server(harness.session_terminated(), harness.schema_changed(1))
    assert scenario.protocol.state is ConnectionState.FAULTED


# Faults


def test_fault_fails_requests_waiting_for_room_too() -> None:
    scenario = Scenario()
    scenario.connected()
    ids = [scenario.execute() for _ in range(MAX_PENDING_REQUESTS + 3)]
    scenario.server(frame(0x99, b""))
    _faulted_with(scenario, *ids)
    unwritten = [failure for failure in scenario.failures().values() if not failure.written]
    assert len(unwritten) == 3
    with pytest.raises(InterfaceError, match="faulted"):
        scenario.execute()


def test_malformed_push_faults_with_nothing_awaiting_it() -> None:
    scenario = Scenario()
    scenario.connected()
    scenario.server(frame(Opcode.SCHEMA_CHANGED, b"\x01\x00\x00"))
    _faulted_with(scenario)


def test_bytes_after_a_fault_are_ignored() -> None:
    scenario = Scenario()
    scenario.connected()
    scenario.server(frame(0x99, b""))
    assert scenario.server(harness.schema_changed(1)) == []
    assert scenario.eof() == []


def test_local_close_fails_what_is_pending() -> None:
    scenario = Scenario()
    scenario.connected()
    request_id = scenario.execute()
    events = scenario.protocol.close()
    assert isinstance(events[0], RequestFailed)
    assert events[0].request_id == request_id
    assert isinstance(events[0].error, InterfaceError)
    assert events[-1] == ConnectionClosed(None)


def test_frames_behind_a_failed_reset_in_the_same_read_are_not_parsed() -> None:
    scenario = Scenario()
    scenario.connected()
    reset = scenario.protocol.reset_session()
    events = scenario.server(harness.error(reset, "INTERNAL_ERROR"), frame(0x99, b""))
    assert len([event for event in events if isinstance(event, ConnectionClosed)]) == 1
    assert scenario.protocol.state is ConnectionState.CLOSED
