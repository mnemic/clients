# SPDX-License-Identifier: Apache-2.0
"""Batches whose statements end the batch's transaction or begin another, beyond the scenarios every client is
played: what is written when, what saved something, and what a batch that stops afterwards raises, through both APIs."""

from __future__ import annotations

import asyncio
import threading
from collections.abc import Callable, Iterator
from typing import Any, Final

import pytest

import mnemic
from mnemic import SessionState, _transaction
from support.both import KINDS, eventually, pool_of
from support.fake_engine import FakeEngine, begun_id

NONE, OPEN = SessionState.NONE, SessionState.TRANSACTION
JOINED, MIGRATES = SessionState.JOINED_TRANSACTION, SessionState.MIGRATION
SAVED = ["INSERT A", "COMMIT", "BEGIN TRANSACTION"]
"""Statements that saved something, and began another transaction."""

both = pytest.mark.parametrize("kind", KINDS)


@pytest.fixture
def engine() -> Iterator[FakeEngine]:
    with FakeEngine() as running:
        yield running


ENDINGS: Final = ("COMMIT", "ROLLBACK", "ABORT")


def _outcome(state: SessionState) -> mnemic.Outcome:
    return mnemic.Outcome(mnemic.OutcomeKind.DONE, None, "", state)


@pytest.mark.parametrize(
    ("texts", "states", "pieces"),
    [
        (["INSERT", "FROM", "GRANT"], [OPEN], [3]),
        # Without a statement that ends or begins one, what the answers report changes nothing.
        (["INSERT", "SHOW", "GRANT"], [NONE], [3]),
        (["INSERT", "INSERT", "COMMIT", "BEGIN", "INSERT", "INSERT"], [OPEN, OPEN, NONE, OPEN], [2, 1, 1, 2]),
        (["INSERT", "/* - */ rollback", "INSERT", "INSERT"], [OPEN, OPEN, NONE, NONE], [1, 1, 1, 1]),
        # The session holds what another caller began behind the statement that ended the batch's own transaction.
        (["INSERT", "COMMIT", "INSERT", "INSERT", "INSERT"], [OPEN, OPEN, NONE, OPEN, OPEN], [1, 1, 1, 1, 1]),
        (["INSERT", "ROLLBACK", "INSERT", "INSERT", "INSERT"], [OPEN, OPEN, NONE, OPEN, OPEN], [1, 1, 1, 1, 1]),
        (["COMMIT", "INSERT", "BEGIN", "INSERT", "INSERT"], [OPEN, NONE, NONE, OPEN], [1, 1, 1, 2]),
        (["Commit", "JOIN TRANSACTION", "INSERT", "INSERT"], [OPEN, NONE, JOINED, JOINED], [1, 1, 1, 1]),
        (["COMMIT", "BEGIN MIGRATION 1", "CREATE", "CREATE"], [OPEN, NONE, MIGRATES, MIGRATES], [1, 1, 1, 1]),
        (["COMMIT", "BEGIN MIGRATION 1", "-- \nABORT MIGRATION", "FROM"], [OPEN, NONE, MIGRATES, NONE], [1, 1, 1, 1]),
        (["INSERT", "BEGIN", "INSERT"], [OPEN, OPEN, OPEN], [1, 1, 1]),
        (["COMMITTED", "BEGINNING", "INSERT"], [OPEN], [3]),
    ],
)
def test_a_batch_goes_out_in_pieces_that_end_where_a_statement_may_change_what_the_session_holds(
    texts: list[str], states: list[SessionState], pieces: list[int]
) -> None:
    run = _transaction.BatchRun(texts)
    sent: list[int] = []
    for state, after in zip(states, [*states[1:], states[-1]], strict=True):
        piece = run.next(state)
        assert piece.start == sum(sent)
        sent.append(len(piece))
        for _ in piece:
            run.answers.append(mnemic._client.PendingAnswer(0))
            run.succeeded(_outcome(after))
    assert sent == pieces
    assert not run.next(states[-1])


@pytest.mark.parametrize(
    ("texts", "state", "ended"),
    [
        (["INSERT", "COMMIT"], NONE, True),
        (["INSERT", "ROLLBACK", "INSERT"], NONE, True),
        (["COMMIT", "BEGIN MIGRATION 0", "abort migration"], NONE, True),
        (["COMMIT", "BEGIN MIGRATION 0", "COMMIT MIGRATION", "SET X"], SessionState.SETTINGS, True),
        # The last of them began or joined something, or something is still open.
        (["COMMIT", "BEGIN TRANSACTION"], NONE, False),
        (["COMMIT", "JOIN TRANSACTION"], NONE, False),
        (["COMMIT", "BEGIN TRANSACTION", "INSERT"], OPEN, False),
        (["COMMIT", "ROLLBACK"], JOINED, False),
        # The last COMMIT tells what became of a transaction no statement ended.
        (["INSERT", "INSERT"], NONE, False),
        (["GRANT"], NONE, False),
    ],
)
def test_a_batch_needs_no_last_commit_once_its_statements_ended_what_the_session_held(
    texts: list[str], state: SessionState, ended: bool
) -> None:
    """By the answer to that statement, not to one behind it, which another caller's transaction may have run."""
    run = _transaction.BatchRun(texts)
    ends = max((index for index, text in enumerate(texts) if text.upper().startswith(ENDINGS)), default=-1)
    for index in range(len(texts)):
        run.succeeded(_outcome(OPEN if index > ends >= 0 else state))
    assert run.over is ended


@both
@pytest.mark.parametrize(
    ("batch", "index", "sent"),
    [
        (["INSERT A", "READ_FAIL USER CONVERSION_FAILED", "COMMIT"], 1, 2),
        (["INSERT A", "READ_FAIL USER CONVERSION_FAILED", "COMMIT", "BEGIN TRANSACTION", "INSERT B"], 1, 2),
        (["FAIL USER UNIQUE_VIOLATION", "ROLLBACK", "BEGIN TRANSACTION", "INSERT A", "COMMIT"], 0, 1),
        (["FAIL USER UNIQUE_VIOLATION", "COMMIT", "INSERT A"], 0, 1),
        (["COMMIT", "READ_FAIL USER CONVERSION_FAILED", "INSERT A"], 1, 2),
    ],
)
def test_nothing_is_written_behind_a_statement_that_failed(
    engine: FakeEngine, kind: str, batch: list[str], index: int, sent: int
) -> None:
    """A failed read leaves its transaction to be committed, and a statement behind a COMMIT commits by itself, so
    either would save something the batch's error says nothing of."""
    with pool_of(kind, url=engine.url) as pool, pytest.raises(mnemic.BatchError) as raised:
        pool.batch(batch)
    assert (raised.value.index, len(raised.value.outcomes)) == (index, index)
    ended = "COMMIT" in batch[:sent]
    assert engine.log.texts() == ["BEGIN TRANSACTION", *batch[:sent], *([] if ended else ["ROLLBACK"])]


def _stopping(engine: FakeEngine, means: str, at: str) -> tuple[dict[str, Any], Callable[[], None]]:
    """The options that stop a batch while the engine runs `at`, and what begins the stopping."""
    if means == "timeout":
        return {"timeout": 0.3}, lambda: None
    handle = mnemic.CancelHandle()

    def stop() -> None:
        eventually(lambda: at in engine.log.texts())
        handle.cancel()

    return {"cancel": handle}, threading.Thread(target=stop, daemon=True).start


@both
@pytest.mark.parametrize("means", ["timeout", "handle"])
@pytest.mark.parametrize(
    ("behind", "at", "index", "rolled_back"),
    [
        (["SLEEP 60000", "INSERT B"], "SLEEP 60000", 3, True),
        (["INSERT B", "SCAN 2", "INSERT B"], "SCAN 2", 4, True),
        # Each of the last two completed, though it was cancelled: the batch stops at what it did not write any more.
        (["WRITE 600"], "WRITE 600", 4, True),
        (["COMMIT", "WRITE 600", "INSERT B"], "WRITE 600", 5, False),
    ],
)
def test_a_batch_its_caller_stops_once_it_saved_something_raises_its_error_with_the_answers(
    engine: FakeEngine, kind: str, means: str, behind: list[str], at: str, index: int, rolled_back: bool
) -> None:
    """The cancellation alone would say that nothing took effect."""
    batch = [*SAVED, *behind]
    options, stop = _stopping(engine, means, at)
    with pool_of(kind, url=engine.url) as pool:
        stop()
        with pytest.raises(mnemic.BatchError, match="after statements before it had been committed") as raised:
            pool.batch(batch, **options)
    stopped = raised.value
    assert (stopped.index, len(stopped.outcomes)) == (index, index)
    assert stopped.__cause__ is stopped.error
    assert isinstance(stopped.error, mnemic.CancellationError)
    assert isinstance(stopped.error, mnemic.RequestTimeoutError) is (means == "timeout")
    texts = engine.log.texts()
    assert texts.count("COMMIT") == batch.count("COMMIT"), "no last COMMIT"
    assert texts[-1] == ("ROLLBACK" if rolled_back else at)


@both
@pytest.mark.parametrize("means", ["timeout", "handle"])
@pytest.mark.parametrize(("behind", "index"), [(["INSERT B"], 2), (["BEGIN TRANSACTION", "INSERT B"], 2), ([], None)])
def test_a_batch_its_caller_stops_while_its_commit_succeeds_writes_nothing_more(
    engine: FakeEngine, kind: str, means: str, behind: list[str], index: int | None
) -> None:
    """The COMMIT is a success, so the batch stops at the statement behind it, and is one itself when there is none."""
    engine.delay_commits = 0.6
    batch = ["INSERT A", "COMMIT", *behind]
    options, stop = _stopping(engine, means, "COMMIT")
    with pool_of(kind, url=engine.url) as pool:
        stop()
        if index is None:
            assert len(pool.batch(batch, **options)) == 2
        else:
            with pytest.raises(mnemic.BatchError) as raised:
                pool.batch(batch, **options)
            assert (raised.value.index, len(raised.value.outcomes)) == (index, index)
            assert isinstance(raised.value.error, mnemic.CancellationError)
            assert isinstance(raised.value.error, mnemic.RequestTimeoutError) is (means == "timeout")
    assert engine.log.texts() == ["BEGIN TRANSACTION", "INSERT A", "COMMIT"]
    assert engine.log.cancels


@both
@pytest.mark.parametrize("means", ["timeout", "handle"])
@pytest.mark.parametrize("at", ["SLEEP 60000", "SCAN 2", "WRITE 600"])
def test_a_batch_its_caller_stops_before_it_saved_anything_is_the_cancellation(
    engine: FakeEngine, kind: str, means: str, at: str
) -> None:
    options, stop = _stopping(engine, means, at)
    with pool_of(kind, url=engine.url) as pool:
        stop()
        with pytest.raises(mnemic.CancellationError) as raised:
            pool.batch(["INSERT A", "ROLLBACK", "BEGIN TRANSACTION", at, "COMMIT"], **options)
    assert isinstance(raised.value, mnemic.RequestTimeoutError) is (means == "timeout")
    texts = engine.log.texts()
    assert (texts.count("COMMIT"), texts[-1]) == (0, "ROLLBACK")


@both
@pytest.mark.parametrize("fails", ["refused", "terminated"])
@pytest.mark.parametrize("saved", [True, False])
def test_the_failure_of_the_last_commit_is_never_one_to_retry_once_the_batch_saved_something(
    engine: FakeEngine, kind: str, fails: str, saved: bool
) -> None:
    """Running it again would save those statements twice. The bare failure says that nothing was saved."""
    engine.refuse_commits, engine.terminate_commits = fails == "refused", int(fails != "refused")
    engine.spare = {"COMMIT": int(saved)}
    kinds = {"refused": mnemic.ConflictError, "terminated": mnemic.SessionTerminatedError}
    batch = [*SAVED, "INSERT B"] if saved else ["INSERT A", "ROLLBACK", "BEGIN TRANSACTION", "INSERT B"]
    policy = mnemic.RetryPolicy(error_classes=frozenset(mnemic.ErrorClass))
    with pool_of(kind, url=engine.url) as pool, pytest.raises(mnemic.MnemicError) as raised:
        pool.batch(batch)
    assert policy.retries(raised.value) is not saved
    if saved:
        assert isinstance(raised.value, mnemic.BatchError)
        assert (raised.value.index, len(raised.value.outcomes)) == (4, 4)
        assert type(raised.value.error) is kinds[fails]
    else:
        assert type(raised.value) is kinds[fails]


@both
def test_a_transaction_function_whose_batch_on_another_connection_saved_something_does_not_run_again(
    engine: FakeEngine, kind: str
) -> None:
    engine.refuse_commits, engine.spare = True, {"COMMIT": 1}
    runs = []
    with pool_of(kind, url=engine.url) as pool:

        def work(transaction: Any) -> None:
            runs.append(1)
            pool.batch([*SAVED, "INSERT B"])

        with pytest.raises(mnemic.BatchError):
            pool.run_transaction(work, retry=mnemic.RetryPolicy(attempts=3, initial_delay=0))
    assert len(runs) == 1


def _interrupted_behind(
    engine: FakeEngine, kind: str, statement: str, then: Callable[[Any, Any], Any], batch: list[str]
) -> None:
    """Runs a batch on a lease, and `then` with the lease and its connection once `statement` was answered."""

    def blocking() -> None:
        with mnemic.ConnectionPool(engine.url) as pool:
            lease = pool.acquire()
            connection = lease._connection
            answers = connection._batch_answers

            def answered(run: Any) -> None:
                answers(run)
                if run.answers[-1].mql == statement:
                    then(lease, connection)

            connection._batch_answers = answered  # type: ignore[method-assign]
            try:
                lease.batch(batch)
            finally:
                del connection._batch_answers
                lease.release()

    async def concurrent() -> None:
        async with mnemic.AsyncConnectionPool(engine.url) as pool:
            lease = await pool.acquire()
            connection = lease._connection
            answers = connection._batch_answers

            async def answered(run: Any) -> None:
                await answers(run)
                if run.answers[-1].mql == statement:
                    await then(lease, connection)

            connection._batch_answers = answered  # type: ignore[method-assign]
            try:
                await lease.batch(batch)
            finally:
                del connection._batch_answers
                await lease.release()

    if kind == "blocking":
        blocking()
    else:
        asyncio.run(concurrent())


@both
@pytest.mark.parametrize(("statement", "index"), [("COMMIT", 2), ("BEGIN TRANSACTION", 3), ("INSERT B", 4)])
def test_a_lease_given_back_once_its_batch_saved_something_is_the_batchs_error(
    engine: FakeEngine, kind: str, statement: str, index: int
) -> None:
    with pytest.raises(mnemic.BatchError) as raised:
        _interrupted_behind(engine, kind, statement, lambda lease, _: lease.release(), [*SAVED, "INSERT B"])
    assert (raised.value.index, len(raised.value.outcomes)) == (index, index)
    assert type(raised.value.error) is mnemic.InterfaceError
    assert "lease was released" in str(raised.value)
    assert engine.log.texts() == ["BEGIN TRANSACTION", *[*SAVED, "INSERT B"][:index]]


@both
def test_a_lease_given_back_before_its_batch_saved_anything_refuses_the_next_statement(
    engine: FakeEngine, kind: str
) -> None:
    batch = ["INSERT A", "COMMIT", "INSERT B"]
    with pytest.raises(mnemic.InterfaceError, match="lease was released") as raised:
        _interrupted_behind(engine, kind, "INSERT A", lambda lease, _: lease.release(), batch)
    assert type(raised.value) is mnemic.InterfaceError
    assert engine.log.texts() == ["BEGIN TRANSACTION", "INSERT A"]


@both
@pytest.mark.parametrize("ends", ["COMMIT", "ROLLBACK"])
@pytest.mark.parametrize(("statement", "index"), [("ends", 2), ("BEGIN TRANSACTION", 3)])
def test_a_connection_that_ends_between_two_statements_of_a_batch_is_the_batchs_error_at_the_second(
    engine: FakeEngine, kind: str, ends: str, statement: str, index: int
) -> None:
    batch = ["INSERT A", ends, "BEGIN TRANSACTION", "INSERT B"]
    with pytest.raises(mnemic.BatchError) as raised:
        _interrupted_behind(
            engine,
            kind,
            ends if statement == "ends" else statement,
            lambda _, connection: connection.close(),
            batch,
        )
    assert (raised.value.index, len(raised.value.outcomes)) == (index, index)
    assert type(raised.value.error) is mnemic.ConnectionClosedError
    assert engine.log.texts() == ["BEGIN TRANSACTION", *batch[:index]]


@both
@pytest.mark.parametrize("ends", ["COMMIT", "ROLLBACK"])
def test_a_statement_lost_outside_a_transaction_is_said_to_have_perhaps_been_saved(
    engine: FakeEngine, kind: str, ends: str
) -> None:
    with (
        pool_of(kind, url=engine.url, report_unknown_commit_outcomes=True) as pool,
        pytest.raises(mnemic.BatchError, match="so it may have been saved though its answer was lost") as raised,
    ):
        pool.batch(["INSERT A", ends, "CLOSE", "INSERT B"])
    assert raised.value.index == 2
    assert type(raised.value.error) is mnemic.ConnectionLostError
    assert all(name is None for _, name in engine.log.named), "no statement of a batch names a transaction"


def _by_hand(engine: FakeEngine, kind: str, *texts: str, asked: bool = True) -> None:
    """Runs a transaction begun by hand whose statements are these texts, and commits it."""

    def blocking() -> None:
        with mnemic.connect(engine.url, report_unknown_commit_outcomes=asked) as connection:
            transaction = connection.transaction()
            transaction.begin()
            for text in texts:
                transaction.execute(text)
            transaction.commit()

    async def concurrent() -> None:
        async with await mnemic.AsyncConnection.connect(engine.url, report_unknown_commit_outcomes=asked) as connection:
            transaction = connection.transaction()
            await transaction.begin()
            for text in texts:
                await transaction.execute(text)
            await transaction.commit()

    if kind == "blocking":
        blocking()
    else:
        asyncio.run(concurrent())


@both
@pytest.mark.parametrize("ends", ["lost", "answered in doubt"])
@pytest.mark.parametrize(
    ("texts", "commits", "number"),
    [
        (["INSERT A"], 0, 1),
        (["INSERT A", "COMMIT", "BEGIN TRANSACTION", "INSERT B"], 1, 2),
        (["ROLLBACK", "BEGIN TRANSACTION"], 0, 2),
    ],
)
def test_the_commit_of_a_transaction_names_the_one_its_statements_began_last(
    engine: FakeEngine, kind: str, ends: str, texts: list[str], commits: int, number: int
) -> None:
    engine.lose_commits, engine.doubt_commits = ends == "lost", ends != "lost"
    engine.spare = {"COMMIT": commits}
    with pytest.raises(mnemic.TransactionOutcomeUnknownError) as raised:
        _by_hand(engine, kind, *texts)
    assert raised.value.tx_id == begun_id(number)


@both
def test_the_commit_of_a_transaction_its_statements_ended_names_none(engine: FakeEngine, kind: str) -> None:
    engine.lose_commits, engine.spare = True, {"COMMIT": 1}
    with pytest.raises(mnemic.ConnectionLostError) as raised:
        _by_hand(engine, kind, "INSERT A", "COMMIT")
    assert type(raised.value) is mnemic.ConnectionLostError
