// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.integration;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.Connection;
import io.mnemic.client.RequestOptions;
import io.mnemic.client.Row;
import io.mnemic.client.Rows;
import io.mnemic.client.Statement;
import io.mnemic.client.internal.protocol.Event;
import io.mnemic.client.testing.Kit;
import io.mnemic.client.testing.KitFrames;
import io.mnemic.client.testing.KitResults;
import io.mnemic.client.testing.KitSchema;
import io.mnemic.client.testing.Servers;
import io.mnemic.client.testing.Varies;
import java.math.BigDecimal;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.stream.Stream;
import org.junit.jupiter.api.AfterAll;
import org.junit.jupiter.api.BeforeAll;
import org.junit.jupiter.api.TestInstance;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.Arguments;
import org.junit.jupiter.params.provider.MethodSource;

/**
 * The pinned kit's {@code results.json} against a live server: the setup on a fresh database, then every case through
 * the client's whole stack, its schema, rows and end compared with the kit's, binding what {@code varies} lists and
 * leaving {@code Meta.CreatedAt}, which the server's clock writes, uncompared.
 */
@TestInstance(TestInstance.Lifecycle.PER_CLASS)
class ResultsOnlineTest {
    private static final Map<String, Object> RESULTS = Kit.load("results.json");
    private static final Set<String> CLOCKED = Set.of("Meta.CreatedAt");

    private final String database = Servers.unique("java_results");
    private Connection connection;

    @BeforeAll
    void setUp() {
        Servers.createDatabase(database);
        connection = Servers.database(database);
        @SuppressWarnings("unchecked")
        List<String> setup = (List<String>) Kit.get(RESULTS, "setup");
        for (String statement : setup) {
            connection.execute(statement);
        }
    }

    @AfterAll
    void tearDown() {
        if (connection != null) {
            connection.close();
        }
        Servers.dropDatabase(database);
    }

    static Stream<Arguments> cases() {
        return Kit.objects(RESULTS, "cases").stream().map(entry -> Arguments.of(Kit.string(entry, "name"), entry));
    }

    private static RequestOptions options(Map<String, Object> entry) {
        Map<String, Object> options = Kit.object(entry, "options");
        RequestOptions.Builder builder = RequestOptions.builder();
        if (Boolean.TRUE.equals(options.get("includeTotalCount"))) {
            builder.includeTotalCount();
        }
        if (Boolean.TRUE.equals(options.get("readSources"))) {
            builder.readSources();
        }
        if (options.get("pageOffset") != null) {
            builder.page(
                    ((BigDecimal) options.get("pageOffset")).intValueExact(),
                    ((BigDecimal) options.get("pageLimit")).intValueExact());
        }
        return builder.build();
    }

    @ParameterizedTest(name = "{0}")
    @MethodSource("cases")
    void answersAsTheKitSays(String name, Map<String, Object> entry) {
        Map<String, Object> expected = Kit.object(entry, "expected");
        Statement statement = Statement.of(Kit.string(entry, "mql"), KitFrames.parameters(entry));
        Varies varies = Varies.live((List<?>) Kit.get(entry, "varies"));
        try (Rows rows = connection.query(statement, options(entry))) {
            List<String> differences =
                    KitSchema.differences(Kit.object(expected, "schema"), rows.schema(), "/expected/schema", varies);
            assertTrue(differences.isEmpty(), () -> String.join("\n", differences));
            List<Row> received = new ArrayList<>();
            rows.forEach(received::add);
            List<Map<String, Object>> expectedRows = Kit.objects(expected, "rows");
            assertEquals(expectedRows.size(), received.size(), "the rows");
            @SuppressWarnings("unchecked")
            List<Map<String, Object>> extensions =
                    expected.containsKey("extensions") ? (List<Map<String, Object>>) expected.get("extensions") : null;
            for (int index = 0; index < received.size(); index++) {
                Row row = received.get(index);
                Event.DecodedRow decoded = new Event.DecodedRow(
                        row.toMap().values().toArray(), row.extension().orElse(null));
                List<String> rowDifferences =
                        KitResults.rowDifferences(rows.schema(), expectedRows.get(index), decoded, CLOCKED);
                int number = index;
                assertTrue(rowDifferences.isEmpty(), () -> "row " + number + ": " + String.join("\n", rowDifferences));
                if (extensions != null) {
                    assertTrue(KitResults.extensionMatches(rows.schema(), extensions.get(index), decoded));
                }
            }
            Map<String, Object> end = Kit.object(entry, "end");
            assertEquals(end.get("statementOutcome"), rows.statementOutcome(), "the statement outcome");
            long totalCount = Long.parseLong(Kit.string(end, "totalCount"));
            assertEquals(totalCount, rows.totalCount().orElse(-1), "the total count");
        }
    }
}
