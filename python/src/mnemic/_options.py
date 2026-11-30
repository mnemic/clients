# SPDX-License-Identifier: Apache-2.0
"""How a connection is opened and what it holds unread: the options every connection and pool share.

The defaults are the conventions page's: the TCP connection fails after 5 seconds in all, resolving the host and
trying its addresses, the TLS handshake after 10 (`TlsOptions.handshake_timeout`) and the Connect answer after 30, the
server's own authentication deadline; a Ping goes out once the connection sent nothing for 20 seconds, a cancelled
request waits 5 seconds for its terminal frame and holds 1 MiB of row frames until it, and a subscription holds at most
1,024 notifications unread.
"""

from __future__ import annotations

from dataclasses import dataclass, field
from typing import Final

from mnemic._tls import TlsOptions, trusted
from mnemic._url import Address

__all__ = [
    "DEFAULT_CANCEL_GRACE",
    "DEFAULT_CANCEL_ROW_BYTES",
    "DEFAULT_CONNECT_ANSWER_TIMEOUT",
    "DEFAULT_CONNECT_TIMEOUT",
    "DEFAULT_HEARTBEAT_INTERVAL",
    "DEFAULT_MAX_UNREAD_NOTIFICATIONS",
    "OPEN_FAILURES",
    "ConnectOptions",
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
    _trust: TlsOptions = field(init=False, repr=False, compare=False)

    def __post_init__(self) -> None:
        # The URL's fingerprint and the options' trust meet here, once, before any connection opens: a refusal of the
        # conventions page's certificate fingerprints raises `ValueError` before a socket does.
        object.__setattr__(self, "_trust", trusted(self.tls, self.address.fingerprint) or TlsOptions())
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
