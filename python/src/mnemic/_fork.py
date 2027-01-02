# SPDX-License-Identifier: Apache-2.0
"""What becomes of connections and pools in a child process: a connection stays the parent's alone, and a pool begins
anew.

Two processes that read and write one connection would take each other's answers. A child therefore lets go of its
copy of each socket, without a word to the server and without ending the parent's connection, and refuses to use it. The
locks are made anew too, since a thread that held one is not there to give it back.
"""

from __future__ import annotations

import contextlib
import os
import socket
import weakref
from typing import Final, Protocol

__all__ = ["INHERITED", "Forked", "follow_forks", "let_go"]

INHERITED: Final = "the process forked, and the connection belongs to the process that opened it"
"""Why a child cannot use a connection."""


class Forked(Protocol):
    """What has something to let go of in a child."""

    def _forked(self) -> None: ...


_open: Final[weakref.WeakSet[Forked]] = weakref.WeakSet()


def follow_forks(holder: Forked) -> None:
    """Call `holder._forked()` in each child process, while the holder lives."""
    _open.add(holder)


def let_go(descriptor: int) -> None:
    """Close this process's copy of a socket and leave its number taken, so that whoever holds the number, an event
    loop's transport among them, closes nothing that was opened since."""
    if descriptor < 0:
        return
    with contextlib.suppress(OSError):
        nothing = os.open(os.devnull, os.O_RDWR)
        try:
            os.dup2(nothing, descriptor, inheritable=False)
        finally:
            os.close(nothing)


def descriptor_of(sock: socket.socket) -> int:
    """A socket's number, -1 once it is closed."""
    with contextlib.suppress(OSError, ValueError):
        return sock.fileno()
    return -1


def _in_child() -> None:
    for holder in list(_open):
        holder._forked()


if hasattr(os, "register_at_fork"):
    os.register_at_fork(after_in_child=_in_child)
