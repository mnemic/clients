# SPDX-License-Identifier: Apache-2.0
"""A scripted server on a loopback socket, for testing the transports without a Mnemic server."""

from __future__ import annotations

import socket
import struct
import threading
from collections.abc import Callable
from types import TracebackType
from typing import Self


class Peer:
    """The server's end of one connection: read the client's frames, write the script's bytes."""

    def __init__(self, sock: socket.socket) -> None:
        self._sock = sock
        self._buffer = b""

    def _read(self, count: int) -> bytes:
        while len(self._buffer) < count:
            data = self._sock.recv(65536)
            if not data:
                raise EOFError
            self._buffer += data
        data, self._buffer = self._buffer[:count], self._buffer[count:]
        return data

    def frame(self) -> tuple[int, bytes]:
        (length,) = struct.unpack("<i", self._read(4))
        body = self._read(length)
        return body[0], body[1:]

    def request_id(self) -> int:
        """Read a frame and return the request identifier its body starts with."""
        _, body = self.frame()
        return int(struct.unpack_from("<I", body)[0])

    def send(self, *frames: bytes) -> None:
        self._sock.sendall(b"".join(frames))

    def listen(self) -> None:
        """Read what the client sends without ever answering, until it closes its side."""
        try:
            while self._sock.recv(65536):
                pass
        except OSError:
            pass

    def end(self) -> None:
        """End the server's stream, then wait for the client to close its side."""
        self._sock.shutdown(socket.SHUT_WR)
        try:
            while self._sock.recv(65536):
                pass
        except OSError:
            pass


class FakeServer:
    """Accepts one connection on loopback and runs a script on it in a thread."""

    def __init__(self, script: Callable[[Peer], None]) -> None:
        self._listener = socket.create_server(("127.0.0.1", 0))
        self.port = self._listener.getsockname()[1]
        self.error: BaseException | None = None
        self._thread = threading.Thread(target=self._serve, args=(script,), daemon=True)
        self._thread.start()

    @property
    def url(self) -> str:
        return f"tcp://app:secret@127.0.0.1:{self.port}/shop"

    def _serve(self, script: Callable[[Peer], None]) -> None:
        try:
            connection, _ = self._listener.accept()
            with connection:
                script(Peer(connection))
        except EOFError:
            pass
        except BaseException as error:  # the test reads it back
            self.error = error
        finally:
            self._listener.close()

    def __enter__(self) -> Self:
        return self

    def __exit__(
        self, kind: type[BaseException] | None, value: BaseException | None, traceback: TracebackType | None
    ) -> None:
        self._thread.join(10)
        if self.error is not None:
            raise self.error
