# SPDX-License-Identifier: Apache-2.0
"""Subscriptions against the live server: collection, document, predicate and dependency subscriptions deliver the
changes other connections commit, with typed keys; a dropped collection ends its subscription with
`User / COLLECTION_NOT_FOUND`; a reset ends the session's subscriptions quietly; and closing one unsubscribes it."""

from __future__ import annotations

import asyncio

import pytest

import mnemic
from mnemic import ChangeNotification, ChangeType, MqlType, SubscriptionKind
from support.server import with_database

_SCHEMA = (
    "BEGIN MIGRATION 0",
    "CREATE COLLECTION [Shop].[Products] WITH SCHEMA ([Sku] STRING PRIMARY KEY, [Name] STRING NOT NULL)",
    "CREATE COLLECTION [Shop].[Orders] WITH SCHEMA ([Id] INT32 PRIMARY KEY, [Sku] STRING REFERENCES [Shop].[Products], "
    "[Qty] INT32 NOT NULL)",
    "COMMIT MIGRATION",
    "INSERT INTO [Shop].[Products] ([Sku]: 'ELE-2001', [Name]: 'Aurora headphones')",
)


@pytest.fixture
def shop(server_url: str, database: str) -> str:
    """A database holding `[Shop].[Products]` and `[Shop].[Orders]`, whose orders reference products."""
    url = with_database(server_url, database)
    with mnemic.connect(url) as connection:
        for statement in _SCHEMA:
            connection.execute(statement)
    return url


def _change(subscription: mnemic.Subscription) -> ChangeNotification:
    change = subscription.get(timeout=10)
    assert isinstance(change, ChangeNotification)
    return change


def test_a_collection_subscription_delivers_other_connections_changes(shop: str) -> None:
    with mnemic.connect(shop) as watcher, mnemic.connect(shop) as writer:
        with watcher.subscribe("SUBSCRIBE TO [Shop].[Orders]") as orders:
            assert orders.kind is SubscriptionKind.CHANGE
            writer.execute("INSERT INTO [Shop].[Orders] ([Id]: 1, [Sku]: 'ELE-2001', [Qty]: 2)")
            writer.execute("UPDATE [Shop].[Orders] SET ([Qty]: 3) WHERE [Id] = 1")
            first, second = _change(orders), _change(orders)
        assert (first.collection, first.key, first.key_type, first.change_type) == (
            "[Shop].[Orders]",
            1,
            MqlType.INT32,
            ChangeType.INSERT,
        )
        assert second.change_type is ChangeType.UPDATE
        writer.execute("INSERT INTO [Shop].[Orders] ([Id]: 2, [Sku]: 'ELE-2001', [Qty]: 1)")
        assert orders.get(timeout=1) is None


def test_document_and_predicate_subscriptions_deliver_only_what_they_name(shop: str) -> None:
    with mnemic.connect(shop) as watcher, mnemic.connect(shop) as writer:
        one = watcher.subscribe("SUBSCRIBE TO [Shop].[Orders] WHERE [Id] = @id", {"id": 2})
        large = watcher.subscribe("SUBSCRIBE TO [Shop].[Orders] WHERE [Qty] >= @minimum", {"minimum": 10})
        writer.execute("INSERT INTO [Shop].[Orders] (([Id]: 1, [Qty]: 50), ([Id]: 2, [Qty]: 1))")
        assert _change(one).key == 2
        assert _change(large).key == 1
        with pytest.raises(TimeoutError):
            one.get(timeout=0.5)
        one.close()
        large.close()


def test_a_dependency_subscription_names_the_referenced_document_that_changed(shop: str) -> None:
    with mnemic.connect(shop) as watcher, mnemic.connect(shop) as writer:
        writer.execute("INSERT INTO [Shop].[Orders] ([Id]: 1, [Sku]: 'ELE-2001', [Qty]: 2)")
        with watcher.subscribe("SUBSCRIBE TO DEPENDENCY [Shop].[Orders] WHERE [Id] = @id", {"id": 1}) as order:
            assert order.kind is SubscriptionKind.DEPENDENCY
            writer.execute("UPDATE [Shop].[Products] SET ([Name]: 'Aurora II') WHERE [Sku] = 'ELE-2001'")
            change = _change(order)
        assert (change.collection, change.key) == ("[Shop].[Orders]", 1)
        assert (change.source_collection, change.source_key, change.source_key_type) == (
            "[Shop].[Products]",
            "ELE-2001",
            MqlType.STRING,
        )


def test_a_dropped_collection_ends_its_subscription(shop: str) -> None:
    with mnemic.connect(shop) as watcher, mnemic.connect(shop) as writer:
        orders = watcher.subscribe("SUBSCRIBE TO [Shop].[Orders]")
        writer.execute("BEGIN MIGRATION 1")
        writer.execute("DROP COLLECTION [Shop].[Orders]")
        writer.execute("COMMIT MIGRATION")
        with pytest.raises(mnemic.UserError, match="COLLECTION_NOT_FOUND"):
            orders.get(timeout=10)
        assert orders.ended
        orders.close()
        # The session state comes with the next answer: the ended subscription is no longer held.
        watcher.execute("FROM [Shop].[Products] SELECT [Sku]")
        assert not watcher.session_state & mnemic.SessionState.SUBSCRIPTIONS


def test_a_reset_ends_the_sessions_subscriptions(shop: str) -> None:
    with mnemic.connect(shop) as watcher:
        orders = watcher.subscribe("SUBSCRIBE TO [Shop].[Orders]")
        watcher.reset()
        assert (orders.ended, orders.get(timeout=5)) == (True, None)


def test_subscribe_takes_its_keyword_in_any_case_past_comments_and_refuses_other_words_unsent(shop: str) -> None:
    with mnemic.connect(shop) as watcher, mnemic.connect(shop) as writer:
        statement = "/* a /* nested */ note */ -- and a line\r  subscribe TO [Shop].[Orders]"
        with watcher.subscribe(statement) as orders:
            assert orders.kind is SubscriptionKind.CHANGE
            writer.execute("INSERT INTO [Shop].[Orders] ([Id]: 9, [Sku]: 'ELE-2001', [Qty]: 1)")
            assert _change(orders).key == 9
        for refused in ("SUBSCRIBED TO [Shop].[Orders]", "SUBSCRIBE1 TO [Shop].[Orders]", "UNSUBSCRIBE @id"):
            with pytest.raises(ValueError, match="SUBSCRIBE statement"):
                watcher.subscribe(refused, {"id": orders.id})
        assert not watcher.session_state & mnemic.SessionState.SUBSCRIPTIONS
        assert watcher.ping() >= 0


@pytest.mark.parametrize("space", ["\u00a0", "\u0085", "\u2028", "\u3000"])
def test_a_statement_that_begins_with_white_space_mql_does_not_skip_begins_with_no_word(shop: str, space: str) -> None:
    """The client reads a statement's first word past the six characters MQL skips and no other, as the server does:
    the server refuses a statement that begins with any other white space, and `subscribe` refuses it unsent."""
    with mnemic.connect(shop) as connection:
        with pytest.raises(ValueError, match="begins with no word"):
            connection.subscribe(space + "SUBSCRIBE TO [Shop].[Orders]")
        with pytest.raises(mnemic.UserError) as refused:
            connection.execute(space + "FROM [Shop].[Orders]")
        assert refused.value.code == "SYNTAX_ERROR"
        with connection.subscribe(" \t\n\v\f\rSUBSCRIBE TO [Shop].[Orders]") as orders:
            assert orders.kind is SubscriptionKind.CHANGE


def test_an_async_subscription_delivers_changes(shop: str) -> None:
    async def run() -> ChangeNotification:
        async with (
            await mnemic.AsyncConnection.connect(shop) as watcher,
            await mnemic.AsyncConnection.connect(shop) as writer,
        ):
            async with await watcher.subscribe("SUBSCRIBE TO [Shop].[Orders]") as orders:
                await writer.execute("INSERT INTO [Shop].[Orders] ([Id]: 7, [Sku]: 'ELE-2001', [Qty]: 2)")
                change = await orders.get(timeout=10)
            assert isinstance(change, ChangeNotification)
            return change

    assert asyncio.run(run()).key == 7
