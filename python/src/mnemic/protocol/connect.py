# SPDX-License-Identifier: Apache-2.0
"""What a Connect asks for and gives beyond its credentials: the features of the answers the client reads, and the
session parameters the session starts with."""

from __future__ import annotations

import enum
import re
from collections.abc import Iterable
from dataclasses import dataclass, field
from itertools import pairwise
from typing import Final

from mnemic.protocol.schema import fold_case

__all__ = ["FEATURES_READ", "Features", "SessionParameter", "order_session_parameters"]


class Features(enum.IntFlag):
    """The answers a client asks for in its Connect beyond those every client gets, by their bits.

    A server answers the session as each bit it knows asks, for the session's whole life, and ignores one it does not.
    """

    STATEMENT_DRAINED = 1
    """`Transient / STATEMENT_DRAINED` for a statement the database stopped as it drained its statements."""
    SESSION_ENDED = 2
    """The SessionEnded frame, with the plugin's reason, when a server plugin ends the session."""
    LOST_TRANSACTION_REFUSAL = 4
    """The class and code a lost transaction names, for each of its statements, in place of `User / TX_ABORTED`."""
    STATEMENT_ANNOTATIONS = 8
    """A StatementAnnotations frame before the terminal frame of each answer whose values a server plugin set."""
    SERVER_GROUP = 16
    """The server's report of its server group in the Connect-Ok, and a ServerGroup frame whenever it changes."""
    SERVED_HERE = 32
    """The server the client reached serves the session itself, and asks no session router."""

    @property
    def kit_name(self) -> str:
        """The feature's name on the connection page, such as `StatementDrained`."""
        return (self.name or "").title().replace("_", "")


FEATURES_READ: Final = (
    Features.STATEMENT_DRAINED
    | Features.SESSION_ENDED
    | Features.LOST_TRANSACTION_REFUSAL
    | Features.STATEMENT_ANNOTATIONS
    | Features.SERVER_GROUP
)
"""Every feature this client reads, which each of its connections asks for. `SERVED_HERE` is none of them, since it
changes nothing a client reads: a connection to a server the client chose asks for it too."""

MAX_SESSION_PARAMETERS: Final = 64
MAX_NAME_BYTES: Final = 127
MAX_VALUE_BYTES: Final = 4096
_NAME: Final = re.compile(r"[A-Za-z0-9_.]+")


@dataclass(frozen=True, slots=True)
class SessionParameter:
    """A session parameter a session starts with: its name, as `SET` names it, and its value, the text between the
    quotes of a `SET`.

    The value is the session's baseline, which `SET` overrides and a reset returns to. It is never a credential: `SHOW`
    reports it, and a refusal quotes it.
    """

    name: str
    value: str = field(repr=False)
    """The value, which no representation shows, since it may say more than a log should."""
    optional: bool = False
    """Start the session without the parameter where the database does not have it or refuses its value, or the server
    predates session parameters at connect; a parameter that is not optional fails the connect there."""


def order_session_parameters(parameters: Iterable[SessionParameter]) -> tuple[SessionParameter, ...]:
    """The parameters in the order a client writes them, the ascending order of their folded names, refusing with
    `ValueError` what no server takes: a name twice without regard to case, more than 64 parameters, a name that is not
    1 to 127 ASCII letters, digits, `_` and `.`, and a value that is not UTF-8 of at most 4,096 bytes. A refusal never
    quotes a value."""
    given = tuple(parameters)
    if len(given) > MAX_SESSION_PARAMETERS:
        raise ValueError(f"{len(given)} session parameters are more than the {MAX_SESSION_PARAMETERS} a connect takes.")
    for parameter in given:
        if not isinstance(parameter, SessionParameter):
            raise TypeError(f"A session parameter is a SessionParameter, not {type(parameter).__name__}.")
        name, value = parameter.name, parameter.value
        for text in (name, value):
            if not isinstance(text, str):
                raise TypeError("A session parameter's name and value are each a str.")
        if not name:
            raise ValueError("A session parameter has an empty name.")
        if not _NAME.fullmatch(name):
            raise ValueError(
                f"The session parameter name {name!r} holds a character other than an ASCII letter, a digit, _ and '.'."
            )
        if len(name) > MAX_NAME_BYTES:
            raise ValueError(f"A session parameter's name is {len(name)} bytes, more than {MAX_NAME_BYTES}.")
        try:
            size = len(value.encode("utf-8"))
        except UnicodeEncodeError:
            raise ValueError(f"The value of the session parameter {name!r} holds a lone surrogate.") from None
        if size > MAX_VALUE_BYTES:
            raise ValueError(f"The value of the session parameter {name!r} is {size} bytes, over {MAX_VALUE_BYTES}.")
    # A Python string compares code point by code point, as the names' rule does.
    ordered = tuple(sorted(given, key=lambda parameter: fold_case(parameter.name)))
    for first, second in pairwise(ordered):
        if fold_case(first.name) == fold_case(second.name):
            raise ValueError(f"The session parameter {second.name!r} is given twice; its case makes no difference.")
    return ordered
