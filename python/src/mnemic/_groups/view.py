# SPDX-License-Identifier: Apache-2.0
"""What the application sees of the servers, and the error of a call that found none."""

from __future__ import annotations

from collections.abc import Iterable
from dataclasses import dataclass

from mnemic._groups.rules import ServerFacts
from mnemic._groups.servers import FailureCode, ServerState
from mnemic._url import HostPort
from mnemic.errors import ErrorClass, NoServerError

__all__ = ["ServerInfo", "no_server", "view"]


@dataclass(frozen=True, slots=True)
class ServerInfo:
    """What a pool knows of one server now."""

    id: str | None
    """The server's name in its group, or `None` while no server told it."""
    host: str
    port: int
    """The address the pool uses for it."""
    state: ServerState
    takes_writes: bool
    """Whether writes go to it."""
    epoch: int | None = None
    """The epoch it told last, which rises each time another server takes the writes."""
    staleness: float | None = None
    """The seconds its data is behind at most, or `None` when it did not say."""
    reason: str = ""
    """Why it takes no writes, empty when it gave no reason."""
    round_trip: float | None = None
    """The seconds a Ping to it takes on average, or `None` before the first was answered."""
    failure: BaseException | None = None
    """What it last failed with, or `None` when it never did or told of another group."""

    @property
    def address(self) -> str:
        """The address as a URL writes it."""
        return str(HostPort(self.host, self.port))


def _seconds(milliseconds: float | None) -> float | None:
    return None if milliseconds is None else milliseconds / 1000


def view(facts: Iterable[ServerFacts]) -> tuple[ServerInfo, ...]:
    return tuple(
        ServerInfo(
            each.id,
            each.address.host,
            each.address.port,
            each.state,
            each.takes_writes,
            each.epoch,
            _seconds(each.staleness_ms),
            each.reason,
            _seconds(each.round_trip_ms),
            None if each.failure is None else each.failure.error,
        )
        for each in facts
    )


_WHAT = {
    FailureCode.NO_WRITABLE_SERVER: "No server takes writes",
    FailureCode.NO_READABLE_SERVER: "No server fits the read",
    FailureCode.NO_SERVER_ANSWERED: "No server answered",
    FailureCode.SERVERS_NOT_ONE_GROUP: "The addresses do not lead to one server group",
}


def _told(each: ServerFacts, now: float) -> str:
    """What one server does, or did last."""
    failure = each.failure
    ago = "" if failure is None else f"{max(now - failure.at, 0) / 1000:.0f} s ago"
    match each.state:
        case ServerState.UP if each.takes_writes:
            does = "takes writes"
        case ServerState.UP if each.epoch is None:
            does = "tells of no group"
        case ServerState.UP:
            does = "reads only" + (f" ({each.reason})" if each.reason else "")
        case ServerState.REFUSED if failure is not None and failure.code is FailureCode.CREDENTIALS:
            does = f"refused the user ({failure.error}, {ago})"
        case ServerState.REFUSED if failure is not None and failure.code is FailureCode.CERTIFICATE:
            does = f"has a certificate that is not trusted ({failure.error}, {ago})"
        case ServerState.REFUSED:
            does = "tells of another group or of none"
        case ServerState.NEW:
            does = "did not answer yet"
        case _:
            does = "did not answer" + ("" if failure is None else f" ({failure.error}, {ago})")
    return f"{each.address} {does}"


def no_server(
    code: FailureCode, facts: Iterable[ServerFacts], now: float, waited: float, nothing_sent: bool
) -> NoServerError:
    """The error of a call that found no server, `now` in the rules' milliseconds and `waited` in seconds."""
    known = tuple(facts)
    told = ", ".join(_told(each, now) for each in known)
    message = f"{_WHAT[code]}: {told}. Waited {waited:.3g} s."
    return NoServerError(
        message + (" Nothing was sent." if nothing_sent else ""),
        error_class=ErrorClass.USER if code is FailureCode.SERVERS_NOT_ONE_GROUP else ErrorClass.TRANSIENT,
        code=code.value,
        waited=waited,
        servers=view(known),
    )
