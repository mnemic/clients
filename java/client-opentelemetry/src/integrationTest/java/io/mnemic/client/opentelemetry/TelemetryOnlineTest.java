// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.opentelemetry;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.Connection;
import io.mnemic.client.ConnectionOptions;
import io.mnemic.client.ConnectionPool;
import io.mnemic.client.Mnemic;
import io.mnemic.client.PoolOptions;
import io.mnemic.client.Rows;
import io.mnemic.client.ServerException;
import io.mnemic.client.Statement;
import io.mnemic.client.internal.transport.ConnectionUrl;
import io.mnemic.client.testing.Servers;
import io.opentelemetry.api.common.AttributeKey;
import io.opentelemetry.api.trace.SpanKind;
import io.opentelemetry.api.trace.StatusCode;
import io.opentelemetry.sdk.OpenTelemetrySdk;
import io.opentelemetry.sdk.metrics.SdkMeterProvider;
import io.opentelemetry.sdk.metrics.data.MetricData;
import io.opentelemetry.sdk.testing.exporter.InMemoryMetricReader;
import io.opentelemetry.sdk.testing.exporter.InMemorySpanExporter;
import io.opentelemetry.sdk.trace.SdkTracerProvider;
import io.opentelemetry.sdk.trace.data.SpanData;
import io.opentelemetry.sdk.trace.export.SimpleSpanProcessor;
import java.util.Collection;
import java.util.List;
import java.util.Set;
import java.util.stream.Collectors;
import org.junit.jupiter.api.AfterAll;
import org.junit.jupiter.api.BeforeAll;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.TestInstance;

/** The conventions' spans and metrics from a live server's answers. */
@TestInstance(TestInstance.Lifecycle.PER_CLASS)
class TelemetryOnlineTest {
    private final String database = Servers.unique("otel_live");
    private final InMemorySpanExporter spans = InMemorySpanExporter.create();
    private final InMemoryMetricReader metrics = InMemoryMetricReader.create();
    private final OpenTelemetrySdk sdk = OpenTelemetrySdk.builder()
            .setTracerProvider(SdkTracerProvider.builder()
                    .addSpanProcessor(SimpleSpanProcessor.create(spans))
                    .build())
            .setMeterProvider(
                    SdkMeterProvider.builder().registerMetricReader(metrics).build())
            .build();

    @BeforeAll
    void createTheCollection() {
        Servers.createDatabase(database);
        try (Connection connection = Servers.database(database)) {
            connection.execute("BEGIN MIGRATION 0");
            connection.execute("CREATE COLLECTION [Otel].[Items] WITH SCHEMA ([Id] INT32 PRIMARY KEY, [Name] STRING)");
            connection.execute("COMMIT MIGRATION");
        }
    }

    @AfterAll
    void dropTheDatabase() {
        Servers.dropDatabase(database);
        sdk.close();
    }

    private ConnectionOptions options() {
        return ConnectionOptions.builder()
                .instrumentation(MnemicTelemetry.create(sdk))
                .build();
    }

    private static String attribute(SpanData span, String key) {
        return span.getAttributes().get(AttributeKey.stringKey(key));
    }

    @Test
    void aServersAnswersAndRefusalsBecomeSpansAndDurations() {
        spans.reset();
        String url = Servers.withDatabase(Servers.plain(), database);
        ConnectionUrl parsed = ConnectionUrl.parse(url);
        try (Connection connection = Mnemic.connect(url, options())) {
            connection.execute("INSERT INTO [Otel].[Items] ([Id]: 1, [Name]: 'one')");
            try (Rows rows = connection.query("FROM [Otel].[Items] SELECT [Id]")) {
                assertEquals(1, rows.toList().size());
            }
            ServerException refused = assertThrows(
                    ServerException.class,
                    () -> connection.execute("INSERT INTO [Otel].[Items] ([Id]: 1, [Name]: 'x')"));
            connection.batch(List.of(
                    Statement.of("INSERT INTO [Otel].[Items] ([Id]: 2, [Name]: 'two')"),
                    Statement.of("INSERT INTO [Otel].[Items] ([Id]: 3, [Name]: 'three')")));
            List<SpanData> finished = spans.getFinishedSpanItems();
            assertEquals(
                    List.of("INSERT " + database, "FROM " + database, "INSERT " + database, "BATCH INSERT " + database),
                    finished.stream().map(SpanData::getName).toList());
            for (SpanData span : finished) {
                assertEquals(SpanKind.CLIENT, span.getKind());
                assertEquals("mnemic", attribute(span, "db.system.name"));
                assertEquals(database, attribute(span, "db.namespace"));
                assertEquals(parsed.host(), attribute(span, "server.address"));
                assertEquals((long) parsed.port(), span.getAttributes().get(AttributeKey.longKey("server.port")));
            }
            SpanData failed = finished.get(2);
            assertEquals(StatusCode.ERROR, failed.getStatus().getStatusCode());
            assertEquals(refused.errorClass().mqlName() + "/" + refused.code(), attribute(failed, "error.type"));
            assertEquals(refused.code(), attribute(failed, "db.response.status_code"));
            assertEquals(2L, finished.get(3).getAttributes().get(AttributeKey.longKey("db.operation.batch.size")));
        }
        MetricData duration = metrics.collectAllMetrics().stream()
                .filter(metric -> metric.getName().equals("db.client.operation.duration"))
                .findFirst()
                .orElseThrow();
        assertEquals("s", duration.getUnit());
        long measured = duration.getHistogramData().getPoints().stream()
                .mapToLong(point -> point.getCount())
                .sum();
        assertTrue(measured >= 4, "every operation was measured: " + measured);
    }

    @Test
    void aPoolReportsItsConnectionsToTheServer() {
        try (ConnectionPool pool = Mnemic.pool(
                Servers.withDatabase(Servers.plain(), database),
                PoolOptions.builder().connection(options()).name("live").build())) {
            try (Connection lease = pool.acquire()) {
                lease.execute("FROM [Otel].[Items] SELECT [Id]");
            }
            Collection<MetricData> collected = metrics.collectAllMetrics();
            Set<String> names = collected.stream()
                    .filter(metric -> metric.getName().startsWith("db.client.connection."))
                    .map(MetricData::getName)
                    .collect(Collectors.toSet());
            assertEquals(
                    Set.of(
                            "db.client.connection.count",
                            "db.client.connection.limit",
                            "db.client.connection.pending_requests",
                            "db.client.connection.create_time",
                            "db.client.connection.wait_time",
                            "db.client.connection.use_time"),
                    names);
            assertTrue(collected.stream()
                    .filter(metric -> metric.getName().equals("db.client.connection.create_time"))
                    .flatMap(metric -> metric.getHistogramData().getPoints().stream())
                    .allMatch(point -> "live"
                                    .equals(point.getAttributes()
                                            .get(AttributeKey.stringKey("db.client.connection.pool.name")))
                            && database.equals(point.getAttributes().get(AttributeKey.stringKey("db.namespace")))
                            && "mnemic".equals(point.getAttributes().get(AttributeKey.stringKey("db.system.name")))));
        }
    }
}
