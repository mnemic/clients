# SPDX-License-Identifier: Apache-2.0
"""Cutting frames from a byte stream: a length checked as its four bytes arrive, then exactly that many bytes."""

from __future__ import annotations

import struct
from typing import Final

from mnemic.protocol._wire import malformed

__all__ = [
    "MAX_FRAME_LENGTH",
    "MAX_UNAUTHENTICATED_FRAME_LENGTH",
    "FrameReader",
]

MAX_FRAME_LENGTH: Final = 16_777_216
"""The largest `length` of a server frame, and of a client frame once a Connect succeeded."""
MAX_UNAUTHENTICATED_FRAME_LENGTH: Final = 16_384
"""The largest `length` of a client frame before a Connect succeeded."""

_LENGTH: Final = struct.Struct("<i")


class FrameReader:
    """Buffers bytes and cuts them into `(opcode, body)` frames, faulting on a length below 1 or above the limit."""

    __slots__ = ("_buffer",)

    def __init__(self) -> None:
        self._buffer = bytearray()

    @property
    def buffered(self) -> int:
        """Bytes read but not yet cut into a frame."""
        return len(self._buffer)

    def feed(self, data: bytes) -> None:
        self._buffer += data

    def next_frame(self) -> tuple[int, bytes] | None:
        """The next complete frame, or `None` until one has arrived."""
        buffer = self._buffer
        if len(buffer) < 4:
            return None
        length: int = _LENGTH.unpack_from(buffer, 0)[0]
        if length < 1 or length > MAX_FRAME_LENGTH:
            malformed(f"A frame has the length {length}, outside 1 to {MAX_FRAME_LENGTH}.")
        end = 4 + length
        if len(buffer) < end:
            return None
        opcode = buffer[4]
        body = bytes(buffer[5:end])
        del buffer[:end]
        return opcode, body

    def end_of_stream(self) -> None:
        """The stream ended: malformed unless it ended between frames."""
        if self._buffer:
            malformed(f"The stream ended inside a frame, {len(self._buffer)} bytes into it.")
