# SPDX-License-Identifier: Apache-2.0
"""A live server: authentication and database refusals, TLS by fingerprint, exact parameters through the server,
t-string values where the scanner places them, answers of every kind, and a large result streamed without being held
whole."""

from __future__ import annotations

import array
import asyncio
import concurrent.futures
import datetime as dt
import decimal
import hashlib
import socket
import ssl
import sys
import time
import tracemalloc
import urllib.parse
import uuid

import pytest

import mnemic
from mnemic._certificate import certificate_fingerprint
from support.kit import same
from support.server import unique_name, with_database

# Connecting


def test_wrong_password_is_refused(server_url: str) -> None:
    with pytest.raises(mnemic.UserError) as refused:
        mnemic.connect(server_url, password="not-the-password")
    assert refused.value.code == "AUTHENTICATION_FAILED"


def test_missing_database_is_refused_to_a_user_who_cannot_create_it(server_url: str) -> None:
    user = unique_name("py_user")
    password = "py-User-Password-" + uuid.uuid4().hex
    with mnemic.connect(server_url) as server:
        server.execute(f"CREATE USER [{user}] WITH PASSWORD @password", {"password": password})
    try:
        with pytest.raises(mnemic.UserError) as refused:
            mnemic.connect(with_database(server_url, unique_name("py_missing")), user=user, password=password)
        assert refused.value.code == "INSUFFICIENT_PRIVILEGE"
    finally:
        with mnemic.connect(server_url) as server:
            server.execute(f"DROP USER [{user}]")


def test_server_level_connection_refuses_a_query(server_url: str) -> None:
    with mnemic.connect(server_url) as server:
        assert server.db_name == ""
        with pytest.raises(mnemic.UserError) as refused:
            server.query("FROM SERIES 1 TO 3 [s]")
        assert refused.value.code == "NO_DATABASE_SELECTED"
        assert server.ping(10) >= 0


def _presented_certificate(tls_url: str) -> bytes:
    """The DER certificate the TLS server presents, read without trusting it."""
    address = urllib.parse.urlsplit(tls_url)
    probe = ssl.create_default_context()
    probe.check_hostname = False
    probe.verify_mode = ssl.CERT_NONE
    host = address.hostname or "localhost"
    with (
        socket.create_connection((host, address.port or 5150), timeout=10) as raw,
        probe.wrap_socket(raw, server_hostname=host) as wrapped,
    ):
        certificate = wrapped.getpeercert(binary_form=True)
    assert certificate is not None
    return certificate


def _connects(url: str, tls: mnemic.TlsOptions | None = None) -> None:
    """A connection to `url` opens and answers a ping through both APIs and a pool's lease."""
    with mnemic.connect(url, tls=tls) as server:
        assert server.server_version
        assert server.ping(10) >= 0
    with mnemic.ConnectionPool(url, tls=tls, max_size=1) as pool, pool.connection() as lease:
        assert lease.ping(10) >= 0

    async def run() -> None:
        async with await mnemic.AsyncConnection.connect(url, tls=tls) as connection:
            async with asyncio.timeout(10):
                assert await connection.ping() >= 0

    asyncio.run(run())


def _refused(url: str, tls: mnemic.TlsOptions | None, match: str) -> None:
    """A connection to `url` is refused with `ConnectionFailedError` through both APIs."""
    with pytest.raises(mnemic.ConnectionFailedError, match=match):
        mnemic.connect(url, tls=tls)

    async def run() -> None:
        with pytest.raises(mnemic.ConnectionFailedError, match=match):
            await mnemic.AsyncConnection.connect(url, tls=tls)

    asyncio.run(run())


def test_tls_logged_fingerprint_is_the_hash_of_the_presented_key(tls_url: str, tls_fingerprint: str) -> None:
    """The client's walk of the certificate the server presents finds the fingerprint the server logged."""
    assert certificate_fingerprint(_presented_certificate(tls_url)).hex().upper() == tls_fingerprint.upper()


def test_tls_with_the_right_fingerprint(tls_url: str, tls_fingerprint: str) -> None:
    _connects(tls_url, mnemic.TlsOptions(fingerprint=tls_fingerprint))


def test_tls_with_the_fingerprint_in_the_url(tls_url: str, tls_fingerprint: str) -> None:
    url = f"{with_database(tls_url, '')}?fingerprint={tls_fingerprint}"
    _connects(url)
    spelled = ":".join(tls_fingerprint[index : index + 2] for index in range(0, 64, 2)).lower()
    _connects(url, mnemic.TlsOptions(fingerprint=spelled, handshake_timeout=5.0))


def test_tls_with_a_wrong_fingerprint_is_refused(tls_url: str) -> None:
    _refused(tls_url, mnemic.TlsOptions(fingerprint="00" * 32), "does not match")
    _refused(f"{with_database(tls_url, '')}?fingerprint={'00' * 32}", None, "does not match")


def test_tls_with_the_hash_of_the_whole_certificate_is_refused(tls_url: str) -> None:
    """The SHA-256 of the whole certificate changes with every certificate the server is issued and names no key, so
    the client refuses it as a fingerprint."""
    whole = hashlib.sha256(_presented_certificate(tls_url)).hexdigest()
    _refused(tls_url, mnemic.TlsOptions(fingerprint=whole), "does not match")


def test_self_signed_certificate_is_refused_without_a_fingerprint(tls_url: str) -> None:
    with pytest.raises(mnemic.ConnectionFailedError) as refused:
        mnemic.connect(tls_url)
    assert isinstance(refused.value.__cause__, ssl.SSLCertVerificationError)


def test_tls_database_round_trip(tls_url: str, tls_fingerprint: str) -> None:
    options = mnemic.TlsOptions(fingerprint=tls_fingerprint)
    db_name = unique_name("py_tls")
    with mnemic.connect(tls_url, tls=options) as server:
        server.execute(f"CREATE DATABASE [{db_name}]")
    try:
        with mnemic.connect(with_database(tls_url, db_name), tls=options) as connection:
            assert sum(1 for _ in connection.query("FROM SERIES 1 TO 20001 [s] SELECT [Value]")) == 20_000
    finally:
        with mnemic.connect(tls_url, tls=options) as server:
            server.execute(f"DROP DATABASE [{db_name}]")


# Values through the server

VALUES = [
    True,
    -(2**63),
    2**63 - 1,
    0.1,
    -0.0,
    float("inf"),
    decimal.Decimal("1.00"),
    decimal.Decimal("-79228162514264337593543950335"),
    "åäö 日本語 \U0001f600",
    "",
    b"\x00\xff",
    uuid.UUID("0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13"),
    mnemic.DateTime.fromisoformat("2024-06-15T10:30:45.1234567+02:00"),
    dt.date(2024, 2, 29),
    mnemic.TimeOnly.fromisoformat("12:34:56.7890123"),
    mnemic.Typed(mnemic.MqlType.INT8, -128),
    mnemic.Typed(mnemic.MqlType.INT16, 32767),
    mnemic.Typed(mnemic.MqlType.INT32, -7),
]


@pytest.mark.parametrize("value", VALUES, ids=[f"{type(value).__name__}-{index}" for index, value in enumerate(VALUES)])
def test_parameter_comes_back_exactly(value: object, server_url: str, database: str) -> None:
    with mnemic.connect(with_database(server_url, database)) as connection:
        rows = list(connection.query("FROM SERIES 1 TO 2 [s] SELECT @v AS [V]", {"v": value}))
    expected = value.value if isinstance(value, mnemic.Typed) else value
    assert len(rows) == 1
    returned = rows[0]["V"]
    assert same(returned, expected), (returned, expected)
    if isinstance(expected, mnemic.DateTime):
        assert isinstance(returned, mnemic.DateTime)
        assert returned.same_as(expected)


def test_vector_parameter_is_stored_exactly(server_url: str, database: str) -> None:
    vector = array.array("f", [1.5, -0.25, 3.4028234663852886e38])
    with mnemic.connect(with_database(server_url, database)) as connection:
        connection.execute("BEGIN MIGRATION 0")
        connection.execute("CREATE COLLECTION [V].[Items] WITH SCHEMA ([Id] INT32 PRIMARY KEY, [E] VECTOR(3))")
        connection.execute("COMMIT MIGRATION")
        connection.execute("INSERT INTO [V].[Items] ([Id]: 1, [E]: @e)", {"e": vector})
        rows = list(connection.query("FROM [V].[Items] SELECT [E]"))
    assert same(rows[0]["E"], vector)


def test_an_array_of_pinned_arrays_comes_back_through_both_apis(server_url: str, database: str) -> None:
    url = with_database(server_url, database)
    statement = "FROM [P].[Orders] GROUP BY [G] SELECT COLLECT_ARRAY([Pins] ORDER BY [Id]) AS [All]"
    expected = [[mnemic.PinnedReference(1, 1), mnemic.PinnedReference(2, 1)], []]
    with mnemic.connect(url) as connection:
        connection.execute("BEGIN MIGRATION 0")
        connection.execute("CREATE COLLECTION [P].[Items] (Temporal: TRUE) WITH SCHEMA ([Id] INT32 PRIMARY KEY)")
        connection.execute(
            "CREATE COLLECTION [P].[Orders] WITH SCHEMA "
            "([Id] INT32 PRIMARY KEY, [G] INT32, [Pins] ARRAY INT32 PINNED REFERENCES [P].[Items])"
        )
        connection.execute("COMMIT MIGRATION")
        connection.execute("INSERT INTO [P].[Items] (([Id]: 1), ([Id]: 2))")
        connection.execute(
            "INSERT INTO [P].[Orders] "
            "(([Id]: 1, [G]: 1, [Pins]: [PIN(1, 1), PIN(2, 1)]), ([Id]: 2, [G]: 1, [Pins]: []))"
        )
        (row,) = connection.query(statement)
    assert row["All"] == expected

    async def run() -> list[object]:
        async with await mnemic.AsyncConnection.connect(url) as connection:
            rows = await connection.query(statement)
            return [row["All"] async for row in rows]

    assert asyncio.run(run()) == [expected]


if sys.version_info >= (3, 14):
    from string.templatelib import Interpolation, Template

    def test_template_values_stand_in_arrays_and_after_names_holding_brackets(server_url: str, database: str) -> None:
        """The server reads each `[` of a t-string's text as the scanner did: arrays after `:` and after an array
        edit's verb hold the values, and names holding `'` and a doubled `]` hide none of them."""
        first, second, third, key = "a", "b", "c", 1
        collection = "[Sales [EU]]].[a]]b]"
        with mnemic.connect(with_database(server_url, database)) as connection:
            connection.execute("BEGIN MIGRATION 0")
            connection.execute(
                f"CREATE COLLECTION {collection} WITH SCHEMA ([Id] INT32 PRIMARY KEY, [O'Brien] ARRAY STRING)"
            )
            connection.execute("COMMIT MIGRATION")
            inserted = Template(
                f"INSERT INTO {collection} ([Id]: ",
                Interpolation(key, "key"),
                ", [O'Brien]: [",
                Interpolation(first, "first"),
                ", ",
                Interpolation(second, "second"),
                "])",
            )
            connection.execute(inserted)
            edited = Template(
                f"UPDATE {collection} SET (ALTER [O'Brien] (APPEND [",
                Interpolation(third, "third"),
                "], INSERT [",
                Interpolation(third, "third"),
                "] AT 0)) WHERE [Id] = ",
                Interpolation(key, "key"),
            )
            connection.execute(edited)
            read = Template(f"FROM {collection} [t] WHERE [t].[Id] = ", Interpolation(key, "key"), " SELECT [O'Brien]")
            (row,) = connection.query(read)
        assert row["O'Brien"] == ["c", "a", "b", "c"]


# Answers of every kind


def test_answers_of_every_kind(server_url: str, database: str) -> None:
    with mnemic.connect(with_database(server_url, database)) as connection:
        assert connection.execute("BEGIN MIGRATION 0").session_state is mnemic.SessionState.MIGRATION
        connection.execute("CREATE COLLECTION [T].[Items] WITH SCHEMA ([Id] INT32 PRIMARY KEY, [Name] STRING)")
        done = connection.execute("COMMIT MIGRATION")
        assert done.kind is mnemic.OutcomeKind.DONE
        # SchemaChanged arrives in no defined order against the session's own answers: read on until it does.
        for _ in range(50):
            if connection.schema_level == 1:
                break
            connection.ping(10)
        assert connection.schema_level == 1
        inserted = connection.execute("INSERT INTO [T].[Items] (([Id]: 1, [Name]: 'a'), ([Id]: 2, [Name]: 'b'))")
        assert (inserted.kind, inserted.affected_count) == (mnemic.OutcomeKind.AFFECTED, 2)
        nothing = connection.execute("DELETE FROM [T].[Items] WHERE [Id] = 99")
        assert (nothing.kind, nothing.affected_count) == (mnemic.OutcomeKind.AFFECTED, 0)
        began = connection.execute("BEGIN TRANSACTION")
        assert began.tx_id is not None
        states = [connection.session_state]
        returned = connection.execute("UPDATE [T].[Items] SET ([Name]: 'c') WHERE [Id] = 1 RETURNING [Id]")
        assert (returned.kind, returned.row_count, returned.statement_outcome) == (mnemic.OutcomeKind.ROWS, 1, True)
        connection.execute("ROLLBACK")
        states.append(connection.session_state)
        assert states == [mnemic.SessionState.TRANSACTION, mnemic.SessionState.NONE]
        with pytest.raises(mnemic.UserError) as refused:
            connection.query("FROM [T].[Missing]")
        assert refused.value.code == "COLLECTION_NOT_FOUND"
        with connection.query("FROM [T].[Items] ORDER BY [Id] SELECT [Id], [Name]") as rows:
            assert rows.columns == ("Id", "Name")
            assert [row.as_dict() for row in rows] == [{"Id": 1, "Name": "a"}, {"Id": 2, "Name": "b"}]


def test_closing_rows_early_cancels_and_the_connection_continues(server_url: str, database: str) -> None:
    with mnemic.connect(with_database(server_url, database)) as connection:
        with connection.query("FROM SERIES 1 TO 1000001 [s] SELECT [Value]") as rows:
            assert next(rows)["Value"] == 1
        assert connection.execute("FROM SERIES 1 TO 4 [s] SELECT [Value]").row_count == 3


# Streaming

_LARGE = "FROM SERIES 1 TO 1000001 [s] SELECT [Value], CONCAT('row ', CAST([Value] AS STRING)) AS [Text]"
_ROWS = 1_000_000
_PEAK = 64 * 1024 * 1024
"""Bytes of Python objects the client may hold while streaming the rows; holding them all would take far more."""


def test_large_result_is_streamed_synchronously(server_url: str, database: str) -> None:
    with mnemic.connect(with_database(server_url, database)) as connection:
        tracemalloc.start()
        try:
            count = 0
            buffered = 0
            with connection.query(_LARGE) as rows:
                for row in rows:
                    count += 1
                    if count % 50_000 == 0:
                        buffered = max(buffered, len(rows._answer.events))
                        assert row["Value"] == count
            _, peak = tracemalloc.get_traced_memory()
        finally:
            tracemalloc.stop()
    assert count == _ROWS
    assert buffered < 50_000
    assert peak < _PEAK


def test_large_result_is_streamed_asynchronously_to_a_slow_reader(server_url: str, database: str) -> None:
    async def run() -> tuple[int, int, int]:
        async with await mnemic.AsyncConnection.connect(with_database(server_url, database)) as connection:
            count = 0
            buffered = 0
            async with await connection.query(_LARGE) as rows:
                async for row in rows:
                    count += 1
                    if count % 100_000 == 0:
                        await asyncio.sleep(0.05)
                        buffered = max(buffered, len(rows._answer.events))
                        assert row["Value"] == count
            _, peak = tracemalloc.get_traced_memory()
            return count, buffered, peak

    tracemalloc.start()
    try:
        count, buffered, peak = asyncio.run(run())
    finally:
        tracemalloc.stop()
    assert count == _ROWS
    assert buffered < 50_000
    assert peak < _PEAK


# Sharing a connection, the heartbeat and the end of a session


def test_threads_share_a_connection(server_url: str, database: str) -> None:
    with mnemic.connect(with_database(server_url, database)) as connection:

        def work(index: int) -> list[int]:
            return [
                sum(row["Value"] for row in connection.query(f"FROM SERIES 1 TO {index + 2} [s] SELECT [Value]"))
                for _ in range(10)
            ]

        with concurrent.futures.ThreadPoolExecutor(8) as pool:
            results = list(pool.map(work, range(16)))
    assert results == [[sum(range(1, index + 2))] * 10 for index in range(16)]


def test_tasks_share_a_connection(server_url: str, database: str) -> None:
    async def run() -> list[int | None]:
        async with await mnemic.AsyncConnection.connect(with_database(server_url, database)) as connection:
            outcomes = await asyncio.gather(
                *(connection.execute(f"FROM SERIES 1 TO {index + 2} [s] SELECT [Value]") for index in range(200))
            )
            return [outcome.row_count for outcome in outcomes]

    assert asyncio.run(run()) == [index + 1 for index in range(200)]


def test_heartbeat_keeps_an_idle_connection(server_url: str, database: str) -> None:
    with mnemic.connect(with_database(server_url, database), heartbeat_interval=1.0) as connection:
        time.sleep(3.5)
        assert connection._session._ping_counter >= 1
        assert connection.execute("FROM SERIES 1 TO 3 [s] SELECT [Value]").row_count == 2

    async def run() -> int:
        async with await mnemic.AsyncConnection.connect(
            with_database(server_url, database), heartbeat_interval=1.0
        ) as connection:
            await asyncio.sleep(3.5)
            assert (await connection.execute("FROM SERIES 1 TO 3 [s] SELECT [Value]")).row_count == 2
            return connection._session._ping_counter

    assert asyncio.run(run()) >= 1


def test_dropping_the_database_terminates_its_sessions(server_url: str) -> None:
    db_name = unique_name("py_drop")
    with mnemic.connect(server_url) as server:
        server.execute(f"CREATE DATABASE [{db_name}]")
        bound = mnemic.connect(with_database(server_url, db_name), heartbeat_interval=None)
        try:
            server.execute(f"DROP DATABASE [{db_name}]")
            with pytest.raises(mnemic.SessionTerminatedError) as terminated:
                bound.execute("FROM SERIES 1 TO 3 [s]")
            assert terminated.value.code == "SESSION_TERMINATED"
            with pytest.raises(mnemic.SessionTerminatedError):
                bound.execute("FROM SERIES 1 TO 3 [s]")
            assert bound.closed
        finally:
            bound.close()
