# SPDX-License-Identifier: Apache-2.0
"""What follows an attempt that ended without its result, for a pool that follows a server group: nothing is sent a
second time unless it is known not to have happened, or to have only read."""

from __future__ import annotations

import enum
from dataclasses import dataclass

from mnemic.errors import ErrorClass

__all__ = ["AfterAsking", "Attempt", "End", "Next", "Work", "after_asking", "what_follows"]


class Work(enum.Enum):
    """What an attempt ran."""

    STATEMENT = "statement"
    """A statement that is no declared read, or a batch, which is one transaction and one request, unless it is a
    `BATCH`."""
    BATCH = "batch"
    """A batch whose statements may commit by themselves. The end of the session takes back a transaction, and nothing
    they have committed."""
    DECLARED_READ = "declaredRead"
    TRANSACTION = "transaction"
    """A transaction function."""
    PINNED = "pinned"
    """What runs on a lease, in a transaction begun by hand or on a single connection."""


class End(enum.Enum):
    """How an attempt ended."""

    NOT_WRITTEN = "notWritten"
    """Nothing of it was written."""
    NOT_RUN = "notRun"
    """A notice that ended the session failed it, so the server never ran it."""
    ANSWERED = "answered"
    """The server answered with an error."""
    LOST = "lost"
    """The answer was lost after the request was written."""


class Next(enum.Enum):
    """What follows."""

    AGAIN = "again"
    """Again after a pause, as one of a number of attempts: it met a conflict or a lack of resources, which say nothing
    about the server."""
    CHANGED = "changed"
    """Again for as long as a change of the servers may take: its server changed or went away."""
    UNCOUNTED = "uncounted"
    """Again within the time to choose a server: nothing of it was written."""
    ON_WRITABLE = "onWritable"
    """Once on the server that takes writes, whose answer is final."""
    SETTLE = "settle"
    """Ask what became of the transaction."""
    UNKNOWN = "unknown"
    """Fail with an unknown outcome."""
    FAIL = "fail"
    """Fail with the error that ended the attempt."""


class AfterAsking(enum.Enum):
    """What follows the question what became of a transaction."""

    RETURN = "return"
    CHANGED = "changed"
    """Run the work again, as after a change of the servers."""
    ASK = "ask"
    """Ask once more, after a pause."""
    UNKNOWN = "unknown"


@dataclass(frozen=True, slots=True)
class Attempt:
    """How an attempt ended without its result."""

    work: Work
    end: End
    error_class: ErrorClass | None = None
    """The class of the error that answered it, or `None` for a class this client does not know."""
    outcome: int | None = None
    """What the error says of the commit: 1 in doubt, 0 nothing committed, `None` when it does not say."""
    refused_user: bool = False
    """Whether a server that only reads refused the user of a declared read."""
    rows: bool = False
    """Whether the application was handed a row."""
    commit_written: bool = False
    """Whether the `COMMIT` of a transaction was written."""


_SAYS_NOTHING_OF_THE_SERVER = frozenset({ErrorClass.CONFLICT, ErrorClass.RESOURCE_PRESSURE})


def what_follows(attempt: Attempt) -> Next:
    """The table of the server group page, each combination of work and end in one place."""
    if attempt.work is Work.PINNED:
        return Next.FAIL
    if attempt.work is Work.BATCH:
        return Next.UNCOUNTED if attempt.end is End.NOT_WRITTEN else Next.FAIL
    if attempt.work is Work.TRANSACTION:
        return _after_transaction(attempt)
    match attempt.end:
        case End.NOT_WRITTEN:
            return Next.FAIL if attempt.rows else Next.UNCOUNTED
        case End.NOT_RUN:
            return Next.FAIL if attempt.rows else Next.CHANGED
        case End.LOST if attempt.work is Work.STATEMENT:
            return Next.UNKNOWN
        case End.LOST:
            return Next.FAIL if attempt.rows else Next.CHANGED
        case End.ANSWERED:
            pass
    if attempt.work is Work.STATEMENT:
        if attempt.outcome == 1:
            return Next.UNKNOWN
        nothing_happened = attempt.outcome == 0 and attempt.error_class is ErrorClass.TRANSIENT
        return Next.CHANGED if nothing_happened and not attempt.rows else Next.FAIL
    if attempt.rows:
        return Next.FAIL
    if attempt.refused_user:
        return Next.ON_WRITABLE
    return Next.CHANGED if attempt.outcome != 1 and attempt.error_class is ErrorClass.TRANSIENT else Next.FAIL


def _after_transaction(attempt: Attempt) -> Next:
    if attempt.end is End.NOT_WRITTEN:
        return Next.UNCOUNTED
    if attempt.end is End.NOT_RUN:
        return Next.CHANGED
    if attempt.end is End.LOST:
        return Next.SETTLE if attempt.commit_written else Next.CHANGED
    if attempt.outcome == 1 or (attempt.outcome is None and attempt.commit_written):
        return Next.SETTLE
    if attempt.error_class in _SAYS_NOTHING_OF_THE_SERVER:
        return Next.AGAIN
    return Next.CHANGED if attempt.error_class is ErrorClass.TRANSIENT else Next.FAIL


def after_asking(answer: str | None = None, *, refused: ErrorClass | None = None, lost: bool = False) -> AfterAsking:
    """What follows the question what became of a transaction: after its `answer`, after an error of the class
    `refused`, after a `lost` answer, and, with none of them, when the server does not answer such questions or the time
    is over."""
    if lost or refused is ErrorClass.TRANSIENT:
        return AfterAsking.ASK
    match answer:
        case "committed":
            return AfterAsking.RETURN
        case "not-committed":
            return AfterAsking.CHANGED
        case "running":
            return AfterAsking.ASK
        case _:
            return AfterAsking.UNKNOWN
