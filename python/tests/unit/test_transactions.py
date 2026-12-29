# SPDX-License-Identifier: Apache-2.0
"""Transactions, retried transactions and batches, synchronous and asynchronous, against the fake engine."""

from __future__ import annotations

import asyncio
import contextlib
import time
import uuid
from collections.abc import Iterator
from typing import cast

import pytest

import mnemic
from mnemic._transaction import may_commit_itself
from support.fake_engine import FakeEngine

FAST = mnemic.RetryPolicy(attempts=4, initial_delay=0.001, max_delay=0.01)


@pytest.fixture
def engine() -> Iterator[FakeEngine]:
    with FakeEngine() as running:
        yield running


def _connect(engine: FakeEngine) -> mnemic.Connection:
    return mnemic.connect(engine.url, heartbeat_interval=None)


# Synchronous transactions


def test_transaction_commits_its_statements(engine: FakeEngine) -> None:
    with _connect(engine) as connection:
        with connection.transaction() as transaction:
            assert transaction.tx_id is not None
            transaction.execute("INSERT A")
            states = [connection.session_state]
        states.append(connection.session_state)
        assert engine.log.texts() == ["BEGIN TRANSACTION", "INSERT A", "COMMIT"]
        assert states == [mnemic.SessionState.TRANSACTION, mnemic.SessionState.NONE]


def test_transaction_rolls_back_on_an_exception(engine: FakeEngine) -> None:
    with _connect(engine) as connection:
        with pytest.raises(KeyError), connection.transaction() as transaction:
            transaction.execute("INSERT A")
            raise KeyError("business rule")
        assert engine.log.texts() == ["BEGIN TRANSACTION", "INSERT A", "ROLLBACK"]


def test_transaction_isolation_is_named_in_its_begin(engine: FakeEngine) -> None:
    with _connect(engine) as connection, connection.transaction(isolation=mnemic.Isolation.SERIALIZABLE):
        pass
    assert engine.log.texts()[0] == "BEGIN TRANSACTION ISOLATION SERIALIZABLE"


def test_failed_commit_leaves_no_transaction_behind(engine: FakeEngine) -> None:
    with _connect(engine) as connection:
        with (
            pytest.raises(mnemic.UserError, match="TX_ABORTED"),
            connection.transaction() as transaction,
            pytest.raises(mnemic.UserError, match="UNIQUE_VIOLATION"),
        ):
            transaction.execute("FAIL USER UNIQUE_VIOLATION")
        assert connection.session_state is mnemic.SessionState.NONE


def test_run_transaction_retries_a_conflict(engine: FakeEngine) -> None:
    attempts = []

    def work(transaction: mnemic.Transaction) -> str:
        attempts.append(1)
        transaction.execute("CONFLICT key 2")
        return "done"

    with _connect(engine) as connection:
        assert connection.run_transaction(work, retry=FAST) == "done"
    assert len(attempts) == 3
    assert engine.log.texts().count("BEGIN TRANSACTION") == 3
    assert engine.log.texts().count("ROLLBACK") == 2
    assert engine.log.texts()[-1] == "COMMIT"


def test_run_transaction_gives_up_after_its_attempts(engine: FakeEngine) -> None:
    with _connect(engine) as connection, pytest.raises(mnemic.ConflictError):
        connection.run_transaction(lambda transaction: transaction.execute("CONFLICT key 99"), retry=FAST)
    assert engine.log.texts().count("BEGIN TRANSACTION") == 4


def test_run_transaction_does_not_retry_a_user_error(engine: FakeEngine) -> None:
    with _connect(engine) as connection, pytest.raises(mnemic.UserError):
        connection.run_transaction(lambda transaction: transaction.execute("FAIL USER UNIQUE_VIOLATION"), retry=FAST)
    assert engine.log.texts().count("BEGIN TRANSACTION") == 1


def test_run_transaction_never_retries_a_commit_of_unknown_outcome(engine: FakeEngine) -> None:
    engine.lose_commits = True
    with _connect(engine) as connection, pytest.raises(mnemic.ConnectionLostError):
        connection.run_transaction(lambda transaction: transaction.execute("INSERT A"), retry=FAST)
    assert engine.log.texts().count("BEGIN TRANSACTION") == 1


def test_run_transaction_retries_by_the_first_failure_inside_the_function(engine: FakeEngine) -> None:
    attempts = []

    def work(transaction: mnemic.Transaction) -> None:
        attempts.append(1)
        # The conflict aborts the transaction, so the next statement is refused with `User / TX_ABORTED`; the
        # conflict, the first failure, decides that the function runs again.
        with contextlib.suppress(mnemic.ConflictError):
            transaction.execute("CONFLICT first 1")
        transaction.execute("INSERT A")

    with _connect(engine) as connection:
        connection.run_transaction(work, retry=FAST)
    assert len(attempts) == 2
    assert engine.log.texts()[-1] == "COMMIT"


@pytest.mark.parametrize("asynchronous", [False, True], ids=["sync", "async"])
def test_run_transaction_commits_once_rows_left_unread_ended_and_keeps_them_readable(
    engine: FakeEngine, asynchronous: bool
) -> None:
    """A query's rows the function leaves unread are read to their end before the COMMIT, since an error ending them
    would decide the attempt, and stay readable afterwards; more of them than a connection holds before it stops
    reading for an unread answer do not stop it while the attempt waits for their end."""
    count = 6000

    def work(transaction: mnemic.Transaction) -> mnemic.Rows:
        return transaction.query(f"ROWS {count}")

    async def work_async(transaction: mnemic.AsyncTransaction) -> mnemic.AsyncRows:
        return await transaction.query(f"ROWS {count}")

    async def run_async() -> int:
        async with asyncio.timeout(10):
            async with await mnemic.AsyncConnection.connect(engine.url, heartbeat_interval=None) as connection:
                rows = await connection.run_transaction(work_async, retry=FAST)
                return len([row async for row in rows])

    if asynchronous:
        read = asyncio.run(run_async())
    else:
        with _connect(engine) as connection:
            read = len(list(connection.run_transaction(work, retry=FAST)))
    assert read == count
    assert engine.log.texts() == ["BEGIN TRANSACTION", f"ROWS {count}", "COMMIT"]


def test_run_transaction_holds_only_the_answers_that_may_still_decide(engine: FakeEngine) -> None:
    """An attempt keeps the answer of a statement its function sent only while it may decide the attempt: one still
    answering, unread, or failed; one read to an end that is no failure leaves it, so a function of many statements
    holds none of theirs."""
    held: list[list[int]] = []

    def work(transaction: mnemic.Transaction) -> None:
        attempt = transaction._connection._attempt
        assert attempt is not None
        for _ in range(100):
            transaction.execute("INSERT A")
        list(transaction.query("ROWS 3"))
        unread = transaction.query("ROWS 2")
        with contextlib.suppress(mnemic.UserError):
            transaction.execute("FAIL USER UNKNOWN_FIELD")
        held.append(sorted(attempt.started))
        held.append([unread._answer.request_id])

    with _connect(engine) as connection, pytest.raises(mnemic.UserError, match="UNKNOWN_FIELD"):
        connection.run_transaction(work, retry=FAST)
    started, (unread,) = held
    assert started == [unread, unread + 1]


def test_run_transaction_does_not_retry_when_the_first_failure_is_not_retryable(engine: FakeEngine) -> None:
    def work(transaction: mnemic.Transaction) -> None:
        with contextlib.suppress(mnemic.UserError):
            transaction.execute("FAIL USER UNIQUE_VIOLATION")
        transaction.execute("CONFLICT later 1")

    with _connect(engine) as connection, pytest.raises(mnemic.UserError, match="TX_ABORTED"):
        connection.run_transaction(work, retry=FAST)
    assert engine.log.texts().count("BEGIN TRANSACTION") == 1


class _OwnFailure(Exception):
    """A failure of the application's own, which holds no error of the server's."""


_ATTEMPTS_WHOSE_ROLLBACK_FAILS = {
    "a statement's error of a retryable class": (
        "CONFLICT key 9",
        mnemic.ConflictError,
        mnemic.ErrorClass.CONFLICT,
        "TX_CONFLICT_FWW",
        True,
    ),
    "a statement's error of another class": (
        "FAIL USER UNIQUE_VIOLATION",
        mnemic.UserError,
        mnemic.ErrorClass.USER,
        "UNIQUE_VIOLATION",
        False,
    ),
    "the function's own failure": (None, _OwnFailure, None, None, False),
}
"""Each attempt failure a failed ROLLBACK follows: the statement that fails, or None for the function's own failure
after a statement, and what the error raised answers with: the failure's type, class, code and retryability."""


def _fail(statement: str | None) -> None:
    if statement is None:
        raise _OwnFailure("business rule")


def _assert_rollback_failed(
    raised: BaseException,
    failure_type: type[Exception],
    error_class: mnemic.ErrorClass | None,
    code: str | None,
    retryable: bool,
) -> None:
    """The error a failed ROLLBACK raises after an attempt's failure answers as that failure would, with the
    rollback's failure reachable from it."""
    assert issubclass(mnemic.RollbackFailedError, ExceptionGroup)
    assert issubclass(mnemic.RollbackFailedError, mnemic.MnemicError)
    assert isinstance(raised, mnemic.RollbackFailedError)
    assert raised.error_class is error_class
    assert raised.code == code
    assert FAST.retries(raised) is retryable
    assert isinstance(raised.failure, failure_type)
    assert isinstance(raised.rollback, mnemic.InternalError)
    assert raised.rollback.code == "INTERNAL_ERROR"
    assert raised.exceptions == (raised.failure, raised.rollback)
    matched, _ = raised.split(failure_type)
    assert matched is not None
    assert matched.exceptions == (raised.failure,)


@pytest.mark.parametrize(
    ("statement", "failure_type", "error_class", "code", "retryable"),
    list(_ATTEMPTS_WHOSE_ROLLBACK_FAILS.values()),
    ids=list(_ATTEMPTS_WHOSE_ROLLBACK_FAILS),
)
@pytest.mark.parametrize("api", ["run_transaction", "with block"])
def test_a_failed_rollback_raises_an_error_that_answers_as_the_attempts_failure(
    engine: FakeEngine,
    api: str,
    statement: str | None,
    failure_type: type[Exception],
    error_class: mnemic.ErrorClass | None,
    code: str | None,
    retryable: bool,
) -> None:
    engine.fail_rollbacks = "INTERNAL_ERROR"

    def work(transaction: mnemic.Transaction) -> None:
        transaction.execute("INSERT A")
        _fail(statement)
        transaction.execute(statement or "INSERT B")

    with _connect(engine) as connection:
        with pytest.raises(mnemic.RollbackFailedError) as failed:
            if api == "run_transaction":
                connection.run_transaction(work, retry=FAST)
            else:
                with connection.transaction() as transaction:
                    work(transaction)
        assert connection.closed
    _assert_rollback_failed(failed.value, failure_type, error_class, code, retryable)
    assert engine.log.texts().count("BEGIN TRANSACTION") == 1


@pytest.mark.parametrize(
    ("statement", "failure_type", "error_class", "code", "retryable"),
    list(_ATTEMPTS_WHOSE_ROLLBACK_FAILS.values()),
    ids=list(_ATTEMPTS_WHOSE_ROLLBACK_FAILS),
)
@pytest.mark.parametrize("api", ["run_transaction", "async with block"])
def test_an_async_failed_rollback_raises_an_error_that_answers_as_the_attempts_failure(
    engine: FakeEngine,
    api: str,
    statement: str | None,
    failure_type: type[Exception],
    error_class: mnemic.ErrorClass | None,
    code: str | None,
    retryable: bool,
) -> None:
    engine.fail_rollbacks = "INTERNAL_ERROR"

    async def work(transaction: mnemic.AsyncTransaction) -> None:
        await transaction.execute("INSERT A")
        _fail(statement)
        await transaction.execute(statement or "INSERT B")

    async def run() -> BaseException:
        async with await mnemic.AsyncConnection.connect(engine.url, heartbeat_interval=None) as connection:
            with pytest.raises(mnemic.RollbackFailedError) as failed:
                if api == "run_transaction":
                    await connection.run_transaction(work, retry=FAST)
                else:
                    async with connection.transaction() as transaction:
                        await work(transaction)
            assert connection.closed
            return failed.value

    _assert_rollback_failed(asyncio.run(run()), failure_type, error_class, code, retryable)
    assert engine.log.texts().count("BEGIN TRANSACTION") == 1


@pytest.mark.parametrize("asynchronous", [False, True], ids=["sync", "async"])
@pytest.mark.parametrize("notice", [False, True], ids=["the connection ends", "a SessionTerminated notice"])
def test_a_rollback_lost_with_its_connection_is_reported_only_by_hand(
    engine: FakeEngine, notice: bool, asynchronous: bool
) -> None:
    """The end of the session rolled the transaction back. A function and a batch end as what failed them says, and a
    transaction begun by hand says that its ROLLBACK was never answered."""
    engine.terminate_rollbacks, engine.end_rollbacks = notice, not notice
    lost: type[Exception] = mnemic.SessionTerminatedError if notice else mnemic.ConnectionLostError
    batch = ["INSERT A", "FAIL USER UNKNOWN_FIELD"]

    async def concurrent(how: str) -> None:
        async with await mnemic.AsyncConnection.connect(engine.url, heartbeat_interval=None) as connection:
            if how == "batch":
                await connection.batch(batch)
            elif how == "function":
                await connection.run_transaction(lambda transaction: transaction.execute(batch[1]), retry=FAST)
            else:
                async with connection.transaction() as transaction:
                    await transaction.execute(batch[1])

    def run(how: str) -> BaseException:
        with pytest.raises((mnemic.MnemicError, ExceptionGroup)) as failed:
            if asynchronous:
                asyncio.run(concurrent(how))
                return failed.value
            with _connect(engine) as connection:
                if how == "batch":
                    connection.batch(batch)
                elif how == "function":
                    connection.run_transaction(lambda transaction: transaction.execute(batch[1]), retry=FAST)
                else:
                    with connection.transaction() as transaction:
                        transaction.execute(batch[1])
        return failed.value

    for how, kind in (("batch", mnemic.BatchError), ("function", mnemic.UserError)):
        error = run(how)
        assert type(error) is kind
        assert not getattr(error, "__notes__", [])
    by_hand = run("by hand")
    assert isinstance(by_hand, mnemic.RollbackFailedError)
    assert isinstance(by_hand.failure, mnemic.UserError)
    assert isinstance(by_hand.rollback, lost)
    assert engine.log.texts().count("ROLLBACK") == 3


@pytest.mark.parametrize("asynchronous", [False, True], ids=["sync", "async"])
def test_a_connection_with_no_other_reports_the_failure_whose_rollback_was_lost(
    engine: FakeEngine, asynchronous: bool
) -> None:
    engine.end_rollbacks = True

    async def concurrent() -> None:
        async with await mnemic.AsyncConnection.connect(engine.url, heartbeat_interval=None) as connection:
            await connection.run_transaction(lambda transaction: transaction.execute("CONFLICT lost 9"), retry=FAST)

    with pytest.raises(mnemic.ConflictError):
        if asynchronous:
            asyncio.run(concurrent())
        else:
            with _connect(engine) as connection:
                connection.run_transaction(lambda transaction: transaction.execute("CONFLICT lost 9"), retry=FAST)
    assert engine.log.texts() == ["BEGIN TRANSACTION", "CONFLICT lost 9", "ROLLBACK"]


def test_a_refusal_the_function_catches_decides_nothing(engine: FakeEngine) -> None:
    attempts = []

    def work(transaction: mnemic.Transaction) -> None:
        attempts.append(1)
        with contextlib.suppress(ValueError):
            transaction.execute("INSERT @x", {"x": "\ud800"})
        transaction.execute("CONFLICT refused 1")

    with _connect(engine) as connection:
        connection.run_transaction(work, retry=FAST)
    assert len(attempts) == 2


@pytest.mark.parametrize("failing", ["work", "rollback"])
def test_rollback_cleanup_failed_always_stops_the_retries(engine: FakeEngine, failing: str) -> None:
    def work(transaction: mnemic.Transaction) -> None:
        if failing == "work":
            with contextlib.suppress(mnemic.TransientError):
                transaction.execute("FAIL TRANSIENT ROLLBACK_CLEANUP_FAILED")
        transaction.execute("CONFLICT cleanup 9")

    with _connect(engine) as connection, pytest.raises((mnemic.MnemicError, ExceptionGroup)):
        if failing == "rollback":
            # The rollback itself reports the cleanup failure.
            engine.fail_rollbacks = "ROLLBACK_CLEANUP_FAILED"
        connection.run_transaction(work, retry=FAST)
    assert engine.log.texts().count("BEGIN TRANSACTION") == 1


def test_a_commit_session_termination_failed_is_lost_for_the_connection(engine: FakeEngine) -> None:
    engine.terminate_commits = 1
    with _connect(engine) as connection, pytest.raises(mnemic.SessionTerminatedError):
        connection.run_transaction(lambda transaction: transaction.execute("INSERT A"), retry=FAST)


def test_async_run_transaction_retries_by_the_first_failure_and_stops_at_a_failed_rollback(
    engine: FakeEngine,
) -> None:
    async def run() -> int:
        async with await mnemic.AsyncConnection.connect(engine.url, heartbeat_interval=None) as connection:
            attempts = []

            async def work(transaction: mnemic.AsyncTransaction) -> None:
                attempts.append(1)
                with contextlib.suppress(mnemic.ConflictError):
                    await transaction.execute("CONFLICT async-first 1")
                await transaction.execute("INSERT A")

            await connection.run_transaction(work, retry=FAST)
            engine.fail_rollbacks = "INTERNAL_ERROR"
            with pytest.raises(ExceptionGroup) as failed:
                await connection.run_transaction(
                    lambda transaction: transaction.execute("CONFLICT async-rollback 9"), retry=FAST
                )
            assert connection.closed
            assert [type(error) for error in failed.value.exceptions] == [mnemic.ConflictError, mnemic.InternalError]
            return len(attempts)

    assert asyncio.run(run()) == 2
    assert engine.log.texts().count("BEGIN TRANSACTION") == 3


def test_retry_policy_backs_off_with_jitter_within_its_bounds() -> None:
    policy = mnemic.RetryPolicy(attempts=10, initial_delay=0.01, max_delay=0.05)
    delays = [policy.delay(attempt) for attempt in range(1, 10) for _ in range(20)]
    assert all(0 <= delay <= 0.05 for delay in delays)
    assert max(delays) > 0.02
    assert policy.retries(mnemic.ConflictError("x", error_class=mnemic.ErrorClass.CONFLICT, code="TX_CONFLICT_FWW"))
    assert policy.retries(mnemic.TransientError("x", error_class=mnemic.ErrorClass.TRANSIENT, code="DEADLOCK"))
    assert policy.retries(
        mnemic.ResourcePressureError("x", error_class=mnemic.ErrorClass.RESOURCE_PRESSURE, code="REQUEST_QUEUE_FULL")
    )
    assert not policy.retries(mnemic.UserError("x", error_class=mnemic.ErrorClass.USER, code="TX_ABORTED"))
    assert not policy.retries(mnemic.UserError("x", error_class=mnemic.ErrorClass.USER, code="UNIQUE_VIOLATION"))
    assert policy.error_classes == {
        mnemic.ErrorClass.TRANSIENT,
        mnemic.ErrorClass.CONFLICT,
        mnemic.ErrorClass.RESOURCE_PRESSURE,
    }
    assert not policy.retries(mnemic.ConnectionLostError("x"))
    with pytest.raises(ValueError, match="attempts"):
        mnemic.RetryPolicy(attempts=0)


# Synchronous batches


def test_batch_commits_after_every_statement_succeeded(engine: FakeEngine) -> None:
    with _connect(engine) as connection:
        outcomes = connection.batch(["INSERT A", ("INSERT B @x", {"x": 1}), "RETURNING 2 1"])
        assert [outcome.kind for outcome in outcomes] == [
            mnemic.OutcomeKind.AFFECTED,
            mnemic.OutcomeKind.AFFECTED,
            mnemic.OutcomeKind.ROWS,
        ]
        assert engine.log.texts() == ["BEGIN TRANSACTION", "INSERT A", "INSERT B @x", "RETURNING 2 1", "COMMIT"]
        assert connection.session_state is mnemic.SessionState.NONE


def test_batch_failure_cancels_the_rest_and_rolls_back(engine: FakeEngine) -> None:
    with _connect(engine) as connection:
        with pytest.raises(mnemic.BatchError) as failed:
            # The pause behind the failure lets the client read it while the statements after it still await their
            # answers, which it then cancels.
            connection.batch(["INSERT A", "FAIL USER UNIQUE_VIOLATION 300", "SLEEP 2000", "SLEEP 2000"])
        assert failed.value.index == 1
        assert len(failed.value.outcomes) == 1
        assert isinstance(failed.value.error, mnemic.UserError)
        texts = engine.log.texts()
        assert "COMMIT" not in texts
        assert texts[-1] == "ROLLBACK"
        assert len(engine.log.cancels) == 2
        assert connection.session_state is mnemic.SessionState.NONE
        assert connection.execute("OK").affected_count == 0


def test_batch_whose_begin_fails_sends_nothing_else(engine: FakeEngine) -> None:
    with _connect(engine) as connection:
        connection.execute("BEGIN TRANSACTION")
        engine.log.statements.clear()
        with pytest.raises(mnemic.MnemicError):
            connection.batch(["FAIL USER INVALID_TRANSACTION_STATE"])


@pytest.mark.parametrize(
    ("texts", "itself"),
    [
        ([], False),
        (["FROM [A]", "WITH x AS (1)", "INSERT INTO [A]", "UPDATE [A]", "REPLACE [A]"], False),
        (["DELETE FROM [A]", "SEAL [A]", "UNSEAL [A]"], False),
        (["-- COMMIT\n /* a /* nested */ comment */ insert INTO [A]", "\tdelete[A]"], False),
        (["INSERT INTO [A]", "COMMIT"], True),
        (["ROLLBACK"], True),
        (["BEGIN TRANSACTION"], True),
        (["/*half*/commit;"], True),
        (["GRANT [Writer] TO [app]"], True),
        (["CREATE INDEX [B] ON [A]"], True),
        (["EXPLODE A PLUGIN"], True),
        (["INSERTS INTO [A]"], True),
        (["\u00a0INSERT INTO [A]"], True),
        (["[INSERT]"], True),
        ([""], True),
    ],
)
def test_a_batch_may_commit_itself_unless_every_first_word_is_known_to_be_safe(texts: list[str], itself: bool) -> None:
    assert may_commit_itself(texts) is itself


def test_the_error_of_a_batch_speaks_of_what_its_statements_commit_by_themselves(engine: FakeEngine) -> None:
    alone = "so nothing was committed but what its statements commit by themselves"
    with _connect(engine) as connection, pytest.raises(mnemic.BatchError, match=alone):
        connection.batch(["INSERT A", "FAIL USER UNIQUE_VIOLATION"])


def test_batch_timeout_stops_it_and_commits_nothing(engine: FakeEngine) -> None:
    with _connect(engine) as connection:
        started = time.monotonic()
        with pytest.raises(mnemic.RequestTimeoutError):
            connection.batch(["INSERT A", "SLEEP 5000", "INSERT B"], timeout=0.2)
        assert time.monotonic() - started < 3
        assert "COMMIT" not in engine.log.texts()
        assert connection.session_state is mnemic.SessionState.NONE


def test_batch_refuses_a_statement_it_cannot_send_before_beginning(engine: FakeEngine) -> None:
    with _connect(engine) as connection, pytest.raises(TypeError):
        connection.batch(["INSERT A", ("INSERT B @x", {"x": object()})])
    assert engine.log.texts() == []


def test_pool_transactions_and_batches(engine: FakeEngine) -> None:
    with mnemic.ConnectionPool(engine.url, heartbeat_interval=None) as pool:
        with pool.transaction() as transaction:
            transaction.execute("INSERT A")
        assert pool.run_transaction(lambda transaction: transaction.execute("CONFLICT p 1").affected_count, retry=FAST)
        assert len(pool.batch(["INSERT A", "INSERT B"])) == 2
        assert pool.leased_count == 0


# Asynchronous


def test_async_transaction_commits_and_rolls_back(engine: FakeEngine) -> None:
    async def run() -> None:
        async with await mnemic.AsyncConnection.connect(engine.url, heartbeat_interval=None) as connection:
            async with connection.transaction() as transaction:
                await transaction.execute("INSERT A")
            with pytest.raises(KeyError):
                async with connection.transaction() as transaction:
                    await transaction.execute("INSERT B")
                    raise KeyError("rule")

    asyncio.run(run())
    assert engine.log.texts() == [
        "BEGIN TRANSACTION",
        "INSERT A",
        "COMMIT",
        "BEGIN TRANSACTION",
        "INSERT B",
        "ROLLBACK",
    ]


def test_async_run_transaction_retries(engine: FakeEngine) -> None:
    async def run() -> int:
        async with await mnemic.AsyncConnection.connect(engine.url, heartbeat_interval=None) as connection:

            async def work(transaction: mnemic.AsyncTransaction) -> int:
                outcome = await transaction.execute("CONFLICT async 2")
                return outcome.affected_count or 0

            return await connection.run_transaction(work, retry=FAST)

    assert asyncio.run(run()) == 1
    assert engine.log.texts().count("BEGIN TRANSACTION") == 3


def test_async_batch_and_its_failure(engine: FakeEngine) -> None:
    async def run() -> mnemic.BatchError:
        async with mnemic.AsyncConnectionPool(engine.url, heartbeat_interval=None) as pool:
            assert len(await pool.batch(["INSERT A", "INSERT B"])) == 2
            with pytest.raises(mnemic.BatchError) as failed:
                await pool.batch(["FAIL CONFLICT TX_CONFLICT_FWW", "SLEEP 2000"])
            outcome = await pool.run_transaction(lambda transaction: transaction.execute("OK"), retry=FAST)
            assert outcome.affected_count == 0
            return failed.value

    failure = asyncio.run(run())
    assert failure.index == 0
    assert isinstance(failure.error, mnemic.ConflictError)
    texts = engine.log.texts()
    assert texts.count("COMMIT") == 2
    assert texts[texts.index("FAIL CONFLICT TX_CONFLICT_FWW") :].count("ROLLBACK") == 1


def test_async_batch_cancelled_by_its_task_rolls_back(engine: FakeEngine) -> None:
    async def run() -> int:
        async with await mnemic.AsyncConnection.connect(engine.url, heartbeat_interval=None) as connection:
            task = asyncio.create_task(connection.batch(["INSERT A", "SLEEP 5000", "INSERT B"]))
            await asyncio.sleep(0.1)
            task.cancel()
            with pytest.raises(asyncio.CancelledError):
                await task
            await connection.execute("OK")
            return int(connection.session_state)

    assert asyncio.run(run()) == 0
    assert "COMMIT" not in engine.log.texts()
    assert "ROLLBACK" in engine.log.texts()


@pytest.mark.parametrize("way", ["transaction", "run_transaction", "batch"])
def test_a_commit_answered_in_doubt_names_the_transaction_its_begin_returned(engine: FakeEngine, way: str) -> None:
    """Both APIs report it as an unknown outcome, never as a batch's error, and run nothing again."""
    engine.doubt_commits = True
    runs = 0

    def work(transaction: mnemic.Transaction) -> None:
        nonlocal runs
        runs += 1

    async def async_work(transaction: mnemic.AsyncTransaction) -> None:
        work(cast("mnemic.Transaction", transaction))

    with mnemic.connect(engine.url) as connection, pytest.raises(mnemic.TransactionOutcomeUnknownError) as blocking:
        if way == "batch":
            connection.batch(["INSERT"])
        elif way == "run_transaction":
            connection.run_transaction(work, retry=mnemic.RetryPolicy(error_classes=frozenset(mnemic.ErrorClass)))
        else:
            with connection.transaction():
                pass

    async def run() -> None:
        async with await mnemic.AsyncConnection.connect(engine.url) as connection:
            if way == "batch":
                await connection.batch(["INSERT"])
            elif way == "run_transaction":
                policy = mnemic.RetryPolicy(error_classes=frozenset(mnemic.ErrorClass))
                await connection.run_transaction(async_work, retry=policy)
            else:
                async with connection.transaction():
                    pass

    with pytest.raises(mnemic.TransactionOutcomeUnknownError) as awaited:
        asyncio.run(run())
    for raised in (blocking.value, awaited.value):
        assert raised.tx_id == uuid.UUID(bytes=bytes(range(16)))
        assert raised.code == "COMMIT_OUTCOME_UNKNOWN"
        assert isinstance(raised, mnemic.CancellationError)
    assert runs == (2 if way == "run_transaction" else 0)
