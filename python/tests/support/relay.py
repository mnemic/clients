# SPDX-License-Identifier: Apache-2.0
"""A relay on loopback in front of the scripted servers, as a balancer, a forwarded port or a floating address is: it
leads each new connection to the port `target` names then, may leave one unanswered, and may carry what the client sends
slowly."""

from __future__ import annotations

import contextlib
import socket
import threading
import time
from types import TracebackType
from typing import Self

_CHUNK = 1 << 14


class Relay:
    def __init__(self, target: int) -> None:
        self.target = target
        """The port a new connection is led to."""
        self.holds = False
        """Whether a new connection is accepted and carried nowhere, as by a server too busy to read."""
        self.bytes_per_second = 0
        """How much it carries to the server, 0 for no bound."""
        self.stalls = False
        """Whether it carries nothing more to the server, and takes nothing more from the client."""
        self.accepted = 0
        self._held: list[socket.socket] = []
        self._sockets: list[socket.socket] = []
        self._listener = socket.create_server(("127.0.0.1", 0))
        # A slow network holds little itself: what it has not carried yet waits with the sender.
        self._listener.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, _CHUNK)
        self.port: int = self._listener.getsockname()[1]
        threading.Thread(target=self._accept, name="relay", daemon=True).start()

    def _accept(self) -> None:
        while True:
            try:
                client, _ = self._listener.accept()
            except OSError:
                return
            self._sockets.append(client)
            self.accepted += 1
            if self.holds:
                self._held.append(client)
                continue
            with contextlib.suppress(OSError):  # the relay may be closed meanwhile
                server = socket.create_connection(("127.0.0.1", self.target))
                self._sockets.append(server)
                for source, sink, up in ((client, server, True), (server, client, False)):
                    source.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                    threading.Thread(target=self._carry, args=(source, sink, up), name="relay", daemon=True).start()

    def let_go(self) -> None:
        """Close the connections that are carried nowhere, and lead the next ones to the server."""
        self.holds = False
        for client in self._held:
            client.shutdown(socket.SHUT_RDWR)

    def _carry(self, source: socket.socket, sink: socket.socket, up: bool) -> None:
        with contextlib.suppress(OSError):
            while data := source.recv(_CHUNK):
                while up and self.stalls:
                    time.sleep(0.01)
                sink.sendall(data)
                if up and self.bytes_per_second:
                    time.sleep(len(data) / self.bytes_per_second)
        for end in (source, sink):
            with contextlib.suppress(OSError):
                end.shutdown(socket.SHUT_RDWR)

    def close(self) -> None:
        self.stalls = False
        with contextlib.suppress(OSError):
            self._listener.shutdown(socket.SHUT_RDWR)
        self._listener.close()
        for end in self._sockets:
            with contextlib.suppress(OSError):
                end.shutdown(socket.SHUT_RDWR)
            end.close()

    def __enter__(self) -> Self:
        return self

    def __exit__(
        self, kind: type[BaseException] | None, value: BaseException | None, traceback: TracebackType | None
    ) -> None:
        self.close()
