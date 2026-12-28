# SPDX-License-Identifier: Apache-2.0
"""Fuzzing every decoder: whatever bytes arrive, a decoder returns a value or raises `ProtocolError`, promptly, and the
certificate walk a fingerprint is read by returns its value or raises `ValueError`.

Random bytes reach the shallow checks; mutations of the kit's payloads (bytes replaced, cut, inserted) and of its
certificates reach the deep ones. Each example has a deadline, so a decoder that loops on a crafted length fails the run
instead of hanging it.
"""

from __future__ import annotations

import contextlib
import datetime as dt
import ssl
from collections.abc import Callable
from functools import partial

from hypothesis import HealthCheck, given, settings
from hypothesis import strategies as st

from mnemic._certificate import certificate_fingerprint, certificate_validity
from mnemic.errors import ProtocolError
from mnemic.protocol import frames as f
from mnemic.protocol._wire import Reader
from mnemic.protocol.connection import ConnectionState
from mnemic.protocol.events import ConnectionClosed
from mnemic.protocol.framing import FrameReader
from mnemic.protocol.parameters import decode_value
from mnemic.protocol.rows import RowDecoder
from mnemic.protocol.schema import decode_result_schema
from support import harness
from support.kit import load

FUZZ = settings(
    max_examples=400,
    deadline=dt.timedelta(seconds=2),
    suppress_health_check=[HealthCheck.too_slow],
)

_FRAMES = load("frames.json")
_RESULTS = load("results.json")
_SERVER_BODIES = [bytes.fromhex(frame["payload"]) for frame in _FRAMES["frames"] if frame["direction"] == "server"]
_MALFORMED_BODIES = [bytes.fromhex(entry["payload"]) for entry in _FRAMES["malformed"]]
_SCHEMAS = [bytes.fromhex(case["schema"]) for case in _RESULTS["cases"]]
_ROWS = [(bytes.fromhex(case["schema"]), bytes.fromhex(row)) for case in _RESULTS["cases"] for row in case["rows"]]
_CERTIFICATES = [ssl.PEM_cert_to_DER_cert(entry["pem"]) for entry in load("fingerprints.json")["certificates"]]

_PARSERS: list[Callable[[bytes], object]] = [
    f.parse_connect_ok,
    partial(f.parse_connect_ok, with_group=True),
    f.parse_server_group,
    f.parse_reset_ok,
    f.parse_error,
    f.parse_result_end,
    f.parse_mql_ok,
    f.parse_pong,
    f.parse_change_notification,
    f.parse_schema_changed,
    f.parse_plugin_notification,
    f.parse_subscription_ended,
    f.parse_session_terminated,
]


@st.composite
def mutated(draw: st.DrawFn, seeds: list[bytes]) -> bytes:
    """A seed with a few bytes replaced, a slice cut out or bytes inserted."""
    data = bytearray(draw(st.sampled_from(seeds)))
    for _ in range(draw(st.integers(1, 4))):
        operation = draw(st.sampled_from(["replace", "cut", "insert", "truncate"]))
        position = draw(st.integers(0, len(data)))
        if operation == "replace" and data:
            data[min(position, len(data) - 1)] = draw(st.integers(0, 255))
        elif operation == "cut":
            del data[position : position + draw(st.integers(1, 8))]
        elif operation == "insert":
            data[position:position] = draw(st.binary(min_size=1, max_size=8))
        else:
            del data[position:]
    return bytes(data)


def _only_protocol_errors(decode: Callable[[], object]) -> None:
    with contextlib.suppress(ProtocolError):
        decode()


@FUZZ
@given(parser=st.sampled_from(_PARSERS), body=st.binary(max_size=128))
def test_frame_parsers_take_random_bytes(parser: Callable[[bytes], object], body: bytes) -> None:
    _only_protocol_errors(lambda: parser(body))


@FUZZ
@given(parser=st.sampled_from(_PARSERS), body=mutated(_SERVER_BODIES + _MALFORMED_BODIES))
def test_frame_parsers_take_mutated_kit_frames(parser: Callable[[bytes], object], body: bytes) -> None:
    _only_protocol_errors(lambda: parser(body))


@FUZZ
@given(payload=st.binary(max_size=256))
def test_schema_decoder_takes_random_bytes(payload: bytes) -> None:
    _only_protocol_errors(lambda: decode_result_schema(b"\xff\x01" + payload))


@FUZZ
@given(payload=mutated(_SCHEMAS))
def test_schema_decoder_takes_mutated_kit_schemas(payload: bytes) -> None:
    _only_protocol_errors(lambda: decode_result_schema(payload))


@FUZZ
@given(case=st.sampled_from(_ROWS), data=st.data())
def test_row_decoder_takes_mutated_kit_rows(case: tuple[bytes, bytes], data: st.DataObject) -> None:
    schema, row = case
    decoder = RowDecoder(decode_result_schema(schema))
    document = data.draw(mutated([row]))
    _only_protocol_errors(lambda: decoder.decode(document))


@FUZZ
@given(case=st.sampled_from(_ROWS), document=st.binary(max_size=256))
def test_row_decoder_takes_random_bytes(case: tuple[bytes, bytes], document: bytes) -> None:
    decoder = RowDecoder(decode_result_schema(case[0]))
    _only_protocol_errors(lambda: decoder.decode(document))


@FUZZ
@given(tag=st.integers(0, 255), body=st.binary(max_size=64))
def test_value_decoder_takes_random_bytes(tag: int, body: bytes) -> None:
    def decode() -> None:
        reader = Reader(body, "A parameter")
        decode_value(tag, reader)

    _only_protocol_errors(decode)


def _only_value_errors(certificate: bytes) -> None:
    """The fingerprint is 32 bytes and the validity two instants in UTC, or the walk raises `ValueError`."""
    with contextlib.suppress(ValueError):
        assert len(certificate_fingerprint(certificate)) == 32
    with contextlib.suppress(ValueError):
        not_before, not_after = certificate_validity(certificate)
        assert not_before.tzinfo is dt.UTC
        assert not_after.tzinfo is dt.UTC


@FUZZ
@given(certificate=st.binary(max_size=256))
def test_the_certificate_walk_takes_random_bytes(certificate: bytes) -> None:
    _only_value_errors(certificate)


@FUZZ
@given(certificate=mutated(_CERTIFICATES))
def test_the_certificate_walk_takes_mutated_kit_certificates(certificate: bytes) -> None:
    _only_value_errors(certificate)


@FUZZ
@given(chunks=st.lists(st.binary(max_size=64), max_size=16))
def test_frame_reader_takes_any_stream(chunks: list[bytes]) -> None:
    reader = FrameReader()

    def cut() -> None:
        for chunk in chunks:
            reader.feed(chunk)
            while reader.next_frame() is not None:
                pass
        reader.end_of_stream()

    _only_protocol_errors(cut)


def _answer_stream() -> list[bytes]:
    """Valid server streams for a connection with requests 2 and 3 awaiting their answers."""
    streams = []
    for case in _RESULTS["cases"]:
        stream = harness.result_schema(2, bytes.fromhex(case["schema"]))
        stream += b"".join(harness.row(2, bytes.fromhex(row)) for row in case["rows"])
        stream += harness.result_end(2) + harness.mql_ok(3, subscription_id="sub_0000000000000001")
        streams.append(stream)
    for frame in _FRAMES["frames"]:
        if frame["direction"] == "server" and frame["opcode"] not in (f.Opcode.OK, f.Opcode.PONG):
            streams.append(harness.mql_ok(2) + harness.mql_ok(3, subscription_id="sub_0000000000000001"))
            streams[-1] += bytes.fromhex(frame["frame"])
    return streams


_STREAMS = _answer_stream()


@FUZZ
@given(stream=mutated(_STREAMS), cuts=st.lists(st.integers(1, 64), max_size=8), eof=st.booleans())
def test_connection_turns_any_bytes_into_events(stream: bytes, cuts: list[int], eof: bool) -> None:
    scenario = harness.Scenario()
    scenario.connected()
    first = scenario.execute()
    second = scenario.execute()
    position = 0
    for size in [*cuts, len(stream)]:
        scenario.server_bytes(stream[position : position + size])
        position += size
    if eof:
        scenario.eof()
    protocol = scenario.protocol
    closed = scenario.of_type(ConnectionClosed)
    if protocol.state is ConnectionState.FAULTED:
        assert isinstance(closed[-1].error, ProtocolError)
        assert protocol.pending_requests == 0
    if eof:
        assert protocol.state is not ConnectionState.OPEN
    assert first < second
