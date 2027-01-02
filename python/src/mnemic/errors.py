# SPDX-License-Identifier: Apache-2.0
"""The exceptions the client raises.

Every exception the client raises for a database reason derives from `MnemicError`:

- `ServerError` and its subclasses carry an answer the server gave: its error class, its stable code and its message.
  There is one subclass per error class, so a retry loop catches `ConflictError` or `TransientError` alone.
- `ProtocolError` says the server sent bytes the protocol does not allow; the connection is faulted and closed.
- `TransportError` says the network or TLS failed: `ConnectionFailedError` while opening a connection,
  `ConnectionLostError` once it was open, when the outcome of a request still awaiting its answer is unknown.
- `InterfaceError` says the client was asked for something it cannot do, such as a statement on a closed connection.
- `NoServerError` says that no server of several was found for a call.
- `RollbackFailedError` says the `ROLLBACK` after a transaction's failure failed too: an `ExceptionGroup` of both
  failures, which answers with the transaction's failure's class and code.

A value the client cannot bind or convert exactly raises the built-in `TypeError` or `ValueError`, as any Python API
does for an argument it refuses.
"""

from __future__ import annotations

import enum
import uuid
from typing import TYPE_CHECKING, Final, Self

from mnemic.types import SessionState

if TYPE_CHECKING:
    from mnemic._groups.view import ServerInfo

__all__ = [
    "BatchError",
    "CancellationError",
    "ConflictError",
    "ConnectionClosedError",
    "ConnectionFailedError",
    "ConnectionLostError",
    "ContractViolationError",
    "ErrorClass",
    "InterfaceError",
    "InternalError",
    "MnemicError",
    "NoServerError",
    "PluginFaultError",
    "PoolExhaustedError",
    "ProtocolError",
    "RequestTimeoutError",
    "ResourcePressureError",
    "RollbackFailedError",
    "ServerError",
    "SessionEndedError",
    "SessionTerminatedError",
    "StructuralCorruptionError",
    "TransactionOutcomeUnknownError",
    "TransientError",
    "TransportError",
    "UserError",
    "ValidationError",
    "server_error",
]


class ErrorClass(enum.IntEnum):
    """The class of a server error, as the error-class byte of an Error frame names it."""

    USER = 0
    """The request is wrong: invalid statement, constraint violation, missing privilege. Not retryable unchanged."""
    TRANSIENT = 1
    """Temporary contention or backpressure; back off and retry."""
    CONFLICT = 2
    """A write conflict between transactions; retry the whole transaction."""
    CANCELLATION = 3
    """The statement was cancelled, or the session was terminated."""
    VALIDATION = 4
    """A schema or constraint validation failure."""
    RESOURCE_PRESSURE = 5
    """A memory, disk or connection budget was exceeded; may pass under lower load."""
    STRUCTURAL_CORRUPTION = 6
    """Proven corruption of stored data."""
    CONTRACT_VIOLATION = 7
    """An engine invariant broke: a defect of the server."""
    PLUGIN_FAULT = 8
    """A plugin hook failed or timed out."""
    INTERNAL = 9
    """A failure no other class covers."""

    @property
    def mql_name(self) -> str:
        """The class's name as the manual and `[Mnemic].[ErrorCatalog]` spell it, such as `ResourcePressure`."""
        return _MQL_NAMES[self]


_MQL_NAMES = {
    ErrorClass.USER: "User",
    ErrorClass.TRANSIENT: "Transient",
    ErrorClass.CONFLICT: "Conflict",
    ErrorClass.CANCELLATION: "Cancellation",
    ErrorClass.VALIDATION: "Validation",
    ErrorClass.RESOURCE_PRESSURE: "ResourcePressure",
    ErrorClass.STRUCTURAL_CORRUPTION: "StructuralCorruption",
    ErrorClass.CONTRACT_VIOLATION: "ContractViolation",
    ErrorClass.PLUGIN_FAULT: "PluginFault",
    ErrorClass.INTERNAL: "Internal",
}


class MnemicError(Exception):
    """The base of every exception the client raises for a database reason."""


class InterfaceError(MnemicError):
    """The client was asked for something it cannot do, such as a statement on a closed connection."""


class ConnectionClosedError(InterfaceError):
    """A request the connection's end failed or kept from being sent: the connection was closed, or had ended, faulted
    or failed its reset, before the request was answered or written.

    It reports the connection's end, as `ConnectionLostError` and `SessionTerminatedError` do, which a retried
    transaction tells apart from a statement the client refused for what it holds by this class alone. Its `__cause__`
    is that end as the connection recorded it: the `ProtocolError` of a fault, the `ConnectionLostError` of a stream
    that ended or failed, the `TimeoutError` of a bound for which the client closed the connection, or `None` once
    the application closed it.
    """


class ProtocolError(MnemicError):
    """The server sent bytes the protocol does not allow.

    The connection that read them is faulted: every request still awaiting its answer fails, and the connection is
    closed and never reused.
    """


class TransportError(MnemicError):
    """The network or TLS failed."""


class ConnectionFailedError(TransportError):
    """A connection could not be opened: the server could not be reached, TLS failed, or its certificate was refused."""

    untrusted_certificate = False
    """Whether the server answered with a certificate the client does not trust."""


class ConnectionLostError(TransportError):
    """The connection ended while a request awaited its answer.

    The request may have run, and a write it carried may have committed: its outcome is unknown.
    """


class PoolExhaustedError(MnemicError):
    """Every connection of a pool stayed leased for as long as an acquire would wait.

    Nothing reached the server: it is the connections the application holds, not a server that did not answer.
    """

    def __init__(self, message: str, *, host: str, port: int, db_name: str, max_size: int, waited: float) -> None:
        super().__init__(message)
        self.host = host
        self.port = port
        self.db_name = db_name
        self.max_size = max_size
        self.waited = waited
        """Seconds the acquire waited."""

    def __reduce__(self) -> tuple[object, ...]:
        return (_rebuild_pool_error, (str(self), self.host, self.port, self.db_name, self.max_size, self.waited))


def _rebuild_pool_error(
    message: str, host: str, port: int, db_name: str, max_size: int, waited: float
) -> PoolExhaustedError:
    return PoolExhaustedError(message, host=host, port=port, db_name=db_name, max_size=max_size, waited=waited)


class NoServerError(MnemicError):
    """No server was found for a call: none takes writes, none fits the read, none answered, or the addresses do not
    lead to one server group.

    The client makes it itself, so no server's error catalog lists its codes.
    """

    def __init__(
        self,
        message: str,
        *,
        error_class: ErrorClass,
        code: str,
        waited: float,
        servers: tuple[ServerInfo, ...] = (),
    ) -> None:
        super().__init__(message)
        self.error_class = error_class
        self.code = code
        """`NO_WRITABLE_SERVER`, `NO_READABLE_SERVER`, `NO_SERVER_ANSWERED` or `SERVERS_NOT_ONE_GROUP`."""
        self.waited = waited
        """Seconds the call waited for a server."""
        self.servers = servers
        """What the client knew of each server then, with its address, its state and its last failure."""

    @property
    def retryable(self) -> bool:
        """Whether the same call may succeed later."""
        return self.error_class is ErrorClass.TRANSIENT

    def __reduce__(self) -> tuple[object, ...]:
        return (_rebuild_no_server_error, (str(self), self.error_class, self.code, self.waited, self.servers))


def _rebuild_no_server_error(
    message: str, error_class: ErrorClass, code: str, waited: float, servers: tuple[ServerInfo, ...]
) -> NoServerError:
    return NoServerError(message, error_class=error_class, code=code, waited=waited, servers=servers)


class BatchError(MnemicError):
    """A batch stopped at one of its statements, so it committed nothing but what the statements before that one commit
    by themselves, as a `COMMIT` or a `GRANT` among them does. A statement whose answer was lost may have been saved too
    when it ran outside a transaction, as one behind such a `COMMIT` does.

    `index` is the position of the first statement that did not succeed, `outcomes` the answers of the statements before
    it, and `error` the failure, which is also the exception's cause.

    A batch that saved nothing raises the failure of its last `COMMIT`, which the client sends, as it is, and so it does
    the cancellation of a batch its caller stopped. Once a `COMMIT` among its statements succeeded, or a statement
    outside a transaction, each of these is the `error` of a `BatchError` too, as is a connection closed or a lease
    given back meanwhile, so that `outcomes` shows what is saved: for the last `COMMIT`, `index` is the number of
    statements. No `RetryPolicy` retries a `BatchError`. A `COMMIT` whose answer was lost is in doubt, wherever it
    stands, and is never reported with this class.
    """

    def __init__(self, message: str, *, index: int, outcomes: tuple[object, ...], error: MnemicError) -> None:
        super().__init__(message)
        self.index = index
        self.outcomes = outcomes
        self.error = error


_ROLLBACK_FAILED: Final = (
    "The transaction failed, and so did the ROLLBACK that ended it; the connection is closed, which rolls the "
    "transaction back."
)


class RollbackFailedError(ExceptionGroup[Exception], MnemicError):
    """A transaction's failure, and the `ROLLBACK` written after it, which failed too: answered with an error, cut
    short by the connection's end or failed by a SessionTerminated notice.

    The session may still have held the transaction, so the client closed the connection, whose end rolls it back,
    and ran nothing again. The error answers as the transaction's failure would: `error_class` and `code` are that
    failure's, `None` when it is no error of the server's, and `RetryPolicy.retries` tells whether a retry could cure
    it. It is an `ExceptionGroup` (PEP 654), the two failures being independent, neither the other's cause, whose
    `exceptions` are the transaction's failure, `failure`, and the rollback's, `rollback`, in that order, which
    `except*` matches by either's type.
    """

    def __new__(cls, failure: Exception, rollback: Exception) -> Self:
        return super().__new__(cls, _ROLLBACK_FAILED, [failure, rollback])

    def __init__(self, failure: Exception, rollback: Exception) -> None:
        super().__init__(_ROLLBACK_FAILED, [failure, rollback])

    @property
    def failure(self) -> Exception:
        """The transaction's failure."""
        return self.exceptions[0]

    @property
    def rollback(self) -> Exception:
        """The failure of the `ROLLBACK` written after it."""
        return self.exceptions[1]

    @property
    def error_class(self) -> ErrorClass | None:
        """The class of the transaction's failure, when the server answered with it, or `None`."""
        failure = self.failure
        return failure.error_class if isinstance(failure, (ServerError, RollbackFailedError)) else None

    @property
    def code(self) -> str | None:
        """The code of the transaction's failure, when the server answered with it, such as `TX_CONFLICT_FWW`."""
        failure = self.failure
        return failure.code if isinstance(failure, (ServerError, RollbackFailedError)) else None

    def __reduce__(self) -> tuple[object, ...]:
        return (type(self), (self.failure, self.rollback))


class ServerError(MnemicError):
    """An error the server answered with: its class, its stable code and its message.

    Decide what to do from `error_class` and `code`, never from the message, which is for people.
    """

    error_class: ErrorClass
    """The error's class."""
    code: str
    """The error's stable code, such as `UNIQUE_VIOLATION`."""
    message: str
    """The server's message, for people."""
    session_state: SessionState | None
    """What the session held once the request settled, or `None` when the error belongs to the whole session."""
    answered: bool
    """Whether the server answered with the error; `False` for a cancellation the client settled without one, when
    it withdrew the request before writing it or the terminal frame marked a cancelled query's rows a prefix."""

    def __init__(
        self,
        message: str,
        *,
        error_class: ErrorClass,
        code: str,
        session_state: SessionState | None = None,
        answered: bool = True,
    ) -> None:
        super().__init__(message)
        self.message = message
        self.error_class = error_class
        self.code = code
        self.session_state = session_state
        self.answered = answered

    def __str__(self) -> str:
        return f"{self.error_class.mql_name} / {self.code}: {self.message}"

    def __reduce__(self) -> tuple[object, ...]:
        return (
            _rebuild_server_error,
            (type(self), self.message, int(self.error_class), self.code, self.session_state, self.answered),
        )


def _rebuild_server_error(
    cls: type[ServerError],
    message: str,
    error_class: int,
    code: str,
    session_state: SessionState | None,
    answered: bool,
) -> ServerError:
    return cls(message, error_class=ErrorClass(error_class), code=code, session_state=session_state, answered=answered)


class UserError(ServerError):
    """The request is wrong; it is not retryable unchanged."""


class TransientError(ServerError):
    """Temporary contention or backpressure; back off and retry."""


class ConflictError(ServerError):
    """A write conflict between transactions; retry the whole transaction."""


class CancellationError(ServerError):
    """The statement was cancelled, or the session was terminated."""


class RequestTimeoutError(CancellationError, TimeoutError):
    """A request ran past its timeout, was cancelled, and its answer shows it did not complete.

    It is a `CancellationError` and a `TimeoutError`. A write whose answer shows it completed is returned instead.
    """


class SessionTerminatedError(CancellationError):
    """The server ended the session: its database was dropped or closed, or the server is stopping.

    Every request on the connection fails with it, and so does every later request. Open a new connection to continue.
    """


class SessionEndedError(TransientError):
    """A server plugin ended the session for a reason of its own, `reason`, once it ran no request and held no
    transaction.

    Every request on the connection fails with it, and so does every later request; none of them ran, so they may be
    sent again on a new connection, which `run_transaction` on a pool does.
    """

    reason: str
    """Why the plugin ended the session, a stable code such as `MAINTENANCE`."""

    def __init__(
        self,
        message: str,
        *,
        reason: str,
        error_class: ErrorClass = ErrorClass.TRANSIENT,
        code: str = "SESSION_ENDED",
    ) -> None:
        super().__init__(message, error_class=error_class, code=code)
        self.reason = reason

    def __reduce__(self) -> tuple[object, ...]:
        return (_rebuild_session_ended, (self.message, self.reason))


def _rebuild_session_ended(message: str, reason: str) -> SessionEndedError:
    return SessionEndedError(message, reason=reason)


class TransactionOutcomeUnknownError(ServerError):
    """Whether a commit took effect cannot be known: running the work again may apply it twice, and dropping it may lose
    it.

    `tx_id` names the transaction that may have committed. The error is still the one the server answered, with its
    class and code, and an exception of that class, so an `except` that caught it goes on catching it. It is raised for
    an error the server marked with the transaction it left in doubt, and for a `COMMIT` answered
    `COMMIT_OUTCOME_UNKNOWN`; and, on a connection opened with `report_unknown_commit_outcomes`, for a `COMMIT` or a
    statement sent on its own that was written and never answered, a `CancellationError` with the code
    `COMMIT_OUTCOME_UNKNOWN` whose `__cause__` is the connection's failure. No transaction function runs its work again
    after one.
    """

    tx_id: uuid.UUID
    """The transaction that may have committed."""

    def __reduce__(self) -> tuple[object, ...]:
        return (
            _rebuild_outcome_unknown,
            (self.message, int(self.error_class), self.code, self.tx_id, self.session_state, self.answered),
        )


def _rebuild_outcome_unknown(
    message: str, error_class: int, code: str, tx_id: uuid.UUID, session_state: SessionState | None, answered: bool
) -> ServerError:
    return outcome_unknown(message, ErrorClass(error_class), code, tx_id, session_state, answered=answered)


class ValidationError(ServerError):
    """A schema or constraint validation failure."""


class ResourcePressureError(ServerError):
    """A memory, disk or connection budget was exceeded; it may pass under lower load."""


class StructuralCorruptionError(ServerError):
    """Proven corruption of stored data; the affected database refuses ordinary statements until it is repaired."""


class ContractViolationError(ServerError):
    """An engine invariant broke: a defect of the server."""


class PluginFaultError(ServerError):
    """A plugin hook failed or timed out."""


class InternalError(ServerError):
    """A failure of the server no other class covers."""


_BY_CLASS: dict[ErrorClass, type[ServerError]] = {
    ErrorClass.USER: UserError,
    ErrorClass.TRANSIENT: TransientError,
    ErrorClass.CONFLICT: ConflictError,
    ErrorClass.CANCELLATION: CancellationError,
    ErrorClass.VALIDATION: ValidationError,
    ErrorClass.RESOURCE_PRESSURE: ResourcePressureError,
    ErrorClass.STRUCTURAL_CORRUPTION: StructuralCorruptionError,
    ErrorClass.CONTRACT_VIOLATION: ContractViolationError,
    ErrorClass.PLUGIN_FAULT: PluginFaultError,
    ErrorClass.INTERNAL: InternalError,
}


def server_error(
    message: str,
    error_class: ErrorClass,
    code: str,
    session_state: SessionState | None = None,
) -> ServerError:
    """The exception of the class an answer names: `Cancellation / SESSION_TERMINATED` is a `SessionTerminatedError`."""
    if error_class is ErrorClass.CANCELLATION and code == "SESSION_TERMINATED":
        cls: type[ServerError] = SessionTerminatedError
    else:
        cls = _BY_CLASS[error_class]
    return cls(message, error_class=error_class, code=code, session_state=session_state)


_UNKNOWN_BY_CLASS: dict[ErrorClass, type[TransactionOutcomeUnknownError]] = {
    error_class: type(
        TransactionOutcomeUnknownError.__name__,
        (TransactionOutcomeUnknownError, cls),
        {"__module__": __name__, "__doc__": TransactionOutcomeUnknownError.__doc__},
    )
    for error_class, cls in _BY_CLASS.items()
}
"""The unknown outcome of each error class, which is an exception of that class too."""


def outcome_unknown(
    message: str,
    error_class: ErrorClass,
    code: str,
    tx_id: uuid.UUID,
    session_state: SessionState | None = None,
    *,
    answered: bool = True,
) -> TransactionOutcomeUnknownError:
    """The unknown outcome of `tx_id`'s commit, an exception of the class `error_class` names too."""
    error = _UNKNOWN_BY_CLASS[error_class](
        message, error_class=error_class, code=code, session_state=session_state, answered=answered
    )
    error.tx_id = tx_id
    return error


COMMIT_OUTCOME_UNKNOWN: Final = "COMMIT_OUTCOME_UNKNOWN"
"""The server's code for a commit whose outcome it cannot know, which the client gives one it never heard answered."""

_STOPPED_WITHOUT_OUTCOME: Final = frozenset({"STATEMENT_DRAINED", "CATALOG_PUBLICATION_RETRY", "SESSION_ENDED"})


def answers_cancellation(error: ServerError) -> bool:
    """Whether an error, answering a request its caller cancelled, is that cancellation: one of class `Cancellation`,
    and the retryable answer of a drain or a catalog publication that stopped the statement as its caller cancelled it,
    or of the end of a session a server plugin ended, which left no outcome of its own either. One that leaves a commit
    in doubt never is, since a cancellation says that nothing took effect."""
    if isinstance(error, TransactionOutcomeUnknownError) or error.code == COMMIT_OUTCOME_UNKNOWN:
        return False
    return error.error_class is ErrorClass.CANCELLATION or error.code in _STOPPED_WITHOUT_OUTCOME
