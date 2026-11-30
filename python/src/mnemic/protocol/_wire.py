# SPDX-License-Identifier: Apache-2.0
"""Little-endian integers, length-prefixed strict UTF-8 and the bounds checks every frame body parser shares."""

from __future__ import annotations

import struct
import uuid
from typing import Final, NoReturn

from mnemic.errors import ProtocolError

_U16: Final = struct.Struct("<H")
_I16: Final = struct.Struct("<h")
_U32: Final = struct.Struct("<I")
_I32: Final = struct.Struct("<i")
_I64: Final = struct.Struct("<q")

_ZERO_GUID: Final = bytes(16)


def malformed(what: str) -> NoReturn:
    """Raise the protocol error of a malformed frame."""
    raise ProtocolError(what)


def decode_text(data: bytes, what: str) -> str:
    """Strict UTF-8: an invalid sequence, an overlong form, an encoded surrogate or a cut sequence is malformed."""
    try:
        return data.decode("utf-8")
    except UnicodeDecodeError:
        malformed(f"{what} is not strict UTF-8.")


def encode_text(text: str, what: str) -> bytes:
    """Strict UTF-8 without a byte-order mark; text holding a lone surrogate cannot be sent and is refused."""
    if not isinstance(text, str):
        raise TypeError(f"{what} must be a str, not {type(text).__name__}.")
    try:
        return text.encode("utf-8")
    except UnicodeEncodeError as error:
        raise ValueError(f"{what} holds a lone surrogate, which strict UTF-8 cannot carry.") from error


class Reader:
    """A cursor over one frame body; every read past the end, and every byte left at `finish`, is malformed."""

    __slots__ = ("_data", "_end", "_pos", "_what")

    def __init__(self, data: bytes, what: str, start: int = 0, end: int | None = None) -> None:
        self._data = data
        self._pos = start
        self._end = len(data) if end is None else end
        self._what = what

    @property
    def position(self) -> int:
        return self._pos

    @property
    def remaining(self) -> int:
        return self._end - self._pos

    def _need(self, count: int, field: str) -> int:
        start = self._pos
        if count < 0 or self._end - start < count:
            malformed(f"{self._what}: {field} runs past the end of its body.")
        self._pos = start + count
        return start

    def u8(self, field: str) -> int:
        start = self._need(1, field)
        return self._data[start]

    def marker(self, field: str) -> bool:
        value = self.u8(field)
        if value > 1:
            malformed(f"{self._what}: {field} is {value}, but a marker is 0 or 1.")
        return value == 1

    def u16(self, field: str) -> int:
        start = self._need(2, field)
        return int(_U16.unpack_from(self._data, start)[0])

    def i16(self, field: str) -> int:
        start = self._need(2, field)
        return int(_I16.unpack_from(self._data, start)[0])

    def u32(self, field: str) -> int:
        start = self._need(4, field)
        return int(_U32.unpack_from(self._data, start)[0])

    def i32(self, field: str) -> int:
        start = self._need(4, field)
        return int(_I32.unpack_from(self._data, start)[0])

    def i64(self, field: str) -> int:
        start = self._need(8, field)
        return int(_I64.unpack_from(self._data, start)[0])

    def take(self, count: int, field: str) -> bytes:
        start = self._need(count, field)
        return self._data[start : start + count]

    def skip(self, count: int, field: str) -> None:
        self._need(count, field)

    def text(self, count: int, field: str) -> str:
        return decode_text(self.take(count, field), f"{self._what}: {field}")

    def text_u8(self, field: str) -> str:
        """Text behind a one-byte unsigned length."""
        return self.text(self.u8(field), field)

    def text_u16(self, field: str) -> str:
        """Text behind a two-byte unsigned length."""
        return self.text(self.u16(field), field)

    def text_i16(self, field: str) -> str:
        """A short string of a result schema: a signed 16-bit length, 0 to 32,767, then strict UTF-8."""
        count = self.i16(field)
        if count < 0:
            malformed(f"{self._what}: {field} has the negative length {count}.")
        return self.text(count, field)

    def length_i32(self, field: str) -> int:
        """A signed 32-bit length, never negative."""
        count = self.i32(field)
        if count < 0:
            malformed(f"{self._what}: {field} has the negative length {count}.")
        return count

    def text_i32(self, field: str) -> str:
        return self.text(self.length_i32(field), field)

    def bytes_i32(self, field: str) -> bytes:
        return self.take(self.length_i32(field), field)

    def guid(self, field: str) -> uuid.UUID:
        return uuid.UUID(bytes=self.take(16, field))

    def nonzero_guid(self, field: str) -> uuid.UUID:
        raw = self.take(16, field)
        if raw == _ZERO_GUID:
            malformed(f"{self._what}: {field} is the all-zero GUID.")
        return uuid.UUID(bytes=raw)

    def finish(self) -> None:
        if self._pos != self._end:
            malformed(f"{self._what} has {self._end - self._pos} bytes after its last field.")


def u16(value: int) -> bytes:
    return _U16.pack(value)


def u32(value: int) -> bytes:
    return _U32.pack(value)


def i32(value: int) -> bytes:
    return _I32.pack(value)


def i64(value: int) -> bytes:
    return _I64.pack(value)


def text_u16(text: str, what: str) -> bytes:
    """Strict UTF-8 behind a two-byte unsigned length, refusing text longer than 65,535 bytes."""
    data = encode_text(text, what)
    if len(data) > 0xFFFF:
        raise ValueError(f"{what} is {len(data)} bytes of UTF-8, more than the 65,535 its length allows.")
    return _U16.pack(len(data)) + data
