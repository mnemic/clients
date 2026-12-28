# SPDX-License-Identifier: Apache-2.0
"""What the system knows of a socket beyond what `socket` says."""

from __future__ import annotations

import struct
import sys
from typing import Any, Final

__all__ = ["unconfirmed"]

if sys.platform == "linux":
    import fcntl
    import termios

    def _unconfirmed(sock: Any) -> int:
        return int(struct.unpack("i", fcntl.ioctl(sock.fileno(), termios.TIOCOUTQ, bytes(4)))[0])

elif sys.platform == "darwin":
    _SO_NWRITE: Final = 0x1024

    def _unconfirmed(sock: Any) -> int:
        return int(sock.getsockopt(0xFFFF, _SO_NWRITE))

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
