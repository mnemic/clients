# SPDX-License-Identifier: Apache-2.0
"""What the synchronous and asynchronous connections share above the protocol core, still without I/O.

`Session` routes the core's events to the request each belongs to, and the pushes of each subscription made through
a transport's `subscribe` to its `Feed`; each transport waits on a request or a feed in its own way, a thread on a
condition or a task on a future, and does its own reads and writes.
"""

from __future__ import annotations

import enum
import struct
import threading
import uuid
from collections import deque
from collections.abc import Callable, Iterable, Mapping
from dataclasses import dataclass, replace
from typing import Any, Final, NoReturn, Protocol, TypeVar

from mnemic._fork import INHERITED
from mnemic._groups.position import Position
from mnemic._lexer import leading_word
from mnemic._options import DEFAULT_CANCEL_ROW_BYTES, DEFAULT_MAX_UNREAD_NOTIFICATIONS
from mnemic._secret import Secret
from mnemic.errors import (
    COMMIT_OUTCOME_UNKNOWN,
    CancellationError,
    ConnectionClosedError,
    ConnectionLostError,
    ErrorClass,
    InterfaceError,
    MnemicError,
    RequestTimeoutError,
    ServerError,
    SessionEndedError,
    SessionTerminatedError,
    answers_cancellation,
    outcome_unknown,
)
from mnemic.protocol.connect import FEATURES_READ, Features, SessionParameter
from mnemic.protocol.connection import ClientProtocol, ConnectionState
from mnemic.protocol.events import (
    Answer,
    ConnectionClosed,
    ConnectRepeated,
    Event,
    RequestFailed,
    RouteClosed,
    RowReceived,
    SchemaReceived,
)
from mnemic.protocol.frames import (
    ChangeNotification,
    ConnectOk,
    DeclaredRead,
    ErrorFrame,
    MqlOk,
    PluginNotification,
    Pong,
    RequestOptions,
    ResetOk,
    ResultEnd,
    ResultKind,
    SessionEnded,
    SessionTerminated,
    StatementAnnotations,
    SubscriptionEnded,
    SubscriptionKind,
)
from mnemic.protocol.group import ServerGroup
from mnemic.protocol.rows import Row
from mnemic.protocol.schema import ResultSchema
from mnemic.types import SessionState

__all__ = [
    "CancelHandle",
    "CancelReason",
    "Feed",
    "Notification",
    "Observer",
    "Outcome",
    "OutcomeKind",
    "PendingAnswer",
    "Session",
]

Notification = ChangeNotification | PluginNotification
"""What a subscription delivers: a change or dependency notification, or a plugin's event."""


_PING: Final = struct.Struct(">Q")

HOLDS: Final = SessionState.TRANSACTION | SessionState.JOINED_TRANSACTION | SessionState.MIGRATION
"""What a session holds that refuses, and ends with, a statement that names a transaction."""

TERMINAL: Final = (ConnectOk, ResetOk, ResultEnd, MqlOk, ErrorFrame, RequestFailed)


class OutcomeKind(enum.Enum):
    """What `execute` read as a statement's answer."""

    AFFECTED = "affected"
    """An MqlOk with the number of documents the statement changed, zero included."""
    DONE = "done"
    """An MqlOk with no count."""
    ROWS = "rows"
    """Rows, which `execute` read and discarded: use `query` to read them."""


@dataclass(frozen=True, slots=True)
class Outcome:
    """The answer to a statement `execute` ran."""

    kind: OutcomeKind
    affected_count: int | None
    """The documents the statement changed, for `AFFECTED`; `None` otherwise."""
    message: str
    """The server's message, for people; never parse it."""
    session_state: SessionState
    """What the session holds now that the statement settled."""
    tx_id: uuid.UUID | None = None
    """The transaction `BEGIN TRANSACTION` began or `JOIN TRANSACTION` joined."""
    subscription_id: str | None = None
    """The subscription `SUBSCRIBE` created."""
    row_count: int | None = None
    """The rows of a `ROWS` answer."""
    total_count: int | None = None
    """The total count of a `ROWS` answer that asked for one."""
    statement_outcome: bool = False
    """For `ROWS`: the rows were a completed statement's outcome, such as a write's `RETURNING`, not a query's."""
    subscription_kind: SubscriptionKind | None = None
    """The kind of the subscription `SUBSCRIBE` created: what its identifier's pushes carry."""
    position: str | None = None
    """What the server's data has reached, as text to give another process that reads after it, when a server of a
    group said so."""

    @classmethod
    def of_mql_ok(cls, ok: MqlOk) -> Outcome:
        if ok.result_kind is ResultKind.AFFECTED_COUNT:
            return cls(
                OutcomeKind.AFFECTED,
                ok.affected_count,
                ok.message,
                ok.session_state,
                ok.tx_id,
                ok.subscription_id,
                subscription_kind=ok.subscription_kind,
            )
        return cls(
            OutcomeKind.DONE,
            None,
            ok.message,
            ok.session_state,
            ok.tx_id,
            ok.subscription_id,
            subscription_kind=ok.subscription_kind,
        )

    @classmethod
    def of_rows(cls, end: ResultEnd, row_count: int) -> Outcome:
        return cls(
            OutcomeKind.ROWS,
            None,
            "",
            end.session_state,
            row_count=row_count,
            total_count=None if end.total_count < 0 else end.total_count,
            statement_outcome=end.statement_outcome,
        )


@dataclass(frozen=True, slots=True)
class StatementAnswer:
    """The answer to a statement, as `on_statement_answered` receives it."""

    mql: str
    """The statement's text."""
    succeeded: bool
    """Whether the server answered with rows or an acknowledgement, not with an error."""
    annotations: Mapping[str, str | int | bool]
    """The values the server's plugins set on the answer, by name, a plugin's namespace, a dot and a name; empty, never
    missing, when the answer carried none."""


class CancelReason(enum.Enum):
    """Why a request was cancelled, which decides what its cancellation is reported as."""

    TIMEOUT = "timeout"
    """Its timeout passed: a cancellation is a `RequestTimeoutError`."""
    REQUESTED = "requested"
    """A cancel handle or the rows' `cancel()`: a cancellation is a `CancellationError`."""
    ABANDONED = "abandoned"
    """Nothing reads it any more: a closed or collected result, or a cancelled asyncio task."""


class PendingAnswer:
    """The answer to one request as it arrives: its events in order, until the terminal one."""

    __slots__ = (
        "abandoned",
        "annotations",
        "collected",
        "commits",
        "deadline",
        "done",
        "events",
        "held",
        "inside",
        "meets_others",
        "mql",
        "only_reads",
        "operation",
        "outlasts",
        "own",
        "reason",
        "refused",
        "request_id",
        "sent_at",
        "settled_later",
        "settler",
        "terminal",
        "timer",
        "unsent",
        "waiter",
    )

    def __init__(self, request_id: int) -> None:
        self.request_id = request_id
        self.mql: str | None = None
        """The statement's text, of an ExecuteMql."""
        self.events: deque[Answer | Pong] = deque()
        self.held = 0
        """Bytes of rows queued unread since the request was cancelled, which its connection bounds."""
        self.done = False
        self.terminal: Answer | None = None
        """The terminal event once it arrived, kept also when the answer is abandoned and its events dropped."""
        self.abandoned = False
        self.collected = False
        """Whether the result was collected unread, whose request the client cancels, not its caller."""
        self.waiter: object = None
        """Whatever the transport parks a waiting caller on."""
        self.settler: object = None
        """Whatever the transport parks a caller waiting for the terminal event on, leaving every event to the
        answer's reader: a retried transaction settling the statements its function sent."""
        self.deadline: float | None = None
        """When the request's timeout passes, on the transport's clock."""
        self.reason: CancelReason | None = None
        """Why the request was cancelled; `None` while it was not."""
        self.timer: object = None
        """The transport's cancellation-grace timer, armed once the request is cancelled."""
        self.operation: object = None
        """The request's OpenTelemetry operation, when it is instrumented."""
        self.unsent = False
        """Whether the connection's end failed the request before the transport took it to write: it never ran."""
        self.commits: uuid.UUID | None = None
        """The transaction whose commit is of unknown outcome when the request is written and never answered, on a
        connection that reports it: the one the request named, or a `COMMIT`'s; `None` for any other request."""

        self.annotations: Mapping[str, str | int | bool] = {}
        """The values the server's plugins set on the answer."""
        self.sent_at = 0.0
        """When the statement was handed over to be sent, in milliseconds of the transport's clock."""
        self.own = False
        """Whether it is a transaction's or a batch's own statement, its `BEGIN TRANSACTION` and `COMMIT` among them:
        one the client sent for it, or one that found the session inside a transaction."""
        self.inside = False
        """Whether the session held a transaction, a joined one or a migration when it was sent, with no answer pending
        that could tell otherwise."""
        self.meets_others = False
        """Whether, a `BEGIN` or a `JOIN`, it may have met a transaction or a migration of another caller: an answer was
        pending as it was sent, and not only such as nobody waits for and leave the session holding nothing."""
        self.refused = False
        """Whether, a `BEGIN` or a `JOIN`, the server surely refuses it: the session held a transaction, a joined one or
        a migration when it was sent, and nothing pending could end that."""
        self.outlasts = False
        """Whether it was sent inside a transaction and may save something although that is never committed."""
        self.only_reads = False
        """Whether it was sent as a declared read."""
        self.settled_later = False
        """Whether a pool asks what became of its commit when the answer does not say."""

    def take(self) -> Answer | Pong:
        """The answer's next event, which the caller reads, releasing what a row of it held."""
        event = self.events.popleft()
        if isinstance(event, RowReceived) and self.held:
            self.held = max(self.held - event.size, 0)
        return event


class Feed:
    """The notifications of one subscription as they arrive, in order, until it ends.

    `end` says why it ended: `None` when the application ended it, by its `UNSUBSCRIBE`, a reset or a rebinding
    Connect of the session, or closing the connection, which also drops the notifications still unread; the server's
    `User / COLLECTION_NOT_FOUND` after a SubscriptionEnded, and the connection's failure after it faulted, ended or
    was terminated, both delivered after the notifications that arrived before them (the conventions page's
    subscriptions).
    """

    __slots__ = ("closing", "end", "ended", "events", "id", "kind", "waiter")

    def __init__(self, subscription_id: str, kind: SubscriptionKind) -> None:
        self.id = subscription_id
        self.kind = kind
        self.events: deque[Notification] = deque()
        self.ended = False
        self.end: MnemicError | None = None
        self.closing = False
        """An `UNSUBSCRIBE` is on its way: what arrives before its answer is dropped."""
        self.waiter: object = None
        """Whatever the transport parks a caller waiting for a notification on."""

    def ready(self) -> bool:
        """Whether a caller waiting for the next notification has an answer: one arrived, or the end did."""
        return bool(self.events) or self.ended

    def finish(self, end: MnemicError | None) -> None:
        """End the subscription: with `None` the application ended it, and what it had not read is dropped."""
        if not self.ended:
            self.ended = True
            self.end = end
            if end is None:
                self.events.clear()


class CancelHandle:
    """Cancels the requests it is passed to, from any thread; once cancelled it stays cancelled.

    `handle.cancel()` sends a CancelRequest for every request still answering that was given `cancel=handle`; each
    such request then ends as its answer says, so a write that completed is still reported as completed. A request
    given a handle already cancelled is not sent at all.
    """

    __slots__ = ("_callbacks", "_cancelled", "_lock", "_next")

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._cancelled = False
        self._callbacks: dict[int, Callable[[], None]] = {}
        self._next = 0

    @property
    def cancelled(self) -> bool:
        return self._cancelled

    def cancel(self) -> None:
        """Cancel every request given this handle that is still answering."""
        with self._lock:
            if self._cancelled:
                return
            self._cancelled = True
            callbacks = list(self._callbacks.values())
            self._callbacks.clear()
        for callback in callbacks:
            callback()

    def register(self, callback: Callable[[], None]) -> Callable[[], None]:
        """Run `callback` on cancellation, at once when already cancelled; returns the function that unregisters it."""
        with self._lock:
            if not self._cancelled:
                key = self._next
                self._next += 1
                self._callbacks[key] = callback
                return lambda: self._unregister(key)
        callback()
        return nothing

    def _unregister(self, key: int) -> None:
        with self._lock:
            self._callbacks.pop(key, None)


def nothing() -> None:
    """The unregistering function of a request given no cancel handle."""
    return None


def batch_cancelled(nothing_committed: str, *, timeout: bool = False) -> CancellationError:
    """The cancellation of a batch between two of its statements, or its timeout there."""
    kind = RequestTimeoutError if timeout else CancellationError
    return kind(
        f"The batch {'ran past its timeout' if timeout else 'was cancelled'}, so {nothing_committed}.",
        error_class=ErrorClass.CANCELLATION,
        code="CANCELLED",
        answered=False,
    )


def cancelled_before_sending() -> CancellationError:
    return CancellationError(
        "The request was cancelled before it was sent.",
        error_class=ErrorClass.CANCELLATION,
        code="CANCELLED",
        answered=False,
    )


class GraceExpired(TimeoutError):
    """The cause of a connection's end when a cancelled request's answer did not arrive within the grace."""


RESET_UNANSWERED: Final = "The server did not answer the reset in time; the connection is closed."
"""Why the client closed a connection whose reset was not answered within its bound."""
PROBE_UNANSWERED: Final = "The server did not answer the probe in time; the connection is closed."
"""Why a pool closed a connection whose probe was not answered within its bound."""


def lease_released() -> InterfaceError:
    """The refusal of a call on a lease the application gave back, whose connection may already be the next holder's:
    a call on a handle the application finished, refused before anything is sent, and not the connection's end."""
    return InterfaceError("The lease was released; its connection belongs to the pool again.")


class Session:
    """The core of one connection, with the answers still arriving for its requests."""

    def __init__(
        self,
        notify: Callable[[PendingAnswer | Feed], None] | None = None,
        *,
        unread_limit: int = DEFAULT_MAX_UNREAD_NOTIFICATIONS,
        cancel_row_bytes: int = DEFAULT_CANCEL_ROW_BYTES,
        on_statement_answered: Callable[[StatementAnswer], None] | None = None,
        report_unknown_commit_outcomes: bool = False,
    ) -> None:
        self._report_unknown = report_unknown_commit_outcomes
        self._on_statement_answered = on_statement_answered
        self._annotations: dict[int, Mapping[str, str | int | bool]] = {}
        """The values of a StatementAnnotations, until the terminal frame right behind it."""
        self.unread_limit = unread_limit
        """Notifications a subscription holds unread before the transport stops reading for it."""
        self.unread_resume = unread_limit // 4
        """Unread notifications at which a transport that stopped reading for a subscription reads on."""
        self.cancel_row_bytes = cancel_row_bytes
        """Bytes of rows a cancelled request may hold unread until its terminal frame before the connection closes."""
        self._past_row_bound: PendingAnswer | None = None
        self.protocol = ClientProtocol()
        self.last_received = 0.0
        """When the transport last read bytes, on its clock; a pool skips its health check right after."""
        self.answers: dict[int, PendingAnswer] = {}
        self.closed: ConnectionClosed | None = None
        self.terminated: SessionTerminated | SessionEnded | None = None
        self.transaction: uuid.UUID | None = None
        """The transaction the session began and still holds, as the answers read so far name it: a `COMMIT` sent now is
        sent into it. `None` once an answer reports none, and for one the session only joined."""
        self.abandoned: deque[int] = deque()
        """Answers a garbage-collected result no longer reads; appended from finalizers, so without a lock."""
        self._notify = notify
        self._ping_counter = 0
        self._ping_waiters: dict[bytes, object] = {}
        self.feeds: dict[str, Feed] = {}
        """The subscriptions made through `subscribe`, by identifier, while they last."""
        self._feed_requests: set[int] = set()
        self._boundary: PendingAnswer | None = None
        """The statement sent last that may change what the session holds, of those not sent alone on a session that
        held nothing."""

    @classmethod
    def inherited(cls) -> Session:
        """What stands for a connection's session in a child process, which refuses every request."""
        session = cls()
        session.receive(session.protocol.connection_lost(OSError(INHERITED)))
        return session

    @property
    def usable(self) -> bool:
        return self.protocol.state is ConnectionState.OPEN

    def check_open(self) -> None:
        """Raise what a request on this connection would fail with, when it can no longer be sent: the notice of a
        terminated session, or a `ConnectionClosedError` caused by how the connection ended."""
        if self.protocol.state is ConnectionState.OPEN:
            return
        if self.terminated is not None:
            raise self.terminated.to_exception()
        error = self.protocol.error
        raise ConnectionClosedError("The connection is closed.") from error

    def connect(
        self,
        db_name: str,
        user: str,
        password: Secret | None,
        parameters: Iterable[SessionParameter] = (),
        features: Features = FEATURES_READ,
    ) -> PendingAnswer:
        """A Connect that asks for every answer the client reads and gives the session `parameters` to start with."""
        text = "" if password is None else password.text
        return self._track(self.protocol.connect(db_name, user, text, features, parameters))

    def reset_session(self) -> PendingAnswer:
        return self._track(self.protocol.reset_session())

    def execute(
        self,
        mql: str,
        parameters: Mapping[str, object] | None,
        options: RequestOptions | None,
        *,
        own: bool = False,
        commits: uuid.UUID | None = None,
    ) -> PendingAnswer:
        """An ExecuteMql. `own` marks a transaction's own statement, its `BEGIN TRANSACTION`, `COMMIT` and `ROLLBACK`
        among them, which names no transaction to commit in, and `commits` is the transaction a `COMMIT` commits."""
        held, awaits = bool(self.protocol.session_state & HOLDS), bool(self.protocol.pending_requests)
        if self._report_unknown:
            options = self._asking(options, own)
            commits = commits or (options.tx_id if options.read is None else None)
        else:
            commits = None
        answer = self._track(self.protocol.execute(mql, parameters, options))
        answer.mql = mql
        answer.commits = commits
        answer.inside = held and not awaits
        answer.own = own or answer.inside
        word = first_word(mql) if held or awaits else ""
        # Inside a transaction its `COMMIT` saves something, and one that commits beside it, such as `GRANT`.
        answer.outlasts = held and word != "ROLLBACK" and word not in COMMITS_NOTHING_ITSELF
        if word in ("BEGIN", "JOIN"):
            before = [earlier for earlier in self.answers.values() if earlier is not answer]
            words = [first_word(earlier.mql or "ROLLBACK") for earlier in before]
            # Any statement that fails ends a migration, one that ends a transaction only that.
            stays = not (awaits and self.protocol.session_state & SessionState.MIGRATION)
            answer.refused = held and stays and ENDS.isdisjoint(words)
            answer.meets_others = not answer.refused and (
                not all(earlier.abandoned for earlier in before) or (held and "ROLLBACK" not in words)
            )
        if word in BOUNDARIES and not answer.refused:
            self._boundary = answer
        answer.only_reads = options is not None and options.read is not None
        return answer

    @property
    def within(self) -> bool:
        """Whether a statement sent on a transaction now is the transaction's own for certain: one behind a `COMMIT` the
        application wrote itself is not, whether that was answered or not."""
        boundary = self._boundary
        return bool(self.protocol.session_state & HOLDS) and (boundary is None or boundary.done)

    def left_open(self, answer: PendingAnswer) -> bool:
        """Whether a statement its caller stopped waiting for may leave the session in a transaction, a joined one or a
        migration that nobody knows of: a `BEGIN` or a `JOIN`, unless the server surely refuses it, a `COMMIT`, which
        its cancel may keep from running, and a `ROLLBACK` the server refused."""
        word = first_word(answer.mql or "")
        terminal = answer.terminal
        if word == "ROLLBACK":
            return isinstance(terminal, ErrorFrame) and bool(terminal.session_state & HOLDS)
        if word != "COMMIT" and (word not in ("BEGIN", "JOIN") or answer.refused):
            return False
        return terminal is None or (isinstance(terminal, (MqlOk, ErrorFrame)) and bool(terminal.session_state & HOLDS))

    def left_alone(self, answer: PendingAnswer) -> bool:
        """Whether a `ROLLBACK` sent now surely meets only what this `BEGIN` or `JOIN` began, or what this `COMMIT` was
        to end, and nothing of another caller on the connection: none can have held a transaction or a migration before
        the `BEGIN`, and no other statement that changes what the session holds went out behind it or the `COMMIT`."""
        boundary = self._boundary
        return not answer.meets_others and (boundary is None or boundary.request_id <= answer.request_id)

    def passed_on(self, ended: uuid.UUID | None) -> bool:
        """Whether the session holds another transaction than the one a refused `COMMIT` was sent into: another caller
        of the connection began it behind that `COMMIT`, so it is not this one's to roll back."""
        return self.transaction is not None and self.transaction != ended

    def end_for_others(self) -> list[Event]:
        """End the connection instead of sending a `ROLLBACK` that may meet another caller's transaction, so that every
        caller is told that the connection was lost."""
        return self.protocol.connection_lost(
            ConnectionAbortedError(
                "a BEGIN or a COMMIT was cancelled while another caller's statement was under way, and a ROLLBACK "
                "could have ended that caller's transaction, so the connection was closed"
            )
        )

    @property
    def joins(self) -> bool:
        """Whether the session holds a transaction it joined, or may by the time a `JOIN` is answered."""
        return bool(self.protocol.session_state & SessionState.JOINED_TRANSACTION) or any(
            first_word(answer.mql or "") == "JOIN" for answer in self.answers.values()
        )

    def _asking(self, options: RequestOptions | None, own: bool) -> RequestOptions:
        """The request's options, asking for the outcome of its commit, and naming a fresh transaction for a statement
        sent on its own: while the session holds no transaction, joined transaction or migration, as the answer read
        last reports it, and no request awaits its answer, which could change what the session holds before the
        statement runs, since a named statement inside a transaction is refused and ends it. A statement's text never
        decides."""
        options = options or RequestOptions()
        named = options.tx_id
        alone = not own and not self.protocol.session_state & HOLDS and not self.protocol.pending_requests
        # A declared read commits nothing.
        if named is None and alone and options.read is None:
            named = uuid.uuid4()
        return replace(options, report_commit_outcome=True, tx_id=named)

    def reports_unknown(self, always: bool) -> None:
        """Whether each request asks for the outcome of its commit, which a pool that follows a server group does
        whatever its options say."""
        self._report_unknown = always

    def subscribe(
        self, mql: str, parameters: Mapping[str, object] | None, options: RequestOptions | None
    ) -> PendingAnswer:
        """An ExecuteMql whose MqlOk, when it names a subscription, opens a `Feed` for it before the next event."""
        answer = self.execute(mql, parameters, options)
        self._feed_requests.add(answer.request_id)
        return answer

    def release_feed(self, feed: Feed) -> None:
        """Stop routing a subscription once its `UNSUBSCRIBE` was answered, or was refused for one already gone."""
        self.protocol.release_subscription(feed.id)
        if self.feeds.get(feed.id) is feed:
            del self.feeds[feed.id]
        feed.finish(None)
        self._wake(feed)

    @property
    def backed_up(self) -> bool:
        """Whether a subscription holds `unread_limit` unread notifications while no request awaits an answer.

        A transport then stops reading the socket until the application takes them, so the server waits for a slow
        reader instead of the application's memory filling.
        """
        return not self.answers and any(len(feed.events) >= self.unread_limit for feed in self.feeds.values())

    def _wake(self, target: PendingAnswer | Feed) -> None:
        if self._notify is not None:
            self._notify(target)

    def _track(self, request_id: int) -> PendingAnswer:
        answer = PendingAnswer(request_id)
        self.answers[request_id] = answer
        return answer

    def ping(self) -> bytes:
        """Queue a Ping with a payload of its own; returns the payload its Pong echoes."""
        self._ping_counter += 1
        payload = _PING.pack(self._ping_counter)
        self.protocol.ping(payload)
        return payload

    def wait_for_pong(self, payload: bytes, waiter: object) -> None:
        self._ping_waiters[payload] = waiter

    def forget_pong(self, payload: bytes) -> None:
        """Stop waiting for a Pong; when it arrives the core still checks it against its Ping."""
        self._ping_waiters.pop(payload, None)

    def cancel(self, answer: PendingAnswer, reason: CancelReason) -> bool:
        """Cancel a request still answering: queue its CancelRequest and remember why.

        Returns whether it was cancelled now, when the transport arms the cancellation grace: an answer that does not
        reach its terminal frame within it closes the connection. A `ROLLBACK` nobody waits for any more runs all the
        same: cancelled, it would leave the transaction open.
        """
        if answer.done or answer.reason is not None:
            return False
        answer.reason = reason
        answer.held = sum(event.size for event in answer.events if isinstance(event, RowReceived))
        runs = reason is CancelReason.ABANDONED and first_word(answer.mql or "") == "ROLLBACK"
        if self.usable and self.protocol.authenticated and not runs:
            self.protocol.cancel(answer.request_id)
        return True

    def discard(self, answer: PendingAnswer) -> None:
        """Drop an answer's events as they arrive, without cancelling its request, which must run."""
        answer.abandoned = True
        answer.events.clear()

    def abandon(self, answer: PendingAnswer) -> bool:
        """Stop reading an answer: cancel it if it is still running, and drop its events as they arrive."""
        answer.abandoned = True
        answer.events.clear()
        return self.cancel(answer, CancelReason.ABANDONED)

    def release_abandoned(self) -> list[PendingAnswer]:
        """Abandon the answers collected results left; returns those whose cancellation grace the transport arms."""
        cancelled = []
        while self.abandoned:
            request_id = self.abandoned.popleft()
            answer = self.answers.get(request_id)
            if answer is not None and self.abandon(answer):
                answer.collected = True
                cancelled.append(answer)
        return cancelled

    def grace_expired(self, answer: PendingAnswer) -> list[Event]:
        """The cancellation grace passed: unless the answer settled, the connection ends, its outcome unknown."""
        if answer.done or not self.usable:
            return []
        return self.protocol.connection_lost(
            GraceExpired(
                "the cancelled request was not answered within the cancellation grace, so the connection was closed"
            )
        )

    @property
    def busy(self) -> bool:
        """Whether a request still awaits its terminal answer."""
        return bool(self.answers)

    def receive(self, events: list[Event]) -> list[tuple[bytes, object, Pong]]:
        """Route events to their answers; returns the ping waiters their Pongs resolve.

        A cancelled request whose unread rows pass `cancel_row_bytes` before its terminal frame ends the connection
        here, so every request on it fails with its outcome unknown (the conventions page's cancellation). So does a
        `ROLLBACK` nobody waits for that the server refused while the session holds what it was to end.

        Whoever calls this has reported the events' statement answers first (`answered`, `report`).
        """
        pongs = self._route(self._behind_refused_rollback(events))
        crowded, self._past_row_bound = self._past_row_bound, None
        if crowded is not None and not crowded.done and self.usable:
            pongs.extend(
                self._route(
                    self.protocol.connection_lost(
                        ConnectionAbortedError(
                            f"a cancelled request's answer held more than {self.cancel_row_bytes} bytes of rows "
                            "before its terminal frame, so the connection was closed"
                        )
                    )
                )
            )
        return pongs

    def _behind_refused_rollback(self, events: list[Event]) -> list[Event]:
        """These events, and the connection's end once the server refused a `ROLLBACK` nobody waits for and the session
        goes on holding what it was to end. Whatever succeeded behind the refusal ran inside that. The connection's end
        takes it back, unless the session only joined the transaction, so it fails with its outcome unknown, as every
        other request does."""
        for place, refusal in enumerate(events):
            if not isinstance(refusal, ErrorFrame) or not refusal.session_state & HOLDS:
                continue
            answer = self.answers.get(refusal.request_id)
            if answer is None or not answer.abandoned or first_word(answer.mql or "") != "ROLLBACK":
                continue
            cause = ConnectionAbortedError(
                f"the server refused a ROLLBACK with {refusal.code}, so the connection was closed"
            )
            ending = self.protocol.connection_lost(cause)
            lost = ConnectionLostError(
                f"The request ran behind a ROLLBACK that failed, so what the request did is unknown: {cause}"
            )
            lost.__cause__ = cause
            return [
                *events[: place + 1],
                *(
                    RequestFailed(event.request_id, lost, written=True)
                    if isinstance(event, (MqlOk, ResultEnd, ResetOk))
                    else event
                    for event in events[place + 1 :]
                ),
                *ending,
            ]
        return events

    def _route(self, events: list[Event]) -> list[tuple[bytes, object, Pong]]:
        pongs: list[tuple[bytes, object, Pong]] = []
        for event in events:
            if isinstance(
                event, (ConnectOk, ResetOk, SchemaReceived, RowReceived, ResultEnd, MqlOk, ErrorFrame, RequestFailed)
            ):
                if isinstance(event, (MqlOk, ErrorFrame, RequestFailed)) and event.request_id in self._feed_requests:
                    self._feed_requests.discard(event.request_id)
                    if isinstance(event, MqlOk) and event.subscription_id is not None:
                        assert event.subscription_kind is not None
                        self.feeds[event.subscription_id] = Feed(event.subscription_id, event.subscription_kind)
                self._answer(event.request_id, event)
            elif isinstance(event, (ChangeNotification, PluginNotification)):
                feed = self.feeds.get(event.subscription_id)
                if feed is not None and not feed.closing:
                    feed.events.append(event)
                    self._wake(feed)
            elif isinstance(event, SubscriptionEnded):
                feed = self.feeds.pop(event.subscription_id, None)
                if feed is not None:
                    feed.finish(event.to_exception())
                    self._wake(feed)
            elif isinstance(event, RouteClosed):
                feed = self.feeds.pop(event.subscription_id, None)
                if feed is not None:
                    # No error: a reset, a rebinding Connect or a close here, all the application's own doing.
                    feed.finish(None if feed.closing else event.error)
                    self._wake(feed)
            elif isinstance(event, Pong):
                waiter = self._ping_waiters.pop(event.echo, None)
                if waiter is not None:
                    pongs.append((event.echo, waiter, event))
            elif isinstance(event, ConnectRepeated):
                # The Connect went again without what its server does not know: its answer is the second one's.
                repeated = self.answers.pop(event.request_id, None)
                if repeated is not None:
                    repeated.request_id = event.repeated_as
                    self.answers[event.repeated_as] = repeated
            elif isinstance(event, (SessionTerminated, SessionEnded)):
                self.terminated = event
            elif isinstance(event, ConnectionClosed):
                self.closed = event
                pongs.extend((payload, waiter, Pong(b"")) for payload, waiter in self._ping_waiters.items())
                self._ping_waiters.clear()
        return pongs

    def _answer(self, request_id: int, event: Answer) -> None:
        answer = self.answers.get(request_id)
        if answer is None:
            return
        if isinstance(event, TERMINAL):
            answer.done = True
            answer.terminal = event
            del self.answers[request_id]
            if isinstance(event, RequestFailed):
                answer.unsent = not event.written
            elif isinstance(event, (ConnectOk, ResetOk)) or not event.session_state & SessionState.TRANSACTION:
                self.transaction = None
            elif isinstance(event, MqlOk) and event.tx_id is not None:
                self.transaction = event.tx_id
        if not answer.abandoned:
            answer.events.append(event)
            if answer.reason is not None and isinstance(event, RowReceived):
                answer.held += event.size
                if answer.held > self.cancel_row_bytes:
                    self._past_row_bound = answer
            if self._notify is not None:
                self._notify(answer)
        elif answer.done and self._notify is not None:
            # Nobody reads an abandoned answer's events, but a transaction settling its statements waits for its end.
            self._notify(answer)

    def answered(self, events: list[Event]) -> list[StatementAnswer]:
        """The answers of statements that end within `events`, which the transport reports before `receive` lets their
        callers see them end: none for a request that is no statement, for one whose connection ended before its answer,
        and none at all without a handler."""
        ended: list[StatementAnswer] = []
        for event in events:
            if isinstance(event, StatementAnnotations):
                self._annotations[event.request_id] = dict(event.annotations)
            elif isinstance(event, TERMINAL):
                annotations = self._annotations.pop(event.request_id, None)
                answer = self.answers.get(event.request_id)
                if answer is not None and annotations is not None:
                    answer.annotations = annotations
                if (
                    self._on_statement_answered is not None
                    and answer is not None
                    and answer.mql is not None
                    and not isinstance(event, RequestFailed)
                ):
                    ended.append(StatementAnswer(answer.mql, not isinstance(event, ErrorFrame), annotations or {}))
        return ended

    def report(self, answers: list[StatementAnswer]) -> None:
        """Hand the application the answers of statements. What the handler raises is dropped, but for a
        `KeyboardInterrupt` or a `SystemExit`, which end the program: the transport lets every caller see its answer
        end before it lets one of them go on."""
        handler = self._on_statement_answered
        assert handler is not None
        for answer in answers:
            try:
                handler(answer)
            except (KeyboardInterrupt, SystemExit):
                raise
            except BaseException:  # noqa: S112, a cancellation raised here would end the reading for every caller
                continue

    def failure(self) -> MnemicError:
        """The error a request fails with once the connection closed under it, caused by how the connection ended."""
        if self.terminated is not None:
            return self.terminated.to_exception()
        closed = ConnectionClosedError("The connection is closed.")
        closed.__cause__ = self.protocol.error
        return closed


K_contra = TypeVar("K_contra", contravariant=True)


class Observer(Protocol[K_contra]):
    """What a connection tells whoever keeps it, a pool or a server's watch, without a lock of the connection's."""

    def told(self, connection: K_contra, report: ServerGroup) -> None:
        """The server told of its group, before any caller sees what came after that."""

    def answered(self, connection: K_contra, answer: PendingAnswer) -> None:
        """A statement ended, or its caller stopped reading it."""

    def ended(self, connection: K_contra, error: BaseException) -> None:
        """The connection ended, and not by the application's own close."""

    def ponged(self, connection: K_contra) -> None:
        """A Pong arrived, on a connection the event loop reads; the reader of a blocking one sees it by itself."""

    def position(self, value: int, database: str) -> str | None:
        """A position as text."""

    @property
    def dropped(self) -> deque[str]:
        """The databases in which the rows of a statement that may have written were collected unread, by the garbage
        collector, which may run anywhere, so it only appends."""


def collected(abandoned: deque[int], request_id: int, dropped: deque[str] | None, database: str) -> None:
    """A result was collected unread: note its request for abandoning, and its database for the observer when the
    statement may have written there. It runs wherever the collector runs, so it only appends."""
    abandoned.append(request_id)
    if dropped is not None:
        dropped.append(database)


COMMITS_NOTHING_ITSELF: Final = frozenset({"FROM", "WITH", "INSERT", "UPDATE", "REPLACE", "DELETE", "SEAL", "UNSEAL"})
"""The first words of the statements known to do all they do in their transaction. No list of the others is complete."""
ENDS: Final = frozenset({"COMMIT", "ROLLBACK", "ABORT"})
"""The first words of the statements that end the transaction or the migration a session holds."""
BOUNDARIES: Final = ENDS | {"BEGIN", "JOIN"}
"""The first words of the statements that change which transaction or migration a session holds."""


def first_word(mql: str) -> str:
    """A statement's first word in capitals, empty for one that begins with none."""
    return (leading_word(mql) or "").upper()


def dropped_of(answer: PendingAnswer, observer: Observer[Any] | None) -> deque[str] | None:
    """Where a statement's database is noted when its rows are collected unread, if anywhere: a declared read writes
    nothing, and what goes with its transaction is told of by the answer to its `COMMIT`."""
    if observer is None or answer.only_reads or (answer.own and not answer.outlasts):
        return None
    return observer.dropped


def declared(options: RequestOptions | None, read: DeclaredRead | None, state: SessionState) -> RequestOptions | None:
    """The options of a statement that is a declared `read`, when there is one: outside a transaction, and unless the
    options declare one of their own."""
    if read is None or state & HOLDS or (options is not None and options.read is not None):
        return options
    return replace(options or RequestOptions(), read=read)


def positioned(
    answer: PendingAnswer,
    outcome: Outcome,
    database: str,
    observer: Observer[Any] | None,
    report: ServerGroup | None,
) -> Outcome:
    """The outcome with the position its answer told, as text: by the group the observer knows, or else by the one the
    server told of on this very connection."""
    value = answer.annotations.get("mnemic.position")
    if not isinstance(value, int) or isinstance(value, bool):
        return outcome
    if observer is not None:
        return replace(outcome, position=observer.position(value, database))
    return replace(outcome, position=None if report is None else str(Position(report.group_id, value, database)))


def first_answer(answer: PendingAnswer, event: Answer | Pong) -> ResultSchema | MqlOk:
    """The first event of an ExecuteMql's answer: its schema, or its MqlOk, which a cancel never hides."""
    if isinstance(event, SchemaReceived):
        return event.schema
    if isinstance(event, MqlOk):
        return event
    raise failure(answer, event)


def failure(answer: PendingAnswer, event: Answer | Pong) -> MnemicError:
    """The exception an answer's failure is reported as: an error that answers the request's cancellation is one, never
    an error to retry, a cancellation its timeout caused is a timeout, and a request written and never answered to the
    end whose commit the connection reports on is of unknown outcome, cancelled or not, however its rows are read."""
    if isinstance(event, (ErrorFrame, RequestFailed)):
        error = event.to_exception() if isinstance(event, ErrorFrame) else event.error
        if (
            isinstance(event, RequestFailed)
            and event.written
            and answer.commits is not None
            # The notice that ends a session fails only requests that never ran.
            and not isinstance(error, (SessionTerminatedError, SessionEndedError))
        ):
            return _unanswered(answer.commits, error)
        if answer.reason is None or not isinstance(error, ServerError) or not answers_cancellation(error):
            return error
        kind = RequestTimeoutError if answer.reason is CancelReason.TIMEOUT else CancellationError
        if type(error) is kind:
            return error
        cancelled = kind(
            error.message, error_class=ErrorClass.CANCELLATION, code=error.code, session_state=error.session_state
        )
        cancelled.__cause__ = error
        return cancelled
    return InterfaceError(f"The answer {type(event).__name__} was not expected here.")


def _unanswered(tx_id: uuid.UUID, cause: MnemicError) -> MnemicError:
    """The unknown outcome of `tx_id`'s commit, whose request was written and never answered."""
    error = outcome_unknown(
        "The connection ended after the request was written and before its whole answer arrived, so its transaction "
        "may have committed.",
        ErrorClass.CANCELLATION,
        COMMIT_OUTCOME_UNKNOWN,
        tx_id,
        answered=False,
    )
    error.__cause__ = cause
    return error


def sent_failure(answer: PendingAnswer) -> MnemicError | None:
    """How a written request failed, as its terminal event says whether or not anyone read it: the Error the server
    answered, a cancellation it answered included, or the connection's end before its answer or while its rows
    arrived; `None` while no terminal event arrived, for an answer that ended well, for a cancelled query whose rows
    the server marked a prefix, which the client settles without an error of the server's, and for a request the
    connection's end kept from being written, which never reached the session."""
    terminal = answer.terminal
    if answer.unsent or not isinstance(terminal, (ErrorFrame, RequestFailed)):
        return None
    return failure(answer, terminal)


def raise_for(event: Answer | Pong) -> NoReturn:
    """Raise the failure an answer to a request that was not cancelled reports."""
    raise failure(PendingAnswer(0), event)


def row_of(answer: PendingAnswer, event: Answer | Pong) -> Row | ResultEnd:
    """A streamed answer's next event: a row, or its ResultEnd.

    A cancelled request whose ResultEnd marks its rows a query's raises its cancellation, since those rows are a
    prefix nothing may take for the result; rows marked a completed statement's outcome are its result.
    """
    if isinstance(event, RowReceived):
        return event.row
    if isinstance(event, ResultEnd):
        if answer.reason is not None and not event.statement_outcome:
            kind = RequestTimeoutError if answer.reason is CancelReason.TIMEOUT else CancellationError
            raise kind(
                "Statement cancelled; the rows read before the cancel are no result.",
                error_class=ErrorClass.CANCELLATION,
                code="CANCELLED",
                session_state=event.session_state,
                answered=False,
            )
        return event
    raise failure(answer, event)
