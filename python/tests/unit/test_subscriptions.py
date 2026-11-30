# SPDX-License-Identifier: Apache-2.0
"""Subscriptions, synchronous and asynchronous, against the fake engine.

A subscription is the MQL `SUBSCRIBE` statement it was made with: its notifications arrive in order through iteration
or `get`, the change and dependency kinds with typed keys and the plugin kind with its payload. When the application
ends it, by closing it (which sends `UNSUBSCRIBE`), resetting the session, closing the connection or returning its
lease, it ends quietly and unread notifications are dropped; the server's SubscriptionEnded and a failed connection
are raised after the notifications that arrived before them. A pool's subscription keeps its lease until it ends, and
a subscription whose notifications pile up stops the connection reading until they are taken.
"""

from __future__ import annotations

import asyncio
from collections.abc import Iterator

import pytest

import mnemic
from mnemic import ChangeNotification, ChangeType, MqlType, PluginNotification, SubscriptionKind
from mnemic._client import Notification
from mnemic._statement import require_subscribe
from support.fake_engine import FakeEngine


@pytest.fixture
def engine() -> Iterator[FakeEngine]:
    with FakeEngine() as running:
        yield running


def _paused(connection: mnemic.AsyncConnection) -> bool:
    """Whether the connection stopped reading the socket for a crowded answer or subscription."""
    return connection._paused_for is not None


def _connect(engine: FakeEngine, **options: object) -> mnemic.Connection:
    return mnemic.connect(engine.url, heartbeat_interval=None, **options)  # type: ignore[arg-type]


_BOUND = 8
"""A small bound on unread notifications, so the tests reach it quickly."""


# Synchronous


def test_a_subscription_delivers_its_notifications_in_order_and_unsubscribes_on_close(engine: FakeEngine) -> None:
    with _connect(engine) as connection:
        with connection.subscribe("SUBSCRIBE TO [Shop].[Orders]") as changes:
            assert (changes.id, changes.kind) == ("sub_1", SubscriptionKind.CHANGE)
            assert connection.session_state & mnemic.SessionState.SUBSCRIPTIONS
            connection.execute("PUSH sub_1 3")
            received = [changes.get(timeout=2) for _ in range(3)]
        assert all(isinstance(change, ChangeNotification) for change in received)
        keys = [(change.key, change.key_type, change.change_type) for change in received]  # type: ignore[union-attr]
        assert keys == [(key, MqlType.INT32, ChangeType.INSERT) for key in (1, 2, 3)]
        assert changes.ended
        assert changes.get() is None
        assert list(changes) == []
        assert engine.log.texts()[-1] == "UNSUBSCRIBE @id"
        assert not connection.session_state & mnemic.SessionState.SUBSCRIPTIONS


def test_get_waits_up_to_its_timeout(engine: FakeEngine) -> None:
    with _connect(engine) as connection, connection.subscribe("SUBSCRIBE TO [Shop].[Orders]") as changes:
        with pytest.raises(TimeoutError):
            changes.get(timeout=0.1)
        connection.execute("PUSH sub_1 1")
        notification = changes.get(timeout=2)
        assert isinstance(notification, ChangeNotification)
        assert notification.subscription_id == "sub_1"


def test_the_servers_end_is_raised_after_the_notifications_before_it(engine: FakeEngine) -> None:
    with _connect(engine) as connection:
        changes = connection.subscribe("SUBSCRIBE TO [Shop].[Orders]")
        connection.execute("PUSH sub_1 1")
        connection.execute("END sub_1")
        iterator = iter(changes)
        assert isinstance(next(iterator), ChangeNotification)
        with pytest.raises(mnemic.UserError, match="COLLECTION_NOT_FOUND"):
            next(iterator)
        assert changes.ended
        changes.close()
        assert "UNSUBSCRIBE @id" not in engine.log.texts()


def test_dependency_and_plugin_subscriptions_deliver_their_own_pushes(engine: FakeEngine) -> None:
    with _connect(engine) as connection:
        with connection.subscribe("SUBSCRIBE TO DEPENDENCY [Shop].[Orders] WHERE [Id] = @id", {"id": 1}) as orders:
            assert orders.kind is SubscriptionKind.DEPENDENCY
            connection.execute("PUSH sub_1 1")
            dependency = orders.get(timeout=2)
        assert isinstance(dependency, ChangeNotification)
        assert (dependency.source_collection, dependency.source_key) == ("[Shop].[Products]", 7)
        plugin_id = "0f8c6e2a-5b1d-4a3e-9c7f-2d4b6a8e1c30"
        with connection.subscribe(f"SUBSCRIBE TO PLUGIN '{plugin_id}' CHANNEL 'events'") as events:
            assert events.kind is SubscriptionKind.PLUGIN
            connection.execute("PUSH sub_2 2")
            payloads = [events.get(timeout=2) for _ in range(2)]
        assert all(isinstance(event, PluginNotification) for event in payloads)
        assert [event.payload for event in payloads] == [b"\x01", b"\x02"]  # type: ignore[union-attr]


def test_ending_a_subscription_here_ends_it_quietly_and_drops_what_was_unread(engine: FakeEngine) -> None:
    with _connect(engine) as connection:
        closed = connection.subscribe("SUBSCRIBE TO [Shop].[Orders]")
        connection.execute("PUSH sub_1 2")
        closed.close()
        assert (closed.ended, closed.get(timeout=2)) == (True, None)
        reset = connection.subscribe("SUBSCRIBE TO [Shop].[Orders]")
        connection.execute("PUSH sub_2 2")
        connection.reset()
        assert (reset.ended, reset.get(timeout=2), list(reset)) == (True, None, [])
        dropped = connection.subscribe("SUBSCRIBE TO [Shop].[Orders]")
        connection.execute("PUSH sub_3 1")
    assert (dropped.ended, dropped.get(timeout=2)) == (True, None)


def test_a_failed_connection_is_raised_after_the_notifications_before_it(engine: FakeEngine) -> None:
    with _connect(engine) as connection:
        lost = connection.subscribe("SUBSCRIBE TO [Shop].[Orders]")
        connection.execute("PUSH sub_1 1")
        engine.drop_all()
        assert isinstance(lost.get(timeout=2), ChangeNotification)
        with pytest.raises(mnemic.ConnectionLostError):
            lost.get(timeout=2)


def test_a_statement_that_subscribes_to_nothing_is_refused(engine: FakeEngine) -> None:
    with _connect(engine) as connection, pytest.raises(mnemic.InterfaceError, match="SUBSCRIBE"):
        connection.subscribe("SUBSCRIBE NOTHING")


_ACCEPTED = (
    pytest.param("subscribe TO [Shop].[Orders]", id="lower case"),
    pytest.param(" \t\r\n SuBsCrIbE TO [Shop].[Orders]", id="mixed case after white space"),
    pytest.param("-- a note\rSUBSCRIBE TO [Shop].[Orders]", id="after a line comment a CR ends"),
    pytest.param("-- a note\nsubscribe TO [Shop].[Orders]", id="after a line comment an LF ends"),
    pytest.param("/* a note */ Subscribe TO [Shop].[Orders]", id="after a block comment"),
    pytest.param("/* a /* nested */ note */\r\n--\rSUBSCRIBE TO [Shop].[Orders]", id="after nested comments"),
    pytest.param("SUBSCRIBE\u00e9 TO [Shop].[Orders]", id="a letter beyond ASCII after the keyword, no word character"),
    pytest.param("SUBSCRIBE\u200b TO [Shop].[Orders]", id="a zero-width space after the keyword, no word character"),
    pytest.param("\v\f SUBSCRIBE TO [Shop].[Orders]", id="after a vertical tab and a form feed, which MQL skips"),
)

_REFUSED = (
    pytest.param("SUBSCRIBED TO [Shop].[Orders]", id="a longer word"),
    pytest.param("SUBSCRIBE1 TO [Shop].[Orders]", id="a digit after the keyword"),
    pytest.param("subscribe_x TO [Shop].[Orders]", id="an underscore after the keyword"),
    pytest.param("UNSUBSCRIBE @id", id="UNSUBSCRIBE"),
    pytest.param("unsubscribe @id", id="unsubscribe in lower case"),
    pytest.param("FROM [Shop].[Orders]", id="another statement"),
    pytest.param("", id="empty"),
    pytest.param(" \r\n", id="white space alone"),
    pytest.param("-- SUBSCRIBE TO [Shop].[Orders]", id="inside a line comment"),
    pytest.param("-- note\u2028SUBSCRIBE TO [Shop].[Orders]", id="a line comment U+2028 does not end"),
    pytest.param("/* SUBSCRIBE TO [Shop].[Orders] */", id="inside a block comment"),
    pytest.param("/* /* */ SUBSCRIBE TO [Shop].[Orders]", id="inside a nested block comment never closed"),
    pytest.param("[SUBSCRIBE] TO [Shop].[Orders]", id="a bracketed name"),
    pytest.param("'SUBSCRIBE'", id="a string"),
    pytest.param("@SUBSCRIBE", id="a parameter"),
    pytest.param("\u017fubscribe TO [Shop].[Orders]", id="a long s, which uppercases to S"),
    pytest.param("SUBSCR\u0131BE TO [Shop].[Orders]", id="a dotless i, which uppercases to I"),
    pytest.param("\u200bSUBSCRIBE TO [Shop].[Orders]", id="a zero-width space, which is no white space"),
    pytest.param("\u00a0SUBSCRIBE TO [Shop].[Orders]", id="a no-break space, which MQL does not skip"),
    pytest.param("\u0085SUBSCRIBE TO [Shop].[Orders]", id="a next line, which MQL does not skip"),
    pytest.param("\u2028SUBSCRIBE TO [Shop].[Orders]", id="a line separator, which MQL does not skip"),
    pytest.param("\u3000SUBSCRIBE TO [Shop].[Orders]", id="an ideographic space, which MQL does not skip"),
    pytest.param("-- note\n\u202fSUBSCRIBE TO [Shop].[Orders]", id="a narrow no-break space after a comment"),
    pytest.param("\u001cSUBSCRIBE TO [Shop].[Orders]", id="an information separator, which is no white space"),
)


@pytest.mark.parametrize("statement", _ACCEPTED)
def test_subscribe_takes_the_keyword_in_any_case_past_white_space_and_comments(
    engine: FakeEngine, statement: str
) -> None:
    with _connect(engine) as connection, connection.subscribe(statement) as changes:
        assert changes.kind is SubscriptionKind.CHANGE

    async def run() -> None:
        async with (
            await mnemic.AsyncConnection.connect(engine.url, heartbeat_interval=None) as connection,
            await connection.subscribe(statement) as changes,
        ):
            assert changes.kind is SubscriptionKind.CHANGE

    asyncio.run(run())
    assert engine.log.texts() == [statement, "UNSUBSCRIBE @id"] * 2


@pytest.mark.parametrize("statement", _ACCEPTED)
def test_a_statement_that_begins_with_subscribe_is_a_subscription(statement: str) -> None:
    require_subscribe(statement)


@pytest.mark.parametrize("statement", _REFUSED)
def test_a_statement_that_does_not_begin_with_subscribe_is_refused_before_it_is_sent(statement: str) -> None:
    with pytest.raises(ValueError, match="SUBSCRIBE statement"):
        require_subscribe(statement)


@pytest.mark.parametrize("statement", _REFUSED)
def test_subscribe_refuses_another_statement_before_sending_it_and_before_a_pool_leases(
    engine: FakeEngine, statement: str
) -> None:
    with _connect(engine) as connection, pytest.raises(ValueError, match="SUBSCRIBE statement"):
        connection.subscribe(statement)
    with mnemic.ConnectionPool(engine.url, heartbeat_interval=None) as pool:
        with pytest.raises(ValueError, match="SUBSCRIBE statement"):
            pool.subscribe(statement)
        assert (pool.leased_count, pool.idle_count) == (0, 0)

    async def run() -> None:
        async with await mnemic.AsyncConnection.connect(engine.url, heartbeat_interval=None) as connection:
            with pytest.raises(ValueError, match="SUBSCRIBE statement"):
                await connection.subscribe(statement)
        async with mnemic.AsyncConnectionPool(engine.url, heartbeat_interval=None) as pool:
            with pytest.raises(ValueError, match="SUBSCRIBE statement"):
                await pool.subscribe(statement)
            assert (pool.leased_count, pool.idle_count) == (0, 0)

    asyncio.run(run())
    assert (engine.log.texts(), engine.log.connects) == ([], 2)


def test_a_pools_subscription_keeps_its_lease_until_it_closes(engine: FakeEngine) -> None:
    with mnemic.ConnectionPool(engine.url, heartbeat_interval=None, max_size=1) as pool:
        with pool.subscribe("SUBSCRIBE TO [Shop].[Orders]") as changes:
            assert pool.leased_count == 1
            assert changes.kind is SubscriptionKind.CHANGE
        assert (pool.leased_count, pool.idle_count) == (0, 1)
        with pool.connection() as connection:
            live = connection.subscribe("SUBSCRIBE TO [Shop].[Orders]")
            connection.execute("PUSH sub_1 1")
        assert (live.ended, live.get(timeout=2)) == (True, None)


def test_unread_notifications_are_bounded_by_default_at_1024(engine: FakeEngine) -> None:
    with _connect(engine) as connection:
        assert connection._session.unread_limit == 1024


def test_notifications_piling_up_stop_the_heartbeats_reading(engine: FakeEngine) -> None:
    with (
        _connect(engine, max_unread_notifications=_BOUND) as connection,
        connection.subscribe("SUBSCRIBE TO [Shop].[Orders]") as changes,
    ):
        connection.execute(f"PUSH sub_1 {_BOUND}")
        assert connection._session.backed_up
        changes.get(timeout=2)
        assert not connection._session.backed_up


def test_the_unread_bound_is_a_positive_number(engine: FakeEngine) -> None:
    with pytest.raises(ValueError, match="unread notifications"):
        _connect(engine, max_unread_notifications=0)


# Asynchronous


def test_async_subscription_delivers_and_unsubscribes(engine: FakeEngine) -> None:
    async def run() -> list[Notification | None]:
        async with await mnemic.AsyncConnection.connect(engine.url, heartbeat_interval=None) as connection:
            async with await connection.subscribe("SUBSCRIBE TO [Shop].[Orders]") as changes:
                assert changes.kind is SubscriptionKind.CHANGE
                await connection.execute("PUSH sub_1 2")
                received = [await changes.get(timeout=2) for _ in range(2)]
                with pytest.raises(TimeoutError):
                    await changes.get(timeout=0.1)
            assert await changes.get() is None
            assert [item async for item in changes] == []
            return received

    received = asyncio.run(run())
    assert [change.key if isinstance(change, ChangeNotification) else None for change in received] == [1, 2]
    assert engine.log.texts()[-1] == "UNSUBSCRIBE @id"


def test_async_servers_end_and_pool_lease(engine: FakeEngine) -> None:
    async def run() -> None:
        async with mnemic.AsyncConnectionPool(engine.url, heartbeat_interval=None, max_size=1) as pool:
            leased = await pool.subscribe("SUBSCRIBE TO [Shop].[Orders]")
            assert pool.leased_count == 1
            await leased.aclose()
            assert pool.leased_count == 0
        async with await mnemic.AsyncConnection.connect(engine.url, heartbeat_interval=None) as connection:
            changes = await connection.subscribe("SUBSCRIBE TO [Shop].[Orders]")
            await connection.execute("PUSH sub_1 1")
            await connection.execute("END sub_1")
            iterator = aiter(changes)
            assert isinstance(await anext(iterator), ChangeNotification)
            with pytest.raises(mnemic.UserError, match="COLLECTION_NOT_FOUND"):
                await anext(iterator)

    asyncio.run(run())


def test_async_reset_and_close_end_a_subscription_quietly(engine: FakeEngine) -> None:
    async def run() -> tuple[object, object]:
        async with await mnemic.AsyncConnection.connect(engine.url, heartbeat_interval=None) as connection:
            reset = await connection.subscribe("SUBSCRIBE TO [Shop].[Orders]")
            await connection.execute("PUSH sub_1 1")
            await connection.reset()
            dropped = await connection.subscribe("SUBSCRIBE TO [Shop].[Orders]")
            await connection.execute("PUSH sub_2 1")
        return await reset.get(timeout=2), await dropped.get(timeout=2)

    assert asyncio.run(run()) == (None, None)


def test_async_notifications_piling_up_pause_reading(engine: FakeEngine) -> None:
    async def run() -> None:
        async with await mnemic.AsyncConnection.connect(
            engine.url, heartbeat_interval=None, max_unread_notifications=_BOUND
        ) as connection:
            assert connection._session.unread_limit == _BOUND
            changes = await connection.subscribe("SUBSCRIBE TO [Shop].[Orders]")
            await connection.execute(f"PUSH sub_1 {_BOUND}")
            assert _paused(connection)
            for _ in range(_BOUND - _BOUND // 4 - 1):
                await changes.get(timeout=2)
            assert _paused(connection)
            await changes.get(timeout=2)
            assert not _paused(connection)
            await changes.aclose()

    asyncio.run(run())
