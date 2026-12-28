# SPDX-License-Identifier: Apache-2.0
"""What the system knows of a socket beyond what `socket` says."""

from __future__ import annotations

import contextlib
import socket
import struct
import sys
from typing import Any, Final

__all__ = ["show_sending", "unconfirmed"]

TELLS: bool = sys.platform == "linux"
"""Whether the system tells how many bytes a peer has not confirmed."""
_MOST_UNSENT: Final = 1 << 17

if sys.platform == "linux":
    import fcntl
    import termios

    def _unconfirmed(sock: Any) -> int:
        return int(struct.unpack("i", fcntl.ioctl(sock.fileno(), termios.TIOCOUTQ, bytes(4)))[0])

else:

    def _unconfirmed(sock: Any) -> int:
        return 0


def unconfirmed(sock: Any) -> int:
    """The bytes written to a connected socket, or to what an event loop gives for one, that its peer has not confirmed.
    The system may hold megabytes, which leave slowly on a slow network. 0 where the system does not say."""
    try:
        return _unconfirmed(sock)
    except (AttributeError, OSError, TypeError, ValueError):
        return 0


def show_sending(sock: Any) -> bool:
    """Have the system hold few of the bytes written to a connection whose silence is counted, where it does not tell of
    them: that it takes more then shows that earlier ones left. Returns whether that was needed. On a line with a long
    way the connection carries no more than those few in each round trip."""
    if TELLS:
        return False
    with contextlib.suppress(AttributeError, OSError):
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_SNDBUF, _MOST_UNSENT)
    return True
