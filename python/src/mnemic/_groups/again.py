# SPDX-License-Identifier: Apache-2.0
"""The attempts of one call on the servers of a group, and the question what became of a transaction whose `COMMIT` was
never answered, without I/O: both pools ask here what follows."""

from __future__ import annotations

import math
import time
import uuid
from collections.abc import Sequence
from dataclasses import dataclass
from typing import Final

from mnemic._client import PendingAnswer
from mnemic._groups.repeats import Attempt, End, Next, Work, keeps_server, what_follows
from mnemic._groups.servers import Ask, GroupCall, GroupServer
from mnemic._transaction import Rerun
from mnemic.errors import (
    COMMIT_OUTCOME_UNKNOWN,
    BatchError,
    ConflictError,
    ConnectionClosedError,
    ErrorClass,
    ResourcePressureError,
    ServerError,
    SessionEndedError,
    SessionTerminatedError,
    TransactionOutcomeUnknownError,
    TransportError,
    outcome_unknown,
    server_error,
)
from mnemic.protocol.events import RequestFailed
from mnemic.protocol.frames import ErrorFrame

__all__ = [
    "Began",
    "Ending",
    "Question",
    "Repeats",
    "TransactionOutcome",
    "attempt_of",
    "in_doubt",
    "outcome_of",
    "settled_failure",
]

_ENDED_SESSION: Final = (SessionTerminatedError, SessionEndedError)
_ENDED: Final = (ConnectionClosedError, TransportError, *_ENDED_SESSION)
_REFUSED_USER: Final = frozenset({"AUTHENTICATION_FAILED", "INSUFFICIENT_PRIVILEGE"})
MOST_AGE_MS: Final = 24 * 3_600_000
"""The age past which no server is asked what became of a transaction."""


class Repeats:
    """One call of the application: which servers its attempts failed on, and what the next one shares with them."""

    __slots__ = (
        "ask",
        "asked_writable",
        "attempt",
        "call",
        "failed_on",
        "failure",
        "leases",
        "most",
        "refused_user",
        "server",
        "tries",
        "until",
        "written",
    )

    def __init__(self, ask: Ask, most: int, until: float | None = None) -> None:
        self.ask = ask
        self.most = most
        """The attempts there are at most."""
        self.until = until
        """When the caller's own time is over, on the monotonic clock in seconds."""
        self.attempt = 1
        """The attempt that runs, those of which nothing was written left out."""
        self.tries = 1
        """The attempt that runs, all counted."""
        self.failed_on: set[GroupServer] = set()
        self.call: GroupCall | None = None
        """The question for a server whose time the next attempt shares, after one of which nothing was written."""
        self.server: GroupServer | None = None
        """The server the attempt runs on."""
        self.refused_user: BaseException | None = None
        self.asked_writable = False
        """Whether the server that takes writes was asked after another refused the user, whose answer is final."""
        self.failure: BaseException | None = None
        """What the last attempt failed with."""
        self.written = False
        """Whether anything of any attempt was written."""
        self.leases = False
        """Whether the application asked for the connection itself."""

    def again(self, attempt: Attempt, error: BaseException) -> bool:
        """Whether the work is sent once more after `attempt`, which ended with `error`."""
        follows = what_follows(attempt)
        self.written = self.written or attempt.end is not End.NOT_WRITTEN
        if self.asked_writable or follows not in (Next.AGAIN, Next.UNCOUNTED, Next.ON_WRITABLE):
            return False
        if follows is not Next.UNCOUNTED:
            if self.attempt >= self.most:
                return False
            self.attempt += 1
            self.call = None
        self._goes_on(error)
        if follows is Next.ON_WRITABLE:
            self.refused_user = error
            self.asked_writable = True
        if self.server is not None and not keeps_server(attempt):
            self.failed_on.add(self.server)
        return True

    def _goes_on(self, error: BaseException) -> None:
        self.tries += 1
        self.failure = error

    def runs_again(self, ending: Ending, error: BaseException) -> bool:
        """Whether a transaction function runs once more after the attempt with this `ending`."""
        if ending.unwritten:
            self._goes_on(error)
        elif not (ending.runs_again or ending.in_doubt) or self.attempt >= self.most:
            return False
        else:
            self.attempt += 1
            self.call = None
            self.written = True
            self._goes_on(error)
        deciding = ending.inside or error
        if self.server is not None and not isinstance(deciding, (ConflictError, ResourcePressureError)):
            self.failed_on.add(self.server)
        return True


def attempt_of(
    work: Work, answer: PendingAnswer | None, error: BaseException, *, rows: bool = False, only_reads: bool = False
) -> Attempt | None:
    """How an attempt ended whose last request, a `ROLLBACK` left out, has the `answer`, `None` when none was made; on a
    server that `only_reads` or not. `None` for what nothing follows: a failure of the client's own, and a call its
    caller stopped."""
    if isinstance(error, BatchError):
        error = error.error
    if answer is None or answer.unsent:
        return Attempt(work, End.NOT_WRITTEN, rows=rows) if isinstance(error, _ENDED) else None
    terminal = answer.terminal
    commits = answer.commits is not None
    # Before its COMMIT, a batch or a transaction committed nothing whatever became of the statement.
    open_transaction = answer.own and not commits
    if answer.reason is not None:
        return None
    if isinstance(terminal, RequestFailed):
        never_ran = isinstance(terminal.error, _ENDED_SESSION) or (work is Work.STATEMENT and open_transaction)
        end = End.NOT_RUN if never_ran else End.LOST
        return Attempt(work, end, rows=rows, commit_written=commits)
    if isinstance(terminal, ErrorFrame):
        outcome = 0 if terminal.outcome is None and open_transaction else terminal.outcome
        refused = only_reads and work is Work.DECLARED_READ and terminal.code in _REFUSED_USER
        return Attempt(work, End.ANSWERED, terminal.error_class, outcome, refused, rows, commits)
    if work is Work.STATEMENT and open_transaction and isinstance(error, _ENDED):
        # The connection ended between two requests of a batch.
        return Attempt(work, End.NOT_RUN, rows=rows)
    return None


class Ending:
    """How one attempt of a transaction function ended, for a pool that follows a server group."""

    __slots__ = ("answer", "began", "in_doubt", "inside", "result", "runs_again", "tx_id", "unwritten")

    def __init__(self) -> None:
        self.began = Began()
        self.tx_id: uuid.UUID | None = None
        self.result: object = None
        """What its work returned."""
        self.answer: PendingAnswer | None = None
        """The answer of the last statement it sent, a `ROLLBACK` left out."""
        self.inside: BaseException | None = None
        """The failure of a statement of its work that decides, when one does."""
        self.runs_again = False
        """Whether its failure is one the work runs again after."""
        self.in_doubt = False
        """Whether nobody said what became of its `COMMIT`."""
        self.unwritten = False
        """Whether its connection had ended before its `BEGIN` was written."""

    def of(
        self,
        rerun: Rerun,
        answer: PendingAnswer | None,
        error: BaseException,
        inside: BaseException | None,
        *,
        raised: bool = False,
    ) -> None:
        """The attempt failed with `error`, and `rerun` is what follows by the rules of a single server. An error its
        work `raised` though no statement of it failed came from elsewhere, such as another pool, and runs nothing
        again, unless the attempt's own connection ended."""
        self.answer, self.inside = answer, inside
        elsewhere = raised and inside is None and not (rerun is Rerun.NEW_CONNECTION and isinstance(error, _ENDED))
        self.runs_again = rerun is not Rerun.NOTHING and not elsewhere
        self.unwritten = self.tx_id is None and (answer is None or answer.unsent) and isinstance(error, _ENDED)
        if answer is not None and answer.commits is not None and not answer.unsent:
            terminal = answer.terminal
            if isinstance(terminal, ErrorFrame):
                self.in_doubt = terminal.outcome != 0
            elif isinstance(terminal, RequestFailed):
                self.in_doubt = not isinstance(terminal.error, _ENDED_SESSION)

    def stopped(self, answer: PendingAnswer | None, error: BaseException) -> None:
        """The attempt was stopped, by an interrupt or the cancellation of its task."""
        self.answer = answer
        self.runs_again = False
        self.in_doubt = answer is not None and answer.commits is not None and not answer.unsent


class Began:
    """The moment before a transaction's `BEGIN` was sent, by two clocks: the one the timers use may stand still while
    the machine sleeps, and the wall clock may be set back."""

    __slots__ = ("_monotonic", "_wall")

    def __init__(self) -> None:
        self._monotonic = time.monotonic()
        self._wall = time.time()

    def age_ms(self) -> int:
        """The milliseconds since, by the clock that says more, rounded up."""
        seconds = max(time.monotonic() - self._monotonic, time.time() - self._wall)
        return max(math.ceil(seconds * 1000), 1)


class Question:
    """What became of a transaction, whose age goes on while the question waits for a server."""

    def __init__(self, tx_id: uuid.UUID, began: Began, *, given_ms: int | None = 0, settles: bool = False) -> None:
        self.tx_id = tx_id
        self._began = began
        self._given_ms = given_ms
        """The age the application gave at `began`, `None` when it gave none."""
        self._settles = settles

    def text(self, wait_ms: float) -> str | None:
        """The statement that asks now, and waits up to `wait_ms` for a transaction that still runs. `None` when the
        client settles a transaction that began too long ago to ask: a server may have forgotten it, and would say
        that it did not commit. An application is asked for in that case without an age, which makes it `unknown`."""
        age_ms = None if self._given_ms is None else self._given_ms + self._began.age_ms()
        if age_ms is not None and age_ms > MOST_AGE_MS:
            if self._settles:
                return None
            age_ms = None
        wait = f"WAIT '{max(min(math.floor(wait_ms), 5000), 1)}ms'"
        options = wait if age_ms is None else f"AGE '{age_ms}ms', {wait}"
        return f"SHOW TRANSACTION OUTCOME '{self.tx_id}' OPTION({options})"


@dataclass(frozen=True, slots=True)
class TransactionOutcome:
    """What a server says became of a transaction."""

    outcome: str
    """`committed`, `not-committed`, `running` or `unknown`; a later server may say another word, which is none of
    them."""
    position: str | None = None
    """The position of what it wrote, as text to read after, when it committed and the server knows it."""
    reason: str | None = None
    """Why the outcome is unknown, when the server says."""


def outcome_of(rows: Sequence[Sequence[object]]) -> tuple[str, int | None, str | None]:
    """The word, the position and the reason of the answer to the question."""
    if not rows:
        return "unknown", None, None
    word, position, reason = (*rows[0], None, None, None)[:3]
    return (
        str(word),
        position if isinstance(position, int) else None,
        None if reason is None else str(reason),
    )


def settled_failure(error: BaseException) -> BaseException:
    """What a transaction whose `COMMIT` was in doubt failed with, once it is known that it did not commit."""
    if not isinstance(error, TransactionOutcomeUnknownError):
        return error
    if not error.answered and error.__cause__ is not None:
        return error.__cause__
    return server_error(error.message, error.error_class, error.code, error.session_state)


def in_doubt(tx_id: uuid.UUID, why: str, cause: BaseException | None) -> TransactionOutcomeUnknownError:
    """The failure of a transaction function nobody can tell the outcome of."""
    answered = isinstance(cause, ServerError) and cause.answered
    kind = cause.error_class if isinstance(cause, ServerError) else ErrorClass.CANCELLATION
    code = cause.code if isinstance(cause, TransactionOutcomeUnknownError) else COMMIT_OUTCOME_UNKNOWN
    error = outcome_unknown(f"The transaction may have committed: {why}.", kind, code, tx_id, answered=answered)
    error.__cause__ = cause
    return error
