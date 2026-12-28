# SPDX-License-Identifier: Apache-2.0
"""One test for both APIs: `pool_of` makes a blocking pool, or an asyncio one on a loop of its own that is called as if
it blocked, and checks that nothing of it is left once it closed."""

from __future__ import annotations

import asyncio
import contextlib
import inspect
import threading
import time
from collections.abc import Callable, Coroutine, Iterator
from types import TracebackType
from typing import Any, Final, Self
from unittest import mock

import mnemic
from mnemic import _telemetry

KINDS: Final = ("blocking", "asyncio")


def eventually(what: Callable[[], object], seconds: float = 30.0) -> bool:
    """Whether something holds within a while."""
    until = time.monotonic() + seconds
    while not what():
        if time.monotonic() > until:
            return False
        time.sleep(0.002)
    return True


class Loop:
    """An event loop in a thread, and what it complained of."""

    def __init__(self) -> None:
        self.complaints: list[dict[str, Any]] = []
        self._loop = asyncio.new_event_loop()
        self._loop.set_exception_handler(lambda _, context: self.complaints.append(context))
        self._thread = threading.Thread(target=self._loop.run_forever, name="loop-of-a-test", daemon=True)
        self._thread.start()

    def run(self, work: Coroutine[Any, Any, Any]) -> Any:
        return asyncio.run_coroutine_threadsafe(work, self._loop).result(60)

    def tasks(self) -> list[str]:
        """The tasks that have not ended."""

        async def found() -> list[str]:
            return [repr(task) for task in asyncio.all_tasks() if task is not asyncio.current_task()]

        left: list[str] = self.run(found())
        return left

    def close(self) -> None:
        self._loop.call_soon_threadsafe(self._loop.stop)
        self._thread.join(10)
        self._loop.close()


class AsBlocking:
    """An object of the asyncio API, called as its blocking twin is."""

    def __init__(self, loop: Loop, target: Any) -> None:
        self._loop = loop
        self._target = target

    def __getattr__(self, name: str) -> Any:
        if name == "close" and not hasattr(self._target, "close"):
            name = "aclose"
        value = self._loop.run(self._value(name))
        if not callable(value):
            return value

        def call(*args: Any, **options: Any) -> Any:
            if name == "run_transaction":
                args = (self._work(args[0]), *args[1:])
            return self._run(lambda: value(*args, **options))

        return call

    async def _value(self, name: str) -> Any:
        """An attribute, read where nothing changes it meanwhile."""
        return getattr(self._target, name)

    def _run(self, call: Callable[[], Any]) -> Any:
        async def run() -> Any:
            got = call()
            return await got if inspect.isawaitable(got) else got

        got = self._loop.run(run())
        return AsBlocking(self._loop, got) if hasattr(got, "__aenter__") or hasattr(got, "__aiter__") else got

    def _work(self, work: Callable[[Any], Any]) -> Callable[[Any], Any]:
        async def run(transaction: Any) -> Any:
            return await asyncio.to_thread(work, AsBlocking(self._loop, transaction))

        return run

    def __enter__(self) -> Any:
        entered = self._run(self._target.__aenter__)
        return self if isinstance(entered, AsBlocking) and entered._target is self._target else entered

    def __exit__(
        self, kind: type[BaseException] | None, value: BaseException | None, traceback: TracebackType | None
    ) -> None:
        self._run(lambda: self._target.__aexit__(kind, value, traceback))

    def __iter__(self) -> Self:
        return self

    def __next__(self) -> Any:
        try:
            return self._run(self._target.__anext__)
        except StopAsyncIteration:
            raise StopIteration from None


def client_threads() -> list[str]:
    """The threads of the client that run."""
    return [thread.name for thread in threading.enumerate() if thread.name.startswith("mnemic-")]


@contextlib.contextmanager
def pool_of(kind: str, **options: Any) -> Iterator[Any]:
    """A pool of a kind, closed at the end of the block, after which no thread and no task of it is left."""
    with _one_server_in_the_metrics():
        yield from _pool_of(kind, **options)


def _one_server_in_the_metrics() -> contextlib.AbstractContextManager[Any]:
    """The scripted servers count as one in the metrics. Each has a port of its own, and OpenTelemetry keeps at most
    2,000 sets of attributes of a metric, of which the hundreds of groups left none for the tests that read them."""
    real, server = _telemetry._server_attributes, {"server.address": "scripted", "server.port": 1}
    return mock.patch.object(_telemetry, "_server_attributes", lambda address: real(address) | server)


def _pool_of(kind: str, **options: Any) -> Iterator[Any]:
    if kind == "blocking":
        with mnemic.ConnectionPool(**options) as pool:
            yield pool
        assert eventually(lambda: not client_threads()), client_threads()
        return
    loop = Loop()
    try:

        async def make() -> mnemic.AsyncConnectionPool:
            return mnemic.AsyncConnectionPool(**options)

        with AsBlocking(loop, loop.run(make())) as asynchronous:
            yield asynchronous
        assert eventually(lambda: not loop.tasks()), loop.tasks()
        assert not loop.complaints, loop.complaints
        assert not client_threads(), client_threads()
    finally:
        loop.close()
