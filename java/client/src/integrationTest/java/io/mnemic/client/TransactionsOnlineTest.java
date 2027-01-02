// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.testing.Servers;
import java.time.Duration;
import java.util.List;
import java.util.concurrent.atomic.AtomicInteger;
import org.junit.jupiter.api.AfterAll;
import org.junit.jupiter.api.BeforeAll;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.TestInstance;

/**
 * Pools, transaction functions and batches against a live server: a lease reset before it serves again, real write
 * conflicts run again by the retry rules, and batches that commit everything or nothing.
 */
@TestInstance(TestInstance.Lifecycle.PER_CLASS)
class TransactionsOnlineTest {
    private final String database = Servers.unique("java_tx");

    @BeforeAll
    void createTheCollections() {
        Servers.createDatabase(database);
        try (Connection connection = Servers.database(database)) {
            connection.execute("BEGIN MIGRATION 0");
            connection.execute("CREATE COLLECTION [Java].[Counters] WITH SCHEMA ([Id] INT32 PRIMARY KEY, [N] INT32)");
            connection.execute("CREATE COLLECTION [Java].[Items] WITH SCHEMA ([Id] INT32 PRIMARY KEY, [Name] STRING)");
            connection.execute("COMMIT MIGRATION");
        }
    }

    @AfterAll
    void dropTheDatabase() {
        Servers.dropDatabase(database);
    }

    private String url() {
        return Servers.withDatabase(Servers.plain(), database);
    }

    private static int counter(Connection connection, int id) {
        try (Rows rows = connection.query(Statement.builder()
                .text("FROM [Java].[Counters] WHERE [Id] = ")
                .value(id)
                .text(" SELECT [N]")
                .build())) {
            return rows.iterator().next().get("N", Integer.class);
        }
    }

    @Test
    void aLeaseWhoseSessionChangedIsResetAndProbedBeforeItServesAgain() {
        try (ConnectionPool pool = Mnemic.pool(
                url(), PoolOptions.builder().healthCheckBypass(Duration.ZERO).build())) {
            try (Connection lease = pool.acquire()) {
                lease.execute("SET STATEMENT TIMEOUT '30s'");
                assertTrue(lease.sessionState().holdsSettings());
            }
            try (Connection lease = pool.acquire()) {
                assertTrue(lease.sessionState().isEmpty(), "the reset cleared the settings");
                assertTrue(lease.execute("FROM [Java].[Counters] SELECT [Id]")
                        .schema()
                        .isPresent());
            }
            assertEquals(new PoolStatistics(1, 0, 0, 16), pool.statistics());
        }
    }

    /**
     * A transaction begun on a lease ends with it: once the lease was given back and the next holder leased the same
     * connection and began a transaction of its own, the first transaction's statement and {@code COMMIT} are refused
     * and its {@code ROLLBACK} sends nothing, so the next holder's transaction runs on and nothing of either commits.
     */
    @Test
    void aTransactionBegunOnALeaseEndsWithTheLease() {
        try (ConnectionPool pool =
                Mnemic.pool(url(), PoolOptions.builder().maxSize(1).build())) {
            Connection lease = pool.acquire();
            Transaction transaction = lease.begin();
            transaction.execute("INSERT INTO [Java].[Items] ([Id]: 100, [Name]: 'first')");
            lease.close();
            try (Connection next = pool.acquire()) {
                next.execute("BEGIN TRANSACTION");
                next.execute("INSERT INTO [Java].[Items] ([Id]: 101, [Name]: 'next')");
                assertThrows(
                        IllegalStateException.class,
                        () -> transaction.execute("INSERT INTO [Java].[Items] ([Id]: 102, [Name]: 'late')"));
                // Sent, this COMMIT would commit the next holder's transaction.
                assertThrows(IllegalStateException.class, transaction::commit);
                transaction.rollback();
                assertTrue(next.sessionState().holdsTransaction(), "the next holder's transaction runs on");
                next.execute("ROLLBACK");
            }
            assertEquals(1, pool.statistics().idle());
            try (Connection check = pool.acquire();
                    Rows rows = check.query("FROM [Java].[Items] WHERE [Id] >= 100 AND [Id] <= 102 SELECT [Id]")) {
                assertEquals(List.of(), rows.toList());
            }
        }
    }

    @Test
    void aFirstWriterWinsConflictInsideTheFunctionRunsItAgain() {
        try (Connection setup = Mnemic.connect(url())) {
            setup.execute("INSERT INTO [Java].[Counters] ([Id]: 1, [N]: 0)");
        }
        AtomicInteger attempts = new AtomicInteger();
        try (Connection connection = Mnemic.connect(url());
                Connection other = Mnemic.connect(url())) {
            int result = connection.runTransaction(transaction -> {
                if (attempts.incrementAndGet() == 1) {
                    // Another transaction writes the row first and holds its page until it commits.
                    try (Transaction first = other.begin()) {
                        first.execute("UPDATE [Java].[Counters] SET ([N]: 10) WHERE [Id] = 1");
                        try {
                            transaction.execute("UPDATE [Java].[Counters] SET ([N]: [N] + 1) WHERE [Id] = 1");
                        } finally {
                            first.commit();
                        }
                    }
                }
                transaction.execute("UPDATE [Java].[Counters] SET ([N]: [N] + 1) WHERE [Id] = 1");
                return attempts.get();
            });
            assertEquals(2, result);
            assertEquals(11, counter(connection, 1));
        }
    }

    @Test
    void aSerializableConflictAtCommitRunsTheFunctionAgain() {
        try (Connection setup = Mnemic.connect(url())) {
            setup.execute("INSERT INTO [Java].[Counters] (([Id]: 2, [N]: 0), ([Id]: 3, [N]: 0))");
        }
        AtomicInteger attempts = new AtomicInteger();
        try (Connection connection = Mnemic.connect(url());
                Connection other = Mnemic.connect(url())) {
            connection.runTransaction(
                    TransactionOptions.defaults().isolation(TransactionOptions.Isolation.SERIALIZABLE), transaction -> {
                        int seen = transaction
                                .execute("FROM [Java].[Counters] WHERE [Id] = 2 SELECT [N]")
                                .rows()
                                .get(0)
                                .get("N", Integer.class);
                        if (attempts.incrementAndGet() == 1) {
                            // A write to the collection the transaction read fails its COMMIT with Conflict.
                            other.execute("UPDATE [Java].[Counters] SET ([N]: 5) WHERE [Id] = 3");
                        }
                        transaction.execute(Statement.builder()
                                .text("UPDATE [Java].[Counters] SET ([N]: ")
                                .value(seen + 1)
                                .text(") WHERE [Id] = 2")
                                .build());
                        return null;
                    });
            assertEquals(2, attempts.get());
            assertEquals(1, counter(connection, 2));
        }
    }

    @Test
    void aFailureOfAnotherClassIsNeverRunAgain() {
        AtomicInteger attempts = new AtomicInteger();
        try (Connection connection = Mnemic.connect(url())) {
            ServerException refused = assertThrows(
                    ServerException.class,
                    () -> connection.runTransaction(transaction -> {
                        attempts.incrementAndGet();
                        transaction.execute("INSERT INTO [Java].[Items] ([Id]: 100, [Name]: 'a')");
                        transaction.execute("INSERT INTO [Java].[Items] ([Id]: 100, [Name]: 'b')");
                        return null;
                    }));
            assertEquals(ErrorClass.USER, refused.errorClass());
            assertEquals(1, attempts.get());
            assertEquals(
                    0,
                    connection
                            .execute("FROM [Java].[Items] WHERE [Id] = 100 SELECT [Id]")
                            .rows()
                            .size(),
                    "nothing of the transaction committed");
            assertTrue(connection.sessionState().isEmpty());
        }
    }

    private static Statement item(int id) {
        return Statement.of("INSERT INTO [Java].[Items] ([Id]: " + id + ", [Name]: 'batch')");
    }

    private static List<Integer> items(Connection connection, int from) {
        return connection
                .execute("FROM [Java].[Items] WHERE [Id] >= " + from + " AND [Id] < " + (from + 10)
                        + " ORDER BY [Id] SELECT [Id]")
                .rows()
                .stream()
                .map(row -> row.get("Id", Integer.class))
                .toList();
    }

    /** A failed read leaves the transaction to commit, unlike a failed write, so the COMMIT behind it must not be sent. */
    @Test
    void aBatchWhoseReadFailsInFrontOfItsOwnCommitSavesNothing() {
        Statement failedRead = Statement.of("FROM [Java].[Counters] SELECT CAST('x' AS INT32) AS [N]");
        try (Connection connection = Servers.database(database)) {
            connection.execute("INSERT INTO [Java].[Counters] ([Id]: 900, [N]: 1)");
            for (int round = 0; round < 20; round++) {
                BatchException stopped = assertThrows(
                        BatchException.class,
                        () -> connection.batch(List.of(item(130), failedRead, Statement.of("COMMIT"))));
                assertEquals(1, stopped.index());
                assertEquals(List.of(), items(connection, 130), "round " + round);
            }
        }
    }

    @Test
    void aBatchCancelledBehindItsOwnCommitSaysWhatItSaved() {
        Statement slow = Statement.of("FROM SERIES 0 TO 2000000000 [s] WHERE [Value] < 0 SELECT COUNT(*) AS [N]");
        try (Connection connection = Servers.database(database)) {
            BatchException stopped = assertThrows(
                    BatchException.class,
                    () -> connection.batch(
                            List.of(
                                    item(110),
                                    Statement.of("COMMIT"),
                                    Statement.of("BEGIN TRANSACTION"),
                                    item(111),
                                    slow),
                            BatchOptions.none().timeout(Duration.ofMillis(500))));
            assertEquals(4, stopped.index());
            assertEquals(4, stopped.outcomes().size());
            assertInstanceOf(RequestTimeoutException.class, stopped.failure());
            assertTrue(connection.sessionState().isEmpty());
            assertEquals(List.of(110), items(connection, 110));
        }
    }

    @Test
    void aBatchMayEndItsTransactionItself() {
        Statement commit = Statement.of("COMMIT");
        try (Connection connection = Servers.database(database)) {
            connection.batch(List.of(item(120), commit));
            connection.batch(List.of(item(121), commit, item(122)));
            connection.batch(
                    List.of(item(123), Statement.of("ROLLBACK"), Statement.of("BEGIN TRANSACTION"), item(124)));
            assertEquals(List.of(120, 121, 122, 124), items(connection, 120));
            Statement create = Statement.of("CREATE COLLECTION [Java].[InABatch] WITH SCHEMA ([Id] INT32 PRIMARY KEY)");
            Statement begin = Statement.of("BEGIN MIGRATION 1");
            connection.batch(List.of(commit, begin, create, Statement.of("ABORT MIGRATION")));
            connection.batch(List.of(commit, begin, create, Statement.of("COMMIT MIGRATION")));
            assertEquals(List.of(), connection.execute("FROM [Java].[InABatch]").rows());
        }
    }

    @Test
    void aBatchCommitsEverythingOrNothing() {
        try (ConnectionPool pool = Mnemic.pool(url())) {
            List<Outcome> outcomes = pool.batch(List.of(
                    Statement.of("INSERT INTO [Java].[Items] ([Id]: 1, [Name]: 'one')"),
                    Statement.of("INSERT INTO [Java].[Items] ([Id]: 2, [Name]: 'two')"),
                    Statement.of("UPDATE [Java].[Items] SET ([Name]: 'uno') WHERE [Id] = 1")));
            assertEquals(
                    List.of(1L, 1L, 1L),
                    outcomes.stream().map(Outcome::affectedCount).toList());
            BatchException stopped = assertThrows(
                    BatchException.class,
                    () -> pool.batch(List.of(
                            Statement.of("INSERT INTO [Java].[Items] ([Id]: 3, [Name]: 'three')"),
                            Statement.of("INSERT INTO [Java].[Items] ([Id]: 1, [Name]: 'again')"),
                            Statement.of("INSERT INTO [Java].[Items] ([Id]: 4, [Name]: 'four')"))));
            assertEquals(1, stopped.index());
            assertEquals(1, stopped.outcomes().size());
            assertEquals(ErrorClass.USER, ((ServerException) stopped.failure()).errorClass());
            try (Connection connection = pool.acquire()) {
                assertEquals(
                        List.of(1, 2),
                        connection
                                .execute("FROM [Java].[Items] WHERE [Id] < 10 ORDER BY [Id] SELECT [Id]")
                                .rows()
                                .stream()
                                .map(row -> row.get("Id", Integer.class))
                                .toList(),
                        "the failed batch committed nothing");
                assertEquals(
                        "uno",
                        connection
                                .execute("FROM [Java].[Items] WHERE [Id] = 1 SELECT [Name]")
                                .rows()
                                .get(0)
                                .get("Name", String.class));
            }
        }
    }
}
