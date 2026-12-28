# SPDX-License-Identifier: Apache-2.0
"""How a connection is opened and what it holds unread: the options every connection and pool share.

The defaults are the conventions page's: the TCP connection fails after 5 seconds in all, resolving the host and
trying its addresses, the TLS handshake after 10 (`TlsOptions.handshake_timeout`) and the Connect answer after 30, the
server's own authentication deadline; a Ping goes out once the connection sent nothing for 20 seconds, a cancelled
request waits 5 seconds for its terminal frame and holds 1 MiB of row frames until it, and a subscription holds at most
1,024 notifications unread.
"""

from __future__ import annotations

from collections.abc import Callable, Iterable
from dataclasses import dataclass, field, replace
from typing import TYPE_CHECKING, Final

from mnemic._secret import Secret, bare
from mnemic._tls import TlsOptions, trusted
from mnemic._url import Address, parse_url
from mnemic.protocol.connect import FEATURES_READ, SessionParameter, order_session_parameters
from mnemic.protocol.frames import encode_connect
from mnemic.protocol.framing import MAX_UNAUTHENTICATED_FRAME_LENGTH
from mnemic.protocol.schema import fold_case

if TYPE_CHECKING:
    from mnemic._client import StatementAnswer

__all__ = [
    "DEFAULT_CANCEL_GRACE",
    "DEFAULT_CANCEL_ROW_BYTES",
    "DEFAULT_CONNECT_ANSWER_TIMEOUT",
    "DEFAULT_CONNECT_TIMEOUT",
    "DEFAULT_HEARTBEAT_INTERVAL",
    "DEFAULT_MAX_UNREAD_NOTIFICATIONS",
    "OPEN_FAILURES",
    "ConnectOptions",
    "address_of",
]

DEFAULT_CONNECT_TIMEOUT: Final = 5.0
"""Seconds the TCP connection may take to open, resolving the host's name and trying each address it resolves to."""
DEFAULT_CONNECT_ANSWER_TIMEOUT: Final = 30.0
"""Seconds the server's answer to the Connect may take, the server's authentication deadline, before it closes."""
DEFAULT_HEARTBEAT_INTERVAL: Final = 20.0
"""Seconds without a frame sent after which a connection pings its server."""
DEFAULT_CANCEL_GRACE: Final = 5.0
"""Seconds a cancelled request's terminal frame may take before the connection is closed."""
DEFAULT_CANCEL_ROW_BYTES: Final = 1 << 20
"""Bytes of rows a cancelled request's answer holds unread until its terminal frame before its connection closes."""
DEFAULT_MAX_UNREAD_NOTIFICATIONS: Final = 1024
"""Notifications a subscription holds unread before its connection stops reading for it."""
OPEN_FAILURES: Final = (OSError, UnicodeError)
"""What opening the TCP connection raises when the server cannot be reached: an `OSError`, or the `UnicodeError` of a
host name the URL grammar accepts and the resolver's IDNA encoding refuses, with an empty label or a label longer than
63 characters. Both transports report either as `ConnectionFailedError`, its cause the failure."""


def address_of(url: Secret, user: str | None, password: Secret | None, tls: TlsOptions | None) -> Address:
    """Where a connection goes and as whom, by its URL and the user and the password that take the place of the URL's. A
    refusal carries no frame that read the URL or the password, so no traceback shows them."""
    refusal: Exception
    try:
        parsed = parse_url(url.text)
        given = Secret("") if parsed.password is None else parsed.password
        password = given if password is None else Secret(password.text)
    except (TypeError, ValueError) as error:
        refusal = bare(error)
    else:
        if tls is not None and not parsed.tls:
            raise ValueError("TLS options apply to a tcps:// URL.")
        return replace(parsed, user=(parsed.user or "") if user is None else user, password=password)
    raise refusal


def _connect_length(address: Address, parameters: tuple[SessionParameter, ...]) -> int:
    """The length of the frame of the largest Connect the options lead to, refusing text no frame holds."""
    refusal: Exception
    try:
        password = "" if address.password is None else address.password.text
        body = encode_connect(1, address.db_name, address.user or "", password, FEATURES_READ, parameters)
    except (TypeError, ValueError) as error:
        refusal = bare(error)
    else:
        return len(body) + 1
    raise refusal


@dataclass(frozen=True, slots=True)
class ConnectOptions:
    """How a connection is opened and what it holds unread; a pool opens every connection with one of these."""

    address: Address
    tls: TlsOptions | None = None
    connect_timeout: float | None = DEFAULT_CONNECT_TIMEOUT
    heartbeat_interval: float | None = DEFAULT_HEARTBEAT_INTERVAL
    cancel_grace: float = DEFAULT_CANCEL_GRACE
    trace_query_text: bool = False
    cancel_row_bytes: int = DEFAULT_CANCEL_ROW_BYTES
    max_unread_notifications: int = DEFAULT_MAX_UNREAD_NOTIFICATIONS
    connect_answer_timeout: float | None = DEFAULT_CONNECT_ANSWER_TIMEOUT
    session_parameters: Iterable[SessionParameter] = ()
    """The session parameters every connection's session starts with, beside those the URL gives, which join them
    here."""
    on_statement_answered: Callable[[StatementAnswer], None] | None = None
    report_unknown_commit_outcomes: bool = False
    """Whether a commit's request that was written and never answered is of unknown outcome, not the connection's
    failure."""
    _trust: TlsOptions = field(init=False, repr=False, compare=False)

    def __post_init__(self) -> None:
        if self.address.others or self.address.reads or self.address.staleness_ms or self.address.group:
            raise ValueError(
                "This version connects to one server: give one address, without reads, staleness or group."
            )
        # The URL's fingerprint and the options' trust meet here, once, before any connection opens: a refusal of the
        # conventions page's certificate fingerprints raises `ValueError` before a socket does.
        object.__setattr__(self, "_trust", trusted(self.tls, self.address.fingerprint) or TlsOptions())
        object.__setattr__(self, "session_parameters", self._joined_parameters())
        if self.connect_timeout is not None and not self.connect_timeout > 0:
            raise ValueError("The connect timeout is a positive number of seconds, or None for no bound.")
        if self.connect_answer_timeout is not None and not self.connect_answer_timeout > 0:
            raise ValueError("The Connect answer's timeout is a positive number of seconds, or None for no bound.")
        if not self.cancel_grace > 0:
            raise ValueError("The cancellation grace is a positive number of seconds.")
        if not self.cancel_row_bytes > 0:
            raise ValueError("The rows a cancelled request holds are a positive number of bytes.")
        if not self.max_unread_notifications > 0:
            raise ValueError("The unread notifications a subscription holds are a positive number.")

    def _joined_parameters(self) -> tuple[SessionParameter, ...]:
        """The options' session parameters and the URL's, refusing with `ValueError`, before a socket opens, a name both
        give unless both give the same value and require it, and parameters that do not fit a Connect."""
        given = order_session_parameters(self.session_parameters)
        named = {fold_case(parameter.name): parameter for parameter in given}
        address = self.address
        for parameter in address.session_parameters:
            other = named.setdefault(fold_case(parameter.name), parameter)
            if other.optional or other.value != parameter.value:
                raise ValueError(
                    f"The URL and the options both give the session parameter {parameter.name!r}; give it the same "
                    "value in both, required in both, or give it once."
                )
        parameters = order_session_parameters(named.values())
        if _connect_length(address, parameters) > MAX_UNAUTHENTICATED_FRAME_LENGTH:
            raise ValueError(
                "The database, the credentials and the session parameters do not fit the frame of a connect together."
            )
        return parameters

    @property
    def tls_options(self) -> TlsOptions:
        """The TLS options a `tcps://` connection uses: the ones given, or the defaults, trusting the server by the
        fingerprint the URL names, if it names one."""
        return self._trust

    def pool_name(self, name: str | None) -> str:
        """The pool's name in its metrics: the one given, or where its connections go."""
        if name is not None:
            return name
        address = self.address
        return f"{address.host}:{address.port}/{address.db_name}"
