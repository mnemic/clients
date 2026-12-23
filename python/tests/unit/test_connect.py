# SPDX-License-Identifier: Apache-2.0
"""The Connect a client sends: the features it asks for, the session parameters it gives and what goes in its place
where a server predates them, and the commit outcome an Error names."""

from __future__ import annotations

import pickle
import uuid
from typing import Any

import pytest

from mnemic.errors import (
    ErrorClass,
    ProtocolError,
    TransactionOutcomeUnknownError,
    TransientError,
    answers_cancellation,
)
from mnemic.protocol.connect import FEATURES_READ, SessionParameter, order_session_parameters
from mnemic.protocol.connection import ClientProtocol
from mnemic.protocol.events import ConnectRepeated
from mnemic.protocol.frames import ErrorFrame, Opcode, RequestOptions, encode_connect, frame, parse_error
from support import harness


def _connecting(**asked: Any) -> tuple[ClientProtocol, int]:
    core = ClientProtocol()
    request_id = core.connect("shop", "app", "secret", **asked)
    assert core.data_to_send() == frame(
        Opcode.CONNECT_WITH_SESSION_PARAMETERS if asked.get("parameters") else Opcode.CONNECT,
        encode_connect(request_id, "shop", "app", "secret", **asked),
    )
    return core, request_id


def _refused(core: ClientProtocol, request_id: int, code: str, error_class: int = 0) -> list[Any]:
    return core.receive_data(harness.error(request_id, error_class=ErrorClass(error_class), code=code))


def test_a_connect_goes_again_without_what_an_older_server_refuses() -> None:
    parameters = (SessionParameter("kit.b", "2", optional=True), SessionParameter("Kit.a", "1", optional=True))
    core, first = _connecting(features=FEATURES_READ, parameters=parameters)
    assert _refused(core, first, "UNKNOWN_OPCODE") == [ConnectRepeated(first, first + 1)]
    plain = encode_connect(first + 1, "shop", "app", "secret", FEATURES_READ)
    assert core.data_to_send() == frame(Opcode.CONNECT, plain)
    assert _refused(core, first + 1, "MALFORMED_REQUEST") == [ConnectRepeated(first + 1, first + 2)]
    assert core.data_to_send() == frame(Opcode.CONNECT, encode_connect(first + 2, "shop", "app", "secret"))
    core.receive_data(harness.connect_ok(first + 2))
    assert core.authenticated
    assert core.features == 0


@pytest.mark.parametrize(
    ("code", "error_class", "asked"),
    [
        ("UNKNOWN_OPCODE", 0, {"parameters": (SessionParameter("kit.a", "1"),)}),
        ("MALFORMED_REQUEST", 0, {"parameters": (SessionParameter("kit.a", "1", optional=True),), "features": 1}),
        ("INVALID_CREDENTIALS", 0, {"features": 1}),
        ("MALFORMED_REQUEST", 9, {"features": 1}),
        ("MALFORMED_REQUEST", 0, {}),
    ],
)
def test_any_other_refusal_of_a_connect_is_the_servers_answer(code: str, error_class: int, asked: Any) -> None:
    core, request_id = _connecting(**asked)
    (event,) = _refused(core, request_id, code, error_class)
    assert isinstance(event, ErrorFrame)
    assert event.code == code
    assert core.data_to_send() == b""


def test_session_parameters_are_written_by_the_order_of_names() -> None:
    names = ["b", "a_b", "aZ", "a.b", "Ab", "a", "a1"]
    ordered = order_session_parameters(SessionParameter(name, "") for name in names)
    assert [parameter.name for parameter in ordered] == ["a", "a.b", "a1", "Ab", "aZ", "a_b", "b"]


@pytest.mark.parametrize(
    "parameters",
    [
        [SessionParameter(f"kit.p{index}", "hidden") for index in range(65)],
        [SessionParameter("", "hidden")],
        [SessionParameter("n" * 128, "hidden")],
        [SessionParameter("slow query", "hidden")],
        [SessionParameter("kit.p\n", "hidden")],
        [SessionParameter("l\u00e5ngsam", "hidden")],
        [SessionParameter("kit.p", "hidden" + "v" * 4091)],
        [SessionParameter("kit.p", "hidden\ud800")],
        [SessionParameter("kit.p", "hidden"), SessionParameter("KIT.P", "hidden", optional=True)],
    ],
)
def test_session_parameters_no_server_takes_are_refused_without_their_value(parameters: list[SessionParameter]) -> None:
    core = ClientProtocol()
    with pytest.raises(ValueError, match="session parameter") as refused:
        core.connect("shop", "app", "secret", 0, parameters)
    assert "hidden" not in str(refused.value)
    assert core.data_to_send() == b""


def test_an_error_names_the_commit_it_leaves_in_doubt() -> None:
    tx = uuid.UUID("0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13")
    body = harness.error(7, error_class=ErrorClass.TRANSIENT, code="WAL_FLUSH_FAILED")[5:]
    unknown = parse_error(body + b"\x01" + tx.bytes, with_outcome=True).to_exception()
    assert isinstance(unknown, TransactionOutcomeUnknownError)
    assert isinstance(unknown, TransientError)
    assert (unknown.tx_id, unknown.code) == (tx, "WAL_FLUSH_FAILED")
    copied = pickle.loads(pickle.dumps(unknown))
    assert type(copied) is type(unknown)
    assert copied.tx_id == tx
    assert not answers_cancellation(unknown)
    for answer in (body + b"\x00", body):
        plain = parse_error(answer, with_outcome=True).to_exception()
        assert not isinstance(plain, TransactionOutcomeUnknownError)
    with pytest.raises(ProtocolError):
        parse_error(body + b"\x00")
    with pytest.raises(ProtocolError):
        parse_error(body + b"\x01" + bytes(16), with_outcome=True)


@pytest.mark.parametrize("options", [{"tx_id": uuid.UUID(int=0)}])
def test_a_statement_never_names_the_all_zero_transaction(options: Any) -> None:
    with pytest.raises(ValueError, match="all-zero"):
        RequestOptions(**options)
