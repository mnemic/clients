// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNotEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.testing.Servers;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.atomic.AtomicInteger;
import org.junit.jupiter.api.AfterAll;
import org.junit.jupiter.api.BeforeAll;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.TestInstance;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.CsvSource;

/**
 * Session parameters at connect, statement answers, unknown commit outcomes and a pool's ended connections, against a
 * live server.
 */
@TestInstance(TestInstance.Lifecycle.PER_CLASS)
class SessionFeaturesOnlineTest {
    private final String database = Servers.unique("java_features");

    @BeforeAll
    void createTheCollection() {
        Servers.createDatabase(database);
        try (Connection connection = Servers.database(database)) {
            connection.execute("BEGIN MIGRATION 0");
            connection.execute("CREATE COLLECTION [Java].[Items] WITH SCHEMA ([Id] INT32 PRIMARY KEY)");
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

    /** The value and the source {@code SHOW} reports of {@code slow_query_threshold}. */
    private static List<Object> shown(Connection session) {
        Row row = session.execute("SHOW slow_query_threshold").rows().getFirst();
        return List.of(row.get("Value"), row.get("Source"));
    }

    @Test
    void aPoolReturnsEachSessionToTheParametersItsConnectGave() {
        ConnectionOptions options = ConnectionOptions.builder()
                .sessionParameter("slow_query_threshold", "250ms")
                .optionalSessionParameter("java.unknown", "x")
                .build();
        PoolOptions one = PoolOptions.builder().connection(options).maxSize(1).build();
        try (ConnectionPool pool = Mnemic.pool(url(), one)) {
            for (int lease = 0; lease < 2; lease++) {
                try (Connection session = pool.acquire()) {
                    assertEquals(List.of("250ms", "connect"), shown(session));
                    session.execute("SET slow_query_threshold = '1s'");
                    assertNotEquals(List.of("250ms", "connect"), shown(session));
                }
            }
        }
    }

    @ParameterizedTest
    @CsvSource({"java.unknown, x, UNKNOWN_OBJECT", "slow_query_threshold, soon, INVALID_VALUE"})
    void aRequiredParameterTheServerRefusesFailsTheConnect(String name, String value, String code) {
        ConnectionOptions options =
                ConnectionOptions.builder().sessionParameter(name, value).build();
        ServerException refused = assertThrows(ServerException.class, () -> Mnemic.connect(url(), options));
        assertEquals(ErrorClass.USER, refused.errorClass());
        assertEquals(code, refused.code());
    }

    @Test
    void everyKindOfWorkRunsAsItDidWithItsAnswersToldAndItsCommitsAskedAbout() {
        List<StatementAnswer> seen = new CopyOnWriteArrayList<>();
        ConnectionOptions options = ConnectionOptions.builder()
                .reportUnknownCommitOutcomes(true)
                .onStatementAnswered(seen::add)
                .build();
        String insert = "INSERT INTO [Java].[Items] ([Id]: @id)";
        try (Connection connection = Mnemic.connect(url(), options)) {
            connection.execute(insert, Map.of("id", 1));
            connection.runTransaction(transaction -> transaction.execute(insert, Map.of("id", 2)));
            connection.batch(List.of(Statement.of(insert, Map.of("id", 3))));
            ServerException taken =
                    assertThrows(ServerException.class, () -> connection.execute(insert, Map.of("id", 1)));
            assertEquals("UNIQUE_VIOLATION", taken.code());
            assertFalse(taken instanceof TransactionOutcomeUnknownException);
        }
        assertEquals(
                List.of(
                        insert + " true",
                        "BEGIN TRANSACTION true",
                        insert + " true",
                        "COMMIT true",
                        "BEGIN TRANSACTION true",
                        insert + " true",
                        "COMMIT true",
                        insert + " false"),
                seen.stream()
                        .map(answer -> answer.mql() + " " + answer.succeeded())
                        .toList());
        assertTrue(seen.stream().allMatch(answer -> answer.annotations().isEmpty()), "a server without plugins");
    }

    @Test
    void aPooledConnectionWhoseSessionTheServerEndedWhileIdleIsNeverLeased() {
        try (ConnectionPool pool =
                Mnemic.pool(url(), PoolOptions.builder().maxSize(1).build())) {
            try (Connection session = pool.acquire()) {
                shown(session);
            }
            try (Connection server = Servers.admin()) {
                server.execute(Statement.builder()
                        .text("REOPEN DATABASE ")
                        .name(database)
                        .build());
            }
            AtomicInteger runs = new AtomicInteger();
            pool.runTransaction(transaction -> {
                runs.incrementAndGet();
                return transaction.execute("SHOW slow_query_threshold");
            });
            assertTrue(runs.get() <= 2, "at most one run met the end: " + runs);
        }
    }
}
