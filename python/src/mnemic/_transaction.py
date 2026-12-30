# SPDX-License-Identifier: Apache-2.0
"""What transactions, retried transactions and batches share between the two APIs, without I/O."""

from __future__ import annotations

import enum
import random
import uuid
from collections.abc import Iterable, Mapping, Sequence
from dataclasses import dataclass, field
from typing import Final, TypeAlias

from mnemic._client import (
    BOUNDARIES,
    COMMITS_NOTHING_ITSELF,
    ENDS,
    HOLDS,
    Outcome,
    PendingAnswer,
    first_word,
    sent_failure,
)
from mnemic._statement import Statement, compile_statement, statement_text
from mnemic.errors import (
    COMMIT_OUTCOME_UNKNOWN,
    BatchError,
    CancellationError,
    ConnectionClosedError,
    ConnectionLostError,
    ErrorClass,
    InterfaceError,
    MnemicError,
    ProtocolError,
    RollbackFailedError,
    ServerError,
    SessionEndedError,
    SessionTerminatedError,
    TransactionOutcomeUnknownError,
    TransportError,
    outcome_unknown,
)
from mnemic.protocol.events import RequestFailed
from mnemic.protocol.frames import ErrorFrame, MqlOk, ResultEnd, encode_execute_mql
from mnemic.protocol.framing import MAX_FRAME_LENGTH
from mnemic.types import SessionState

__all__ = [
    "Attempt",
    "BatchRun",
    "BatchStatement",
    "Isolation",
    "Rerun",
    "RetryPolicy",
    "batch_texts",
    "begin_statement",
    "commit_failure",
    "compile_batch",
    "reports_the_end",
    "transaction_not_active",
]


class Isolation(enum.Enum):
    """The isolation a transaction begins with."""

    SNAPSHOT = "SNAPSHOT"
    """Snapshot isolation, the default: writers conflict first-writer-wins."""
    SERIALIZABLE = "SERIALIZABLE"
    """Commit-time validation of what the transaction read; `COMMIT` can fail with a `Conflict` to retry."""


def begin_statement(isolation: Isolation | None) -> str:
    if isolation is None:
        return "BEGIN TRANSACTION"
    return f"BEGIN TRANSACTION ISOLATION {isolation.value}"


COMMIT: Final = "COMMIT"
ROLLBACK: Final = "ROLLBACK"
UNSUBSCRIBE: Final = "UNSUBSCRIBE @id"
"""Ends a subscription, naming it by the identifier the server gave it, as the parameter `id`."""
DEFAULT_UNSUBSCRIBE_TIMEOUT: Final = 10.0
"""Seconds a subscription's `UNSUBSCRIBE` may take when it is closed."""


def is_commit(answer: PendingAnswer) -> bool:
    """Whether a statement is a `COMMIT` by its first word, whose letters are of either case."""
    return first_word(answer.mql or "") == COMMIT


ROLLED_BACK: Final = SessionState.TRANSACTION | SessionState.MIGRATION
"""What a session holds that a `ROLLBACK` ends."""


def holds_transaction(state: SessionState) -> bool:
    return bool(state & SessionState.TRANSACTION)


RETRYABLE_CLASSES: Final = frozenset({ErrorClass.TRANSIENT, ErrorClass.CONFLICT, ErrorClass.RESOURCE_PRESSURE})
"""The error classes whose remedy is to run the transaction again, as the errors page names them."""


@dataclass(frozen=True, slots=True)
class RetryPolicy:
    """When `run_transaction` runs its function again, and how long it waits first.

    A failure is retried when the server answered it with an error of one of `error_classes`, by default exactly the
    retryable classes `Transient`, `Conflict` and `ResourcePressure`: whether a failure is worth retrying is decided by
    its class alone. Anything else is never retried, and neither is a `COMMIT` whose outcome is unknown, since it may
    have committed. The wait before attempt n is drawn uniformly from zero to
    `min(max_delay, initial_delay * multiplier ** (n - 2))`, full jitter.

    A pool that follows several servers counts only the attempts that ended in a conflict or for a lack of resources,
    and waits by the policy after those alone. An attempt whose server changed or went away has the `select_timeout` of
    the pool instead, unless the policy makes a single attempt.
    """

    attempts: int = 5
    """Attempts in all, the first included."""
    initial_delay: float = 0.02
    max_delay: float = 1.0
    multiplier: float = 2.0
    error_classes: frozenset[ErrorClass] = field(default=RETRYABLE_CLASSES)

    def __post_init__(self) -> None:
        if self.attempts < 1:
            raise ValueError("A retry policy makes at least one of its attempts.")
        if self.initial_delay < 0 or self.max_delay < 0:
            raise ValueError("A retry policy's delays are zero or a positive number of seconds.")
        if self.multiplier < 1:
            raise ValueError("A retry policy's multiplier is at least 1.")

    def retries(self, error: BaseException) -> bool:
        """Whether a failure is one to run the transaction again for: a `RollbackFailedError` answers as the
        transaction's failure it holds, though the transaction that raised it runs nothing again."""
        failure = error.failure if isinstance(error, RollbackFailedError) else error
        if isinstance(failure, TransactionOutcomeUnknownError):
            # Running the work again could apply it twice, whatever the class.
            return False
        return isinstance(error, (ServerError, RollbackFailedError)) and error.error_class in self.error_classes

    def delay(self, attempt: int) -> float:
        """Seconds to wait after the failed attempt `attempt` (counted from 1) before the next one."""
        ceiling = min(self.max_delay, self.initial_delay * self.multiplier ** (attempt - 1))
        # Jitter spreads retries apart; it needs no cryptographic randomness.
        return random.uniform(0.0, ceiling)  # noqa: S311


NO_RETRY: Final = RetryPolicy(attempts=1)

ROLLBACK_CLEANUP_FAILED: Final = "ROLLBACK_CLEANUP_FAILED"
"""The code after which the database refuses ordinary statements until it is reopened, so no attempt follows it."""


def transaction_not_active() -> InterfaceError:
    """The refusal of a statement on a transaction that is not active, since it ended or never began: a handle the
    application finished, which runs no statement, and not the connection's end."""
    return InterfaceError("The transaction is not active, so it runs no statement.")


def reports_the_end(error: BaseException) -> bool:
    """Whether a failure reports the end of its connection: the connection lost, faulted or closed under a request, a
    SessionTerminated notice, or a request the client refused, unwritten, because the connection had ended already.

    The class alone says so, which is why the client refused a statement, never whether the connection had ended when
    the statement was sent: a value refused for what it holds, or a misuse such as beginning a transaction twice, is
    the function's own failure, whatever became of the connection meanwhile.
    """
    return isinstance(
        error, (TransportError, ProtocolError, SessionTerminatedError, SessionEndedError, ConnectionClosedError)
    )


def commit_failure(error: ServerError, tx_id: uuid.UUID | None) -> ServerError:
    """The failure of the `COMMIT` of the transaction `tx_id`, which its `BEGIN TRANSACTION` returned: one answered
    `COMMIT_OUTCOME_UNKNOWN` is a `TransactionOutcomeUnknownError` naming the transaction, and any other, or one of a
    transaction nobody can name, is itself."""
    if tx_id is None or isinstance(error, TransactionOutcomeUnknownError) or error.code != COMMIT_OUTCOME_UNKNOWN:
        return error
    return outcome_unknown(error.message, error.error_class, error.code, tx_id, error.session_state)


def _batch_in_doubt(error: MnemicError) -> MnemicError:
    """The failure of the connection under a batch's `COMMIT`, written and never answered, that names no transaction:
    the last one on a connection that does not report unknown commit outcomes, or sent into no transaction, and any of
    the batch's own statements. An error of the same kind, never a `BatchError`, whose message says what running the
    batch again may do."""
    doubt = type(error)(
        "The connection ended before the batch's COMMIT was answered, so the outcome of the commit is unknown, and "
        f"running the batch again may apply it twice: {error}"
    )
    # A `ConnectionClosedError` is caused by the connection's end, and by nothing when the application closed it.
    doubt.__cause__ = error.__cause__ if isinstance(error, ConnectionClosedError) else error
    return doubt


def never_answered(answer: PendingAnswer) -> bool:
    """Whether a request was written and its answer lost with the connection, so that it may have run. The notice that
    ends a session fails only requests that never ran."""
    terminal = answer.terminal
    return (
        isinstance(terminal, RequestFailed)
        and terminal.written
        and not isinstance(terminal.error, (SessionTerminatedError, SessionEndedError))
    )


class Rerun(enum.Enum):
    """What follows a failed attempt of a retried transaction, as its deciding failure says."""

    NOTHING = "nothing runs the attempt again"
    SAME_CONNECTION = "the attempt runs again on the same connection"
    NEW_CONNECTION = "the attempt runs again on another connection, since its own ended"


def reached_the_session(error: BaseException) -> bool:
    """Whether a written statement's failure reached the session, and so fails its transaction: an error the server
    answered, a cancellation it answered included, or the connection's end under it; a cancellation the client settled
    without an error of the server's, as it does a query whose rows the server marked a prefix, aborted nothing."""
    if isinstance(error, ServerError) and error.answered:
        return True
    return isinstance(error, MnemicError) and reports_the_end(error)


def went_with_the_session(rollback_error: BaseException) -> bool:
    """Whether a written `ROLLBACK` was lost with its connection rather than answered with an error. No `COMMIT` was
    written, and the end of the session rolls the transaction back, whether the `ROLLBACK` ran or not."""
    return reports_the_end(rollback_error) or not isinstance(rollback_error, ServerError)


def note_rollback(error: BaseException, rollback: Exception | None) -> None:
    """Note on `error` the failure of the ROLLBACK written after it, where no `RollbackFailedError` holds the two: a
    batch's, and an exception that is no `Exception`, which no group holds."""
    if rollback is not None:
        error.add_note(f"The rollback that followed failed too, so the connection is closed: {rollback}")


def _cleanup_failed(error: BaseException | None) -> bool:
    return isinstance(error, ServerError) and error.code == ROLLBACK_CLEANUP_FAILED


class Attempt:
    """What one attempt of a retried transaction ran into, which decides whether the function runs again, and where.

    The conventions page's retrying transactions: the attempt is decided by the first failure, in the order the client
    sent them, of a statement it sent while the function ran, caught or not, read or not, an error the server answered
    or the end of the connection under it, before its answer or while its rows arrived, which `settle` finds once each
    of them reached its terminal frame. When none failed, the failure that ended the attempt decides, its `BEGIN
    TRANSACTION`'s, the function's own or its `COMMIT`'s, so a statement the client refused before sending it decides
    only when the function lets it out, as the connection's end when the client refused it because the connection had
    ended (`reports_the_end`), and otherwise as the function's own failure. `follows` says what that failure leads to.
    """

    __slots__ = (
        "_ended_in",
        "_failed_in",
        "_seen",
        "cancelled",
        "cleanup_failed",
        "commit_unknown",
        "inside",
        "rollback_error",
        "started",
        "working",
    )

    def __init__(self) -> None:
        self.working = False
        """Whether the function runs: the statements sent meanwhile are the attempt's own."""
        self.started: dict[int, PendingAnswer] = {}
        """The answers of the statements the client sent while the function ran, by request in the order it sent
        them, but for those the application read to an end that is no failure, which decide nothing, so a function of
        many statements holds only those still answering, unread or failed."""
        self._seen: dict[int, MnemicError] = {}
        """The failures the application read, by request, so the one that decides is the very one it saw."""
        self.cleanup_failed = False
        """Whether a statement of the attempt, its `BEGIN TRANSACTION` and `COMMIT` included, failed with
        `ROLLBACK_CLEANUP_FAILED`."""
        self.inside: MnemicError | None = None
        """The first failure of a statement the client sent while the function ran, once `settle` found it."""
        self.cancelled = False
        """Whether that statement's caller had cancelled it, by its timeout, its handle, a cancelled task or a result
        closed early, which runs nothing again, whatever answered the statement, or nothing at all."""
        self.commit_unknown = False
        """Whether that statement is a `COMMIT` of the function's own, written and never answered, which may have
        committed."""
        self._ended_in: int | None = None
        """The first request the function sent whose answer is a success on a session that then held no transaction."""
        self._failed_in: int | None = None
        """The request of the statement `inside` is the failure of."""
        self.rollback_error: BaseException | None = None
        """The error the server answered the `ROLLBACK` with that ended the attempt, whose connection was then
        closed; `None` for one lost with its connection, which is no failed one."""

    @property
    def ended_by_work(self) -> bool:
        """Whether the function ended the transaction itself, by a `COMMIT` or a `ROLLBACK` it sent, on its handle or as
        a statement: a statement of its own succeeded, before any of them failed, and left the session without a
        transaction. What it did is done, so the client sends no `COMMIT` of its own and runs nothing again. A failed
        statement makes the transaction abort-only, so a statement that ends one after that rolled it back."""
        ended = self._ended_in
        return ended is not None and (self._failed_in is None or ended < self._failed_in)

    def _succeeded(self, answer: PendingAnswer) -> None:
        """Note a statement of the function that ended without a failure: whether it ended the transaction."""
        terminal = answer.terminal
        if isinstance(terminal, (MqlOk, ResultEnd)) and not holds_transaction(terminal.session_state):
            self._ended_in = min(answer.request_id, self._ended_in or answer.request_id)

    def sent(self, answer: PendingAnswer) -> None:
        """The client wrote, or queued to write, a statement, whose answer is the attempt's while the function runs."""
        if self.working:
            self.started[answer.request_id] = answer

    def ended(self, answer: PendingAnswer, error: BaseException | None) -> None:
        """The application stopped reading a statement's answer: at its end, at its failure, or before either, as a
        result closed early does.

        A failure is kept when it reached the session, an error the server answered or the connection's end under it,
        before its answer or while its rows arrived, a SessionTerminated notice that failed it included; an answer
        read to an end that is no failure, or one the connection's end kept from being written, decides nothing.
        """
        if _cleanup_failed(error):
            self.cleanup_failed = True
        if answer.request_id not in self.started:
            return
        if answer.unsent or (error is None and answer.done and sent_failure(answer) is None):
            self._succeeded(answer)
            self.started.pop(answer.request_id, None)
        elif isinstance(error, MnemicError) and reached_the_session(error):
            self._seen.setdefault(answer.request_id, error)

    def settle(self) -> None:
        """Find the failure that decides, once the answer of every statement in `started` reached its terminal event:
        the first in sending order that failed, whenever its failure arrived and whether or not anyone read it."""
        for answer in list(self.started.values()):
            error = self._seen.get(answer.request_id)
            if error is None:
                error = sent_failure(answer)
            if error is None:
                self._succeeded(answer)
                continue
            if _cleanup_failed(error):
                self.cleanup_failed = True
            if self.inside is None:
                self.inside = error
                self.cancelled = answer.reason is not None and not answer.collected
                self.commit_unknown = isinstance(error, (ConnectionLostError, ProtocolError)) and is_commit(answer)
                self._failed_in = answer.request_id

    def _final(self, error: BaseException) -> bool:
        """Whether nothing may run the attempt that ended with `error` again: its `ROLLBACK` failed, or it met
        `ROLLBACK_CLEANUP_FAILED`."""
        return self.rollback_error is not None or self.cleanup_failed or _cleanup_failed(error)

    def follows(self, policy: RetryPolicy, error: BaseException, *, ended: bool, commit_unknown: bool) -> Rerun:
        """What follows the attempt that ended with `error` under `policy`, its attempts left aside, on a connection
        that has `ended` or not, as its deciding failure says.

        An error of a class the policy retries runs it again, on the same connection, or on another once the connection
        ended; the connection's end before the `COMMIT` was written runs it again on another, since a session that ends
        rolls its transaction back; any other failure runs nothing again, also when the connection ended after it. The
        failure of a statement its caller had cancelled is one, whatever answered it, and also when nothing did and the
        client closed the connection. Nothing runs it again once the function ended the transaction itself
        (`ended_by_work`), once its `COMMIT` was written and the connection ended before its answer (`commit_unknown`),
        since that `COMMIT` may have committed, once its `ROLLBACK` was answered with an error, or once it met
        `ROLLBACK_CLEANUP_FAILED`.
        """
        if self.ended_by_work or commit_unknown or self.commit_unknown or self.cancelled or self._final(error):
            return Rerun.NOTHING
        deciding = self.inside or error
        if policy.retries(deciding):
            return Rerun.NEW_CONNECTION if ended else Rerun.SAME_CONNECTION
        if ended and reports_the_end(deciding):
            return Rerun.NEW_CONNECTION
        return Rerun.NOTHING

    def report(self, error: Exception) -> Exception:
        """What the attempt raises: its failure, or, when its `ROLLBACK` was refused too, a `RollbackFailedError` of
        both, which answers as the attempt's failure; a `COMMIT` that raised one already holds the rollback's."""
        rollback = self.rollback_error
        if rollback is None or not isinstance(rollback, Exception):
            return error
        if isinstance(error, RollbackFailedError) and error.rollback is rollback:
            return error
        return RollbackFailedError(error, rollback)


BatchStatement: TypeAlias = "Statement | tuple[str, Mapping[str, object] | None]"
"""A statement of a batch: text, a t-string, or text with its named parameters."""


def compile_batch(statements: Sequence[BatchStatement]) -> list[tuple[str, Mapping[str, object] | None]]:
    """Each statement's text and parameters, refusing one the client could not send before anything is sent."""
    if isinstance(statements, (str, bytes)):
        raise TypeError("A batch is a sequence of statements, not one statement.")
    compiled: list[tuple[str, Mapping[str, object] | None]] = []
    for index, statement in enumerate(statements):
        if isinstance(statement, tuple):
            text, parameters = statement
            mql, bound = compile_statement(text, parameters)
        else:
            mql, bound = compile_statement(statement, None)
        try:
            body = encode_execute_mql(1, mql, bound)
        except (TypeError, ValueError) as error:
            raise type(error)(f"Statement {index} of the batch: {error}") from error
        if len(body) + 1 > MAX_FRAME_LENGTH:
            raise ValueError(f"Statement {index} of the batch does not fit a frame.")
        compiled.append((mql, bound))
    return compiled


def may_commit_itself(texts: Iterable[str]) -> bool:
    """Whether a statement of a batch may commit something by itself: a `COMMIT` or a `ROLLBACK` of the batch's own, or
    one that commits beside the open transaction, such as `GRANT`. No list of those stays complete, so every statement
    counts whose first word is none of the few known to be safe. What it committed outlives the session, so such a
    batch is never sent a second time."""
    return any(first_word(text) not in COMMITS_NOTHING_ITSELF for text in texts)


class BatchRun:
    """How far a batch came, without I/O: which statements go out next, whether it needs the client's `COMMIT` at its
    end, and what it raises when it stops.

    A statement that changes which transaction or migration the session holds, a boundary, goes out alone, once every
    one before it succeeded, and nothing behind it before it succeeded too. While the session holds no transaction the
    batch began, every statement does, since each commits by itself, or with a transaction another caller of the
    connection began meanwhile. So nothing runs behind a failure, not even behind a failed read, which leaves its
    transaction to be committed. A batch without a boundary goes out in one piece.
    """

    __slots__ = (
        "_alone",
        "_boundaries",
        "_count",
        "answers",
        "begun",
        "commits_itself",
        "held",
        "opened",
        "outcomes",
        "over",
        "saved",
    )

    def __init__(self, texts: Sequence[str]) -> None:
        self.commits_itself = may_commit_itself(texts)
        words = [first_word(text) for text in texts] if self.commits_itself else []
        self._boundaries = {index: word for index, word in enumerate(words) if word in BOUNDARIES}
        self._count = len(texts)
        self._alone = False
        """Whether the statement sent last was sent outside a transaction, joined transaction and migration of the
        batch."""
        self.answers: list[PendingAnswer] = []
        """The answers of the statements sent, and behind all of them the last `COMMIT`'s."""
        self.outcomes: list[Outcome] = []
        """How the statements ended that succeeded, all of them in front of every other."""
        self.over = False
        """Whether the last boundary that succeeded ended a transaction or a migration, and by the answer to it the
        session held neither. What a statement behind it reports is another caller's, whose transaction it ran in, and
        no `COMMIT` of the client's may end that."""
        self.saved = False
        """Whether something of the batch is saved for certain: a `COMMIT` among its statements succeeded, or a
        statement outside a transaction."""
        self.begun: uuid.UUID | None = None
        """The transaction of the batch's own `BEGIN TRANSACTION`."""
        self.opened = SessionState.NONE
        """What the session held by the answer to that `BEGIN TRANSACTION`."""
        self.held: uuid.UUID | None = None
        """The transaction the last `COMMIT` is sent into, when an answer named one."""

    @property
    def parted(self) -> bool:
        """Whether the batch holds a boundary."""
        return bool(self._boundaries)

    @property
    def boundary(self) -> PendingAnswer | None:
        """The answer of the boundary sent last."""
        return next((self.answers[index] for index in reversed(self._boundaries) if index < len(self.answers)), None)

    @property
    def state(self) -> SessionState:
        """What the session held by the last answer to a statement of the batch itself. The answer the session read last
        may be another caller's, who began a transaction behind a `COMMIT` of the batch."""
        for answer in reversed(self.answers):
            if isinstance(terminal := answer.terminal, (MqlOk, ResultEnd, ErrorFrame)):
                return terminal.session_state
        return self.opened

    def may_open(self, boundary: PendingAnswer | None) -> bool:
        """Whether the batch, given up now, may leave open what its unanswered `boundary` begins or was to end. A
        `BEGIN` the server surely refuses begins nothing, and `owns` tells whose is what stands in its way."""
        return boundary is not None and not boundary.done and not boundary.refused

    def owns(self, held: uuid.UUID | None) -> bool:
        """Whether what the session holds by the last answer, the transaction `held` or else a migration, is the batch's
        own to roll back, by the answers to its own statements. Behind a `COMMIT` of the batch another caller of the
        connection may have begun one."""
        if not self.state & HOLDS:
            return False
        for index in reversed(self._boundaries):
            if index < len(self.answers) and isinstance(answer := self.answers[index].terminal, MqlOk):
                return self._boundaries[index] not in ENDS and held in (None, answer.tx_id)
        return held in (None, self.begun)

    def next(self, state: SessionState) -> range:
        """The statements that go out now, by their positions, on a session that held `state` by the batch's last
        answer; empty once each was sent."""
        start = len(self.answers)
        if not self._boundaries or start == self._count:
            return range(start, self._count)
        if self.over:
            state = SessionState.NONE
        self._alone = not state & HOLDS
        end = start + 1
        if holds_transaction(state) and start not in self._boundaries:
            while end < self._count and end not in self._boundaries:
                end += 1
        return range(start, end)

    def succeeded(self, outcome: Outcome) -> None:
        """The next statement succeeded."""
        boundary = self._boundaries.get(len(self.outcomes))
        self.outcomes.append(outcome)
        if boundary is not None:
            self.over = boundary in ENDS and not outcome.session_state & HOLDS
        if boundary == COMMIT or (boundary is None and self._alone):
            self.saved = True

    def nothing_saved(self) -> str:
        """What the error of a batch says of what it saved before its own `COMMIT`."""
        itself = may_commit_itself(answer.mql or "" for answer in self.answers)
        return "nothing was committed" + (" but what its statements commit by themselves" if itself else "")

    def failure(self, error: MnemicError) -> MnemicError:
        """What the batch raises that stopped with `error` at its first statement without a success, or, once all of
        them succeeded, at the client's last `COMMIT`, its cause set. Every request sent is settled by then.

        A `COMMIT` written and never answered, wherever it stands, is in doubt: the failure is the connection's, or the
        unknown outcome of the transaction the last one was sent into. One among the statements names none, since a
        server that says it committed would be taken to speak of the statements behind it too. Once something of the
        batch is saved, any other failure is a `BatchError`, which holds the answers and which nothing retries. Before
        that, the failure of the last `COMMIT` is raised as it is, and so is the cancellation of a batch its caller
        stopped and the refusal of a lease given back.
        """
        index = len(self.outcomes)
        last = index == self._count
        answer = self.answers[index] if index < len(self.answers) else None
        if last and isinstance(error, ServerError):
            error = commit_failure(error, self.held)
            if isinstance(error, TransactionOutcomeUnknownError):
                return error
        if answer is not None and never_answered(answer) and is_commit(answer):
            return _batch_in_doubt(error)
        if not self.saved:
            if last or (answer is None and (index == 0 or not reports_the_end(error))):
                return error
            if answer is not None and answer.reason is not None and isinstance(error, CancellationError):
                return error
        failure = BatchError(self._says(index, answer, error), index=index, outcomes=tuple(self.outcomes), error=error)
        failure.__cause__ = error
        return failure

    def _says(self, index: int, answer: PendingAnswer | None, error: MnemicError) -> str:
        if self.saved:
            known = ", after statements before it had been committed"
        elif any(not holds_transaction(outcome.session_state) for outcome in self.outcomes):
            known = ", after a statement before it had ended the transaction"
        else:
            known = f", so {self.nothing_saved()}"
        if self._alone and answer is not None and never_answered(answer):
            known += ", and it ran outside its transaction, so it may have been saved though its answer was lost"
        what = f"Statement {index}" if index < self._count else "The COMMIT behind the statements"
        return f"{what} of the batch failed{known}: {error}"


def batch_texts(statements: Sequence[BatchStatement]) -> list[str]:
    """The text of each statement of a batch the client refused or could not send, for its telemetry: a statement's
    text as written, or the text a t-string compiles to."""
    if isinstance(statements, (str, bytes)):
        return []
    texts: list[str] = []
    for statement in statements:
        text = statement[0] if isinstance(statement, tuple) else statement_text(statement)
        texts.append(text if isinstance(text, str) else "")
    return texts
