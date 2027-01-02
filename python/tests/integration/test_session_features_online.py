# SPDX-License-Identifier: Apache-2.0
"""Session parameters at connect, statement answers and a pool's ended connections, against a server."""

from __future__ import annotations

import asyncio

import pytest

import mnemic
from mnemic import SessionParameter, StatementAnswer

pytestmark = pytest.mark.integration

_GIVEN = [SessionParameter("slow_query_threshold", "250ms"), SessionParameter("kit.unknown", "x", optional=True)]


def _shown(connection: mnemic.Connection | mnemic.Lease) -> tuple[object, object]:
    (row,) = connection.query("SHOW slow_query_threshold")
    return row["Value"], row["Source"]


def test_a_pool_returns_to_the_values_its_connect_gave(server_url: str, database: str) -> None:
    with mnemic.ConnectionPool(server_url + database, max_size=1, session_parameters=_GIVEN) as pool:
        for _ in range(2):
            with pool.acquire() as lease:
                assert _shown(lease) == ("250ms", "connect")
                lease.execute("SET slow_query_threshold = '1s'")
                assert _shown(lease) != ("250ms", "connect")


@pytest.mark.parametrize(
    ("parameter", "code"),
    [
        (SessionParameter("kit.unknown", "x"), "UNKNOWN_OBJECT"),
        (SessionParameter("slow_query_threshold", "soon"), "INVALID_VALUE"),
    ],
)
def test_a_required_parameter_the_server_cannot_take_fails_the_connect(
    server_url: str, database: str, parameter: SessionParameter, code: str
) -> None:
    url = server_url + database
    with pytest.raises(mnemic.UserError) as refused:
        mnemic.connect(url, session_parameters=[parameter])
    assert refused.value.code == code
    with pytest.raises(mnemic.UserError) as refused:
        asyncio.run(mnemic.AsyncConnection.connect(url, session_parameters=[parameter]))
    assert refused.value.code == code


def test_every_answer_reaches_the_application(server_url: str, database: str) -> None:
    seen: list[StatementAnswer] = []
    with mnemic.connect(server_url + database, on_statement_answered=seen.append) as connection:
        with connection.transaction() as transaction:
            transaction.execute("SHOW slow_query_threshold")
        with pytest.raises(mnemic.UserError):
            connection.execute("FROM [Shop].[Missing]")
    assert [(answer.mql, answer.succeeded, dict(answer.annotations)) for answer in seen] == [
        ("BEGIN TRANSACTION", True, {}),
        ("SHOW slow_query_threshold", True, {}),
        ("COMMIT", True, {}),
        ("FROM [Shop].[Missing]", False, {}),
    ]


def test_the_pool_never_leases_a_connection_the_server_ended(server_url: str, database: str) -> None:
    """A database reopened under an idle pooled connection ends its session: a transaction function commits on another
    connection, after at most one run that met the end."""
    runs = 0
    with mnemic.ConnectionPool(server_url + database, max_size=1) as pool:
        with pool.acquire() as lease:
            lease.execute("SHOW slow_query_threshold")
        with mnemic.connect(server_url) as server:
            server.execute(f"REOPEN DATABASE [{database}]")

        def work(transaction: mnemic.Transaction) -> None:
            nonlocal runs
            runs += 1
            transaction.execute("SHOW slow_query_threshold")

        pool.run_transaction(work)
        assert 1 <= runs <= 2
        with pool.acquire() as lease:
            lease.execute("SHOW slow_query_threshold")


def test_every_kind_of_work_runs_with_unknown_commit_outcomes_reported(server_url: str, database: str) -> None:
    """The server takes the flags and the named transactions the option sends on each request, and a failure that left
    nothing in doubt is the server's error."""
    url = server_url + database
    insert = "INSERT INTO [Shop].[Items] ([Id]: @id)"

    async def concurrent() -> None:
        async with await mnemic.AsyncConnection.connect(url, report_unknown_commit_outcomes=True) as connection:
            await connection.execute(insert, {"id": 4})
            await connection.run_transaction(lambda transaction: transaction.execute(insert, {"id": 5}))
            await connection.batch([(insert, {"id": 6})])

    with mnemic.connect(url, report_unknown_commit_outcomes=True) as connection:
        connection.execute("BEGIN MIGRATION 0")
        connection.execute("CREATE COLLECTION [Shop].[Items] WITH SCHEMA ([Id] INT32 PRIMARY KEY)")
        connection.execute("COMMIT MIGRATION")
        connection.execute(insert, {"id": 1})
        connection.run_transaction(lambda transaction: transaction.execute(insert, {"id": 2}))
        connection.batch([(insert, {"id": 3})])
        with pytest.raises(mnemic.MnemicError) as refused:
            connection.execute(insert, {"id": 1})
        assert isinstance(refused.value, mnemic.ServerError)
        assert refused.value.code == "UNIQUE_VIOLATION"
        assert not isinstance(refused.value, mnemic.TransactionOutcomeUnknownError)
        asyncio.run(concurrent())
        rows = connection.query("FROM [Shop].[Items] ORDER BY [Id] SELECT [Id]")
        assert [row["Id"] for row in rows] == [1, 2, 3, 4, 5, 6]
