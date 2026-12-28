# SPDX-License-Identifier: Apache-2.0
"""What a connection asks its server for and gives it: session parameters from the URL and the options, statement
answers with their annotations, the notices and answers that stop a cancelled request, and a commit in doubt, over both
transports' shared session, and a commit never answered over both transports."""

from __future__ import annotations

import asyncio
import contextlib
import socket
import threading
import time
import uuid
from collections.abc import Callable, Iterator
from typing import Any

import pytest

import mnemic
from mnemic import (
    SessionEndedError,
    SessionParameter,
    SessionTerminatedError,
    StatementAnswer,
    TransactionOutcomeUnknownError,
    _telemetry,
)
from mnemic._client import CancelReason, PendingAnswer, Session, failure, first_answer
from mnemic._options import ConnectOptions
from mnemic._secret import Secret
from mnemic._transaction import RetryPolicy, commit_failure, reports_the_end
from mnemic._url import parse_url
from mnemic.errors import (
    CancellationError,
    ConnectionClosedError,
    ConnectionLostError,
    ErrorClass,
    MnemicError,
    RequestTimeoutError,
    server_error,
)
from mnemic.protocol.connect import FEATURES_READ, Features
from mnemic.protocol.frames import Opcode, RequestOptions, SessionEnded, encode_connect, frame
from mnemic.types import SessionState
from support import harness
from support.fake_engine import FakeEngine

TX = uuid.UUID("0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13")
ANNOTATED = b"\x03\x08kit.note\x01\x02\x00\x00\x00hi\x06kit.at\x03" + (-7).to_bytes(8, "little", signed=True)
ENDED = b"\x0bMAINTENANCE\x04\x00Over\x01\x0dSESSION_ENDED"


def _options(url: str = "tcp://app@h/shop?set.slow_query_threshold=250ms", **given: Any) -> ConnectOptions:
    return ConnectOptions(parse_url(url), **given)


def _connected(**given: Any) -> Session:
    session = Session(**given)
    answer = session.connect("shop", "app", Secret("secret"))
    session.protocol.data_to_send()
    session.receive(session.protocol.receive_data(harness.connect_ok(answer.request_id)))
    return session


def _server(session: Session, *frames: bytes) -> None:
    events = session.protocol.receive_data(b"".join(frames))
    if answers := session.answered(events):
        session.report(answers)
    session.receive(events)


def _blocking(url: str, **options: Any) -> None:
    mnemic.connect(url, **options)


def _pooled(url: str, **options: Any) -> None:
    with mnemic.ConnectionPool(url, **options) as pool:
        pool.execute("SELECT 1")


def _async(url: str, **options: Any) -> None:
    async def connect() -> None:
        await mnemic.AsyncConnection.connect(url, **options)

    asyncio.run(connect())


def _async_pooled(url: str, **options: Any) -> None:
    async def execute() -> None:
        async with mnemic.AsyncConnectionPool(url, **options) as pool:
            await pool.execute("SELECT 1")

    asyncio.run(execute())


@pytest.mark.parametrize("open_one", [_blocking, _pooled, _async, _async_pooled])
def test_every_way_to_connect_sends_the_urls_session_parameters(open_one: Callable[..., None]) -> None:
    received: list[bytes] = []

    def accept(listener: socket.socket) -> None:
        sock, _ = listener.accept()
        with sock, sock.makefile("rb") as stream:
            head = stream.read(4)
            received.append(head + stream.read(int.from_bytes(head, "little")))

    with socket.create_server(("127.0.0.1", 0)) as listener:
        thread = threading.Thread(target=accept, args=(listener,))
        thread.start()
        url = f"tcp://app:secret@127.0.0.1:{listener.getsockname()[1]}/shop?set.kit.b=1&set.kit.a=x%20y"
        with contextlib.suppress(mnemic.MnemicError):
            open_one(url, session_parameters=[SessionParameter("kit.c", "2", optional=True)])
        thread.join()
        parameters = [
            SessionParameter("kit.a", "x y"),
            SessionParameter("kit.b", "1"),
            SessionParameter("kit.c", "2", optional=True),
        ]
        # Every way opens at the address it was given, whose own server is to serve the session.
        asked = FEATURES_READ | Features.SERVED_HERE
        body = encode_connect(1, "shop", "app", "secret", features=asked, parameters=parameters)
        assert received == [frame(Opcode.CONNECT_WITH_SESSION_PARAMETERS, body)]
        with pytest.raises(ValueError, match=r"kit\.a"):
            open_one(url, session_parameters=[SessionParameter("kit.a", "z")])


def test_a_handler_that_uses_its_connection_is_refused_and_the_caller_gets_its_answer(engine: FakeEngine) -> None:
    refused: list[BaseException] = []

    def handler(answer: StatementAnswer) -> None:
        for use in (
            lambda: connection.execute("SELECT 2"),
            lambda: connection.query("SELECT 2"),
            lambda: connection.batch(["INSERT C"]),
            lambda: connection.run_transaction(lambda transaction: None),
            lambda: connection.subscribe("SUBSCRIBE TO [Orders]"),
            lambda: connection.ping(timeout=1.0),
        ):
            try:
                use()
            except mnemic.InterfaceError as error:
                refused.append(error)

    done: list[object] = []
    with mnemic.connect(engine.url, on_statement_answered=handler) as connection:
        caller = threading.Thread(target=lambda: done.append(connection.execute("INSERT A", timeout=1.0)), daemon=True)
        caller.start()
        caller.join(10.0)
        assert len(done) == 1
        assert connection.execute("INSERT B").affected_count == 0
    assert len(refused) == 12
    assert all("handler of statement answers" in str(error) for error in refused)


@pytest.mark.parametrize("raised", [AssertionError, GeneratorExit, asyncio.CancelledError])
def test_whatever_a_handler_raises_every_caller_gets_its_answer(
    engine: FakeEngine, raised: type[BaseException]
) -> None:
    def handler(answer: StatementAnswer) -> None:
        raise raised

    async def execute() -> None:
        async with await mnemic.AsyncConnection.connect(engine.url, on_statement_answered=handler) as connection:
            both = asyncio.gather(connection.execute("INSERT A"), connection.execute("INSERT B"))
            assert [outcome.affected_count for outcome in await asyncio.wait_for(both, 10.0)] == [0, 0]

    asyncio.run(execute())
    with mnemic.connect(engine.url, on_statement_answered=handler) as connection:
        assert connection.execute("INSERT A").affected_count == 0


@pytest.mark.parametrize("raised", [KeyboardInterrupt, SystemExit])
def test_the_programs_end_raised_in_a_handler_reaches_its_thread_and_loses_no_answer(
    engine: FakeEngine, raised: type[BaseException]
) -> None:
    raising = [raised]

    def handler(answer: StatementAnswer) -> None:
        if raising:
            raise raising.pop()

    with mnemic.connect(engine.url, on_statement_answered=handler) as connection:
        with pytest.raises(raised):
            connection.execute("INSERT A")
        assert connection.execute("INSERT B").affected_count == 0


def test_a_handler_that_blocks_holds_no_other_thread_past_its_timeout(engine: FakeEngine) -> None:
    release = threading.Event()
    entered = threading.Event()

    def handler(answer: StatementAnswer) -> None:
        if answer.mql == "INSERT A":
            entered.set()
            release.wait(10.0)

    with mnemic.connect(engine.url, on_statement_answered=handler, cancel_grace=0.5) as connection:
        blocked = threading.Thread(target=lambda: connection.execute("INSERT A"), daemon=True)
        blocked.start()
        assert entered.wait(10.0)
        started = time.monotonic()
        with contextlib.suppress(mnemic.MnemicError):
            connection.execute("INSERT B", timeout=0.3)
        waited = time.monotonic() - started
        release.set()
        blocked.join(10.0)
        assert not blocked.is_alive()
    assert waited < 5.0


def test_no_representation_shows_a_session_parameters_value() -> None:
    parameter = SessionParameter("kit.p", "v4lue")
    address = parse_url("tcp://app@h/shop?set.kit.p=v4lue")
    for shown in (repr(parameter), repr(address), repr(ConnectOptions(address, session_parameters=[parameter]))):
        assert "kit.p" in shown
        assert "v4lue" not in shown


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


def test_a_connect_that_fits_no_frame_is_refused_before_a_socket_opens() -> None:
    with pytest.raises(ValueError, match="frame"):
        ConnectOptions(parse_url("tcp://app@h/" + "d" * 16_384))


def test_a_connect_asks_for_what_the_client_reads_and_follows_its_repetition() -> None:
    session = Session()
    parameter = SessionParameter("kit.p", "x", optional=True)
    answer = session.connect("shop", "app", Secret("secret"), [parameter])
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
    assert seen == [
        StatementAnswer("INSERT 1", True, {"kit.note": "hi", "kit.at": -7}),
        StatementAnswer("INSERT 2", False, {}),
    ]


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
    # Telemetry names the error the server answered, by its own class and code.
    code = answer if isinstance(answer, str) else "SESSION_ENDED"
    assert _telemetry.error_type(requested) == f"Transient/{code}"


@pytest.mark.parametrize("reason", [CancelReason.REQUESTED, CancelReason.TIMEOUT])
def test_the_end_of_the_session_under_a_cancelled_statement_is_its_cancellation(reason: CancelReason) -> None:
    cancelled = _cancelled(reason, harness.session_terminated())
    assert type(cancelled) is (RequestTimeoutError if reason is CancelReason.TIMEOUT else CancellationError)
    assert isinstance(cancelled.__cause__, SessionTerminatedError)
    # So a transaction function, which runs again after the end of its session, runs nothing again after it.
    assert not reports_the_end(cancelled)
    assert _telemetry.error_type(cancelled) == "Cancellation/SESSION_TERMINATED"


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


# Commits that were sent and never answered


def _named(session: Session) -> list[tuple[int, uuid.UUID | None]]:
    """The flags and the named transaction of each ExecuteMql the session has written since the last call."""
    data = session.protocol.data_to_send()
    found = []
    while data:
        length = int.from_bytes(data[:4], "little")
        body = data[5 : 4 + length]
        found.append((body[4], uuid.UUID(bytes=body[5:21]) if body[4] & 0x10 else None))
        data = data[4 + length :]
    return found


def test_a_statement_names_its_transaction_when_asked() -> None:
    session = _connected(report_unknown_commit_outcomes=True)
    first = session.execute("INSERT 1", None, None).request_id
    # Behind an unanswered request, which could change what the session holds, a statement names nothing.
    second = session.execute("INSERT 2", None, None).request_id
    ((flags, name), behind) = _named(session)
    assert flags == 0x18
    assert name is not None
    assert behind == (0x08, None)
    _server(session, harness.mql_ok(first), harness.mql_ok(second))
    third = session.execute("INSERT 3", None, RequestOptions(include_total_count=True)).request_id
    ((flags, other),) = _named(session)
    assert flags == 0x19
    assert other not in (None, name)
    _server(session, harness.mql_ok(third))
    given = session.execute("INSERT 4", None, RequestOptions(tx_id=TX)).request_id
    assert _named(session) == [(0x18, TX)]
    _server(session, harness.mql_ok(given))
    own = session.execute("BEGIN TRANSACTION", None, None, own=True).request_id
    assert _named(session) == [(0x08, None)]
    for state in (SessionState.TRANSACTION, SessionState.JOINED_TRANSACTION, SessionState.MIGRATION):
        _server(session, harness.mql_ok(own, state=int(state)))
        own = session.execute("INSERT 5", None, None).request_id
        assert _named(session) == [(0x08, None)]
    _server(session, harness.mql_ok(own, state=int(SessionState.SETTINGS)))
    session.execute("INSERT 6", None, None)
    assert _named(session)[0][0] == 0x18


def test_a_statement_sets_no_flag_unless_asked() -> None:
    session = _connected()
    answer = session.execute("INSERT", None, None)
    assert _named(session) == [(0, None)]
    session.receive(session.protocol.receive_eof())
    assert answer.terminal is not None
    assert isinstance(failure(answer, answer.terminal), ConnectionLostError)


def _unanswered(session: Session, answer: PendingAnswer) -> MnemicError:
    session.receive(session.protocol.receive_eof())
    assert answer.terminal is not None
    return failure(answer, answer.terminal)


@pytest.mark.parametrize("reason", [None, CancelReason.REQUESTED, CancelReason.TIMEOUT])
def test_a_statement_never_answered_is_unknown_when_asked(reason: CancelReason | None) -> None:
    """Cancelled or not: a cancellation says that nothing took effect."""
    session = _connected(report_unknown_commit_outcomes=True)
    answer = session.execute("INSERT", None, None)
    ((_, name),) = _named(session)
    if reason is not None:
        session.cancel(answer, reason)
    error = _unanswered(session, answer)
    assert isinstance(error, TransactionOutcomeUnknownError)
    assert (error.tx_id, error.error_class, error.code) == (name, ErrorClass.CANCELLATION, "COMMIT_OUTCOME_UNKNOWN")
    assert not error.answered
    assert isinstance(error.__cause__, ConnectionLostError)
    assert not isinstance(error, TimeoutError)
    assert not RetryPolicy(error_classes=frozenset(ErrorClass)).retries(error)


def test_what_never_ran_or_streams_already_is_no_unknown_outcome() -> None:
    unwritten = _connected(report_unknown_commit_outcomes=True)
    assert isinstance(_unanswered(unwritten, unwritten.execute("INSERT", None, None)), ConnectionClosedError)
    ended = _connected(report_unknown_commit_outcomes=True)
    answer = ended.execute("INSERT", None, None)
    ended.protocol.data_to_send()
    _server(ended, frame(Opcode.SESSION_ENDED, ENDED))
    assert answer.terminal is not None
    assert isinstance(failure(answer, answer.terminal), SessionEndedError)


@pytest.fixture
def engine() -> Iterator[FakeEngine]:
    with FakeEngine() as engine:
        yield engine


BEGUN = uuid.UUID(bytes=bytes(range(16)))
"""The transaction the fake engine's `BEGIN TRANSACTION` names."""


def _run(engine: FakeEngine, asynchronous: bool, how: str, ask: bool = True) -> MnemicError:
    """What a statement the engine ends the connection under raises, sent `how` through one API or the other."""
    options: Any = {"heartbeat_interval": None, "report_unknown_commit_outcomes": ask}

    def blocking() -> None:
        with mnemic.connect(engine.url, **options) as connection:
            if how == "execute":
                connection.execute("CLOSE")
            elif how == "query":
                connection.query("CLOSE")
            elif how == "transaction":
                with connection.transaction() as transaction:
                    transaction.execute("INSERT")
            elif how == "run_transaction":
                connection.run_transaction(lambda transaction: transaction.execute("INSERT"))
            elif how == "batch":
                connection.batch(["INSERT"])
        if how == "pool":
            with mnemic.ConnectionPool(engine.url, **options) as pool:
                pool.run_transaction(lambda transaction: transaction.execute("INSERT"))

    async def concurrent() -> None:
        async with await mnemic.AsyncConnection.connect(engine.url, **options) as connection:
            if how == "execute":
                await connection.execute("CLOSE")
            elif how == "query":
                await connection.query("CLOSE")
            elif how == "transaction":
                async with connection.transaction() as transaction:
                    await transaction.execute("INSERT")
            elif how == "run_transaction":
                await connection.run_transaction(lambda transaction: transaction.execute("INSERT"))
            elif how == "batch":
                await connection.batch(["INSERT"])
        if how == "pool":
            async with mnemic.AsyncConnectionPool(engine.url, **options) as pool:
                await pool.run_transaction(lambda transaction: transaction.execute("INSERT"))

    with pytest.raises(MnemicError) as raised:
        if asynchronous:
            asyncio.run(concurrent())
        else:
            blocking()
    return raised.value


@pytest.mark.parametrize("asynchronous", [False, True], ids=["sync", "async"])
@pytest.mark.parametrize("how", ["execute", "query", "transaction", "run_transaction", "batch", "pool"])
def test_a_commit_never_answered_names_its_transaction_when_asked(
    engine: FakeEngine, how: str, asynchronous: bool
) -> None:
    engine.lose_commits = True
    error = _run(engine, asynchronous, how)
    assert isinstance(error, TransactionOutcomeUnknownError)
    alone = how in ("execute", "query")
    named = engine.log.named[-1][1]
    assert error.tx_id == (named if alone else BEGUN)
    assert isinstance(error.__cause__, ConnectionLostError)
    # Telemetry names the connection's failure, since the server answered nothing.
    assert _telemetry.error_type(error) == "ConnectionFailed"
    assert {flags & 0x08 for flags, _ in engine.log.named} == {0x08}
    assert [name for _, name in engine.log.named if name is not None] == ([named] if alone else [])
    assert engine.log.texts().count("COMMIT") == (0 if alone else 1)


@pytest.mark.parametrize("asynchronous", [False, True], ids=["sync", "async"])
def test_a_commit_never_answered_is_the_connections_failure_unless_asked(
    engine: FakeEngine, asynchronous: bool
) -> None:
    engine.lose_commits = True
    assert isinstance(_run(engine, asynchronous, "transaction", ask=False), ConnectionLostError)


@pytest.mark.parametrize("asynchronous", [False, True], ids=["sync", "async"])
def test_a_transaction_whose_begin_was_never_answered_runs_again(engine: FakeEngine, asynchronous: bool) -> None:
    engine.lose_begins = 1
    options: Any = {"heartbeat_interval": None, "report_unknown_commit_outcomes": True}

    async def concurrent() -> None:
        async with mnemic.AsyncConnectionPool(engine.url, **options) as pool:
            await pool.run_transaction(lambda transaction: transaction.execute("INSERT"))

    if asynchronous:
        asyncio.run(concurrent())
    else:
        with mnemic.ConnectionPool(engine.url, **options) as pool:
            pool.run_transaction(lambda transaction: transaction.execute("INSERT"))
    assert engine.log.texts() == ["BEGIN TRANSACTION", "BEGIN TRANSACTION", "INSERT", "COMMIT"]


@pytest.mark.parametrize("asynchronous", [False, True], ids=["sync", "async"])
@pytest.mark.parametrize("ask", [False, True], ids=["not asked for", "asked for"])
def test_a_write_whose_rows_break_off_is_unknown_when_asked(engine: FakeEngine, ask: bool, asynchronous: bool) -> None:
    """Its commit may have taken effect, and the rows the caller has stay handed over."""
    options: Any = {"heartbeat_interval": None, "report_unknown_commit_outcomes": ask}
    seen: list[mnemic.Row] = []

    async def concurrent() -> None:
        async with await mnemic.AsyncConnection.connect(engine.url, **options) as connection:
            async for row in await connection.query("ROWS 1000 5"):
                if not seen:
                    engine.drop_all()
                seen.append(row)

    def run() -> None:
        if asynchronous:
            asyncio.run(concurrent())
            return
        with mnemic.connect(engine.url, **options) as connection:
            for row in connection.query("ROWS 1000 5"):
                if not seen:
                    engine.drop_all()
                seen.append(row)

    with pytest.raises(TransactionOutcomeUnknownError if ask else ConnectionLostError) as raised:
        run()
    assert 0 < len(seen) < 1000
    if ask:
        assert isinstance(raised.value, TransactionOutcomeUnknownError)
        assert raised.value.tx_id == engine.log.named[-1][1]
        assert isinstance(raised.value.__cause__, ConnectionLostError)


def test_rows_that_break_off_are_an_answer_that_never_came() -> None:
    session = _connected(report_unknown_commit_outcomes=True)
    answer = session.execute("INSERT RETURNING", None, None)
    session.protocol.data_to_send()
    _server(session, harness.result_schema(answer.request_id, harness.INT32_ID_SCHEMA))
    first_answer(answer, answer.take())
    assert isinstance(_unanswered(session, answer), TransactionOutcomeUnknownError)
