# SPDX-License-Identifier: Apache-2.0
"""What a connection asks its server for and gives it, over both transports' shared session: session parameters from the
URL and the options, statement answers with their annotations, the notices and answers that stop a cancelled request, and
a commit answered in doubt."""

from __future__ import annotations

import uuid
from typing import Any

import pytest

from mnemic import SessionEndedError, SessionParameter, StatementAnswer, TransactionOutcomeUnknownError
from mnemic._client import CancelReason, Session, failure
from mnemic._options import ConnectOptions
from mnemic._transaction import RetryPolicy, commit_failure, reports_the_end
from mnemic._url import parse_url
from mnemic.errors import CancellationError, ErrorClass, MnemicError, RequestTimeoutError, server_error
from mnemic.protocol.connect import FEATURES_READ
from mnemic.protocol.frames import Opcode, SessionEnded, encode_connect, frame
from support import harness

TX = uuid.UUID("0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13")
ANNOTATED = b"\x03\x08kit.note\x01\x02\x00\x00\x00hi\x06kit.at\x03" + (-7).to_bytes(8, "little", signed=True)
ENDED = b"\x0bMAINTENANCE\x04\x00Over\x01\x0dSESSION_ENDED"


def _options(url: str = "tcp://app@h/shop?set.slow_query_threshold=250ms", **given: Any) -> ConnectOptions:
    return ConnectOptions(parse_url(url), **given)


def _connected(**given: Any) -> Session:
    session = Session(**given)
    answer = session.connect("shop", "app", "secret")
    session.protocol.data_to_send()
    session.receive(session.protocol.receive_data(harness.connect_ok(answer.request_id)))
    return session


def _server(session: Session, *frames: bytes) -> None:
    session.receive(session.protocol.receive_data(b"".join(frames)))


def test_the_options_join_the_urls_session_parameters() -> None:
    optional = SessionParameter("kit.p", "x", optional=True)
    joined = _options(session_parameters=[optional, SessionParameter("Slow_Query_Threshold", "250ms")])
    assert joined.session_parameters == (optional, SessionParameter("Slow_Query_Threshold", "250ms"))
    for clash in (
        SessionParameter("slow_query_threshold", "1s"),
        SessionParameter("slow_query_threshold", "250ms", optional=True),
    ):
        with pytest.raises(ValueError, match="slow_query_threshold"):
            _options(session_parameters=[clash])
    with pytest.raises(ValueError, match="frame"):
        _options(session_parameters=[SessionParameter(name, "v" * 4096) for name in "abcd"])


def test_a_connect_asks_for_what_the_client_reads_and_follows_its_repetition() -> None:
    session = Session()
    parameter = SessionParameter("kit.p", "x", optional=True)
    answer = session.connect("shop", "app", "secret", [parameter])
    sent = encode_connect(1, "shop", "app", "secret", FEATURES_READ, [parameter])
    assert session.protocol.data_to_send() == frame(Opcode.CONNECT_WITH_SESSION_PARAMETERS, sent)
    _server(session, harness.error(1, "UNKNOWN_OPCODE"))
    assert not answer.done
    _server(session, harness.connect_ok(2))
    assert answer.done


def test_each_statement_answer_reaches_the_application_with_its_annotations() -> None:
    seen: list[StatementAnswer] = []

    def handler(answer: StatementAnswer) -> None:
        seen.append(answer)
        raise RuntimeError("the handler failed")

    session = _connected(on_statement_answered=handler)
    first = session.execute("INSERT 1", None, None).request_id
    body = first.to_bytes(4, "little") + b"\x02" + ANNOTATED[1:]
    annotations = frame(Opcode.STATEMENT_ANNOTATIONS, body)
    _server(session, annotations, harness.mql_ok(first))
    second = session.execute("INSERT 2", None, None).request_id
    _server(session, harness.error(second))
    session.reset_session()
    session.execute("INSERT 3", None, None)
    session.receive(session.protocol.receive_eof())
    assert seen == [StatementAnswer("INSERT 1", True, {"kit.note": "hi", "kit.at": -7}), StatementAnswer("INSERT 2", False, {})]


def _cancelled(reason: CancelReason, answered: bytes | str) -> MnemicError:
    session = _connected()
    answer = session.execute("INSERT", None, None)
    session.protocol.data_to_send()
    session.cancel(answer, reason)
    if isinstance(answered, bytes):
        _server(session, answered)
    else:
        _server(session, harness.error(answer.request_id, answered, error_class=ErrorClass.TRANSIENT))
    assert answer.terminal is not None
    return failure(answer, answer.terminal)


@pytest.mark.parametrize("answer", ["STATEMENT_DRAINED", "CATALOG_PUBLICATION_RETRY", frame(0x77, ENDED)])
def test_what_stops_a_cancelled_statement_is_its_cancellation(answer: bytes | str) -> None:
    requested = _cancelled(CancelReason.REQUESTED, answer)
    assert type(requested) is CancellationError
    assert requested.error_class is ErrorClass.CANCELLATION
    assert isinstance(_cancelled(CancelReason.TIMEOUT, answer), RequestTimeoutError)
    assert not RetryPolicy().retries(requested)


def test_the_end_a_plugin_asked_for_names_its_reason_and_ends_the_connection() -> None:
    session = _connected()
    answer = session.execute("INSERT", None, None)
    session.protocol.data_to_send()
    _server(session, frame(Opcode.SESSION_ENDED, ENDED))
    assert answer.terminal is not None
    error = failure(answer, answer.terminal)
    assert isinstance(error, SessionEndedError)
    assert (error.reason, error.code) == ("MAINTENANCE", "SESSION_ENDED")
    assert reports_the_end(error)
    assert isinstance(session.terminated, SessionEnded)
    with pytest.raises(SessionEndedError):
        session.check_open()


def test_a_commit_answered_in_doubt_names_its_transaction_and_is_never_retried() -> None:
    policy = RetryPolicy(error_classes=frozenset(ErrorClass))
    doubt = server_error("Unknown.", ErrorClass.CANCELLATION, "COMMIT_OUTCOME_UNKNOWN")
    unknown = commit_failure(doubt, TX)
    assert isinstance(unknown, TransactionOutcomeUnknownError)
    assert isinstance(unknown, CancellationError)
    assert unknown.tx_id == TX
    assert policy.retries(doubt)
    assert not policy.retries(unknown)
    conflict = server_error("Lost.", ErrorClass.CONFLICT, "TX_CONFLICT_FWW")
    assert commit_failure(conflict, TX) is conflict
