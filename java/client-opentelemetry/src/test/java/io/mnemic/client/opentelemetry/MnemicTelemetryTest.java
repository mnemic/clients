// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.opentelemetry;

import static org.junit.jupiter.api.Assertions.assertAll;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.BatchException;
import io.mnemic.client.CancelledException;
import io.mnemic.client.Connection;
import io.mnemic.client.ConnectionException;
import io.mnemic.client.ConnectionOptions;
import io.mnemic.client.ConnectionPool;
import io.mnemic.client.ErrorClass;
import io.mnemic.client.FaultCategory;
import io.mnemic.client.Instrumentation;
import io.mnemic.client.Mnemic;
import io.mnemic.client.MnemicException;
import io.mnemic.client.NoServerException;
import io.mnemic.client.PoolExhaustedException;
import io.mnemic.client.PoolOptions;
import io.mnemic.client.ProtocolException;
import io.mnemic.client.RequestOptions;
import io.mnemic.client.RequestOutcome;
import io.mnemic.client.RequestTimeoutException;
import io.mnemic.client.Rows;
import io.mnemic.client.ServerException;
import io.mnemic.client.SessionTerminatedException;
import io.mnemic.client.Statement;
import io.mnemic.client.Transaction;
import io.mnemic.client.TransactionOutcomeUnknownException;
import io.mnemic.client.internal.protocol.ClientProtocol;
import io.mnemic.client.internal.protocol.Frames;
import io.mnemic.client.testing.FakeEngine;
import io.mnemic.client.testing.FakeServer;
import io.opentelemetry.api.common.AttributeKey;
import io.opentelemetry.api.common.Attributes;
import io.opentelemetry.api.trace.Span;
import io.opentelemetry.api.trace.SpanKind;
import io.opentelemetry.api.trace.StatusCode;
import io.opentelemetry.context.Scope;
import io.opentelemetry.sdk.OpenTelemetrySdk;
import io.opentelemetry.sdk.metrics.SdkMeterProvider;
import io.opentelemetry.sdk.metrics.data.HistogramPointData;
import io.opentelemetry.sdk.metrics.data.LongPointData;
import io.opentelemetry.sdk.metrics.data.MetricData;
import io.opentelemetry.sdk.testing.exporter.InMemoryMetricReader;
import io.opentelemetry.sdk.testing.exporter.InMemorySpanExporter;
import io.opentelemetry.sdk.trace.SdkTracerProvider;
import io.opentelemetry.sdk.trace.data.SpanData;
import io.opentelemetry.sdk.trace.export.SimpleSpanProcessor;
import java.io.IOException;
import java.math.BigDecimal;
import java.net.SocketTimeoutException;
import java.time.Duration;
import java.util.Collection;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.Optional;
import java.util.UUID;
import java.util.concurrent.TimeoutException;
import org.jspecify.annotations.Nullable;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.function.Executable;

/** The spans and metrics of the database-client semantic conventions, with the conventions page's values. */
class MnemicTelemetryTest {
    private static final List<Double> BUCKETS = List.of(0.001, 0.005, 0.01, 0.05, 0.1, 0.5, 1.0, 5.0, 10.0);

    private final InMemorySpanExporter spans = InMemorySpanExporter.create();
    private final InMemoryMetricReader metrics = InMemoryMetricReader.create();
    private final OpenTelemetrySdk sdk = OpenTelemetrySdk.builder()
            .setTracerProvider(SdkTracerProvider.builder()
                    .addSpanProcessor(SimpleSpanProcessor.create(spans))
                    .build())
            .setMeterProvider(
                    SdkMeterProvider.builder().registerMetricReader(metrics).build())
            .build();

    @AfterEach
    void close() {
        sdk.close();
    }

    private ConnectionOptions options(MnemicTelemetry telemetry) {
        return ConnectionOptions.builder().instrumentation(telemetry).build();
    }

    private Connection connect(FakeServer server, String database) {
        return Mnemic.connect(server.url(database), options(MnemicTelemetry.create(sdk)));
    }

    private static <T> T attribute(SpanData span, String key, Class<T> type) {
        Object value = span.getAttributes().get(AttributeKey.stringKey(key));
        if (value == null) {
            value = span.getAttributes().get(AttributeKey.longKey(key));
        }
        return type.cast(value);
    }

    private static Attributes attributes(Object... pairs) {
        var builder = Attributes.builder();
        for (int index = 0; index < pairs.length; index += 2) {
            String key = (String) pairs[index];
            if (pairs[index + 1] instanceof Integer number) {
                builder.put(AttributeKey.longKey(key), number.longValue());
            } else {
                builder.put(AttributeKey.stringKey(key), (String) pairs[index + 1]);
            }
        }
        return builder.build();
    }

    private Optional<MetricData> metric(Collection<MetricData> collected, String name) {
        return collected.stream().filter(each -> each.getName().equals(name)).findFirst();
    }

    @Test
    void aStatementIsAClientSpanNamedByItsOperationAndDatabase() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine());
                Connection connection = connect(server, "shop")) {
            connection.execute("  -- the first order\n INSERT INTO [Shop].[Orders] ([Id]: 1)");
            SpanData span = spans.getFinishedSpanItems().get(0);
            assertEquals("INSERT shop", span.getName());
            assertEquals(SpanKind.CLIENT, span.getKind());
            assertEquals(StatusCode.UNSET, span.getStatus().getStatusCode());
            Attributes expected = attributes(
                    "db.system.name", "mnemic",
                    "db.namespace", "shop",
                    "db.operation.name", "INSERT",
                    "server.address", "127.0.0.1",
                    "server.port", server.port());
            assertEquals(expected.asMap(), span.getAttributes().asMap());
            assertEquals(
                    "io.mnemic:mnemic-client",
                    span.getInstrumentationScopeInfo().getName());
            assertEquals(
                    MnemicTelemetry.clientRelease(),
                    span.getInstrumentationScopeInfo().getVersion());
            MetricData duration = metric(metrics.collectAllMetrics(), "db.client.operation.duration")
                    .orElseThrow();
            assertEquals("s", duration.getUnit());
            HistogramPointData point =
                    duration.getHistogramData().getPoints().iterator().next();
            assertEquals(1, point.getCount());
            assertEquals(expected, point.getAttributes());
            assertEquals(BUCKETS, point.getBoundaries());
            connection.execute("insert INTO [Shop].[Orders] ([Id]: 2)");
            SpanData lower = spans.getFinishedSpanItems().get(1);
            assertEquals("insert shop", lower.getName(), "the keyword is reported as the statement writes it");
            assertEquals("insert", attribute(lower, "db.operation.name", String.class));
        }
    }

    @Test
    void aServerErrorIsNamedByItsClassAndCode() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine());
                Connection connection = connect(server, "shop")) {
            assertThrows(ServerException.class, () -> connection.execute("FAIL Conflict TX_CONFLICT_FWW"));
            SpanData span = spans.getFinishedSpanItems().get(0);
            assertEquals("FAIL shop", span.getName());
            assertEquals(StatusCode.ERROR, span.getStatus().getStatusCode());
            assertEquals("Conflict/TX_CONFLICT_FWW", attribute(span, "error.type", String.class));
            assertEquals("TX_CONFLICT_FWW", attribute(span, "db.response.status_code", String.class));
            HistogramPointData point = metric(metrics.collectAllMetrics(), "db.client.operation.duration")
                    .orElseThrow()
                    .getHistogramData()
                    .getPoints()
                    .iterator()
                    .next();
            assertEquals("Conflict/TX_CONFLICT_FWW", point.getAttributes().get(AttributeKey.stringKey("error.type")));
            assertEquals(
                    "TX_CONFLICT_FWW", point.getAttributes().get(AttributeKey.stringKey("db.response.status_code")));
            assertThrows(
                    RequestTimeoutException.class,
                    () -> connection.execute(
                            Statement.of("HANG"),
                            RequestOptions.builder()
                                    .timeout(Duration.ofMillis(50))
                                    .build()));
            SpanData cancelled = spans.getFinishedSpanItems().get(1);
            assertEquals(
                    "Cancellation/CANCELLED",
                    attribute(cancelled, "error.type", String.class),
                    "a cancellation the server answered is named by its class and code");
            assertEquals("CANCELLED", attribute(cancelled, "db.response.status_code", String.class));
        }
    }

    @Test
    void aFailureOfTheClientIsNamedByTheConventionsValues() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine());
                Connection connection = connect(server, "shop")) {
            assertThrows(IllegalArgumentException.class, () -> connection.execute("FROM [S].[T] -- \uD800"));
            SpanData refused = spans.getFinishedSpanItems().get(0);
            assertEquals("Refused", attribute(refused, "error.type", String.class));
            assertThrows(ConnectionException.class, () -> connection.execute("DROP"));
            SpanData span = spans.getFinishedSpanItems().get(1);
            assertEquals(StatusCode.ERROR, span.getStatus().getStatusCode());
            assertEquals("ConnectionFailed", attribute(span, "error.type", String.class));
            assertNull(attribute(span, "db.response.status_code", String.class));
        }
        ConnectionOptions asking = options(MnemicTelemetry.create(sdk)).toBuilder()
                .reportUnknownCommitOutcomes(true)
                .build();
        spans.reset();
        try (FakeServer server = new FakeServer(new FakeEngine());
                Connection connection = Mnemic.connect(server.url("shop"), asking)) {
            assertThrows(TransactionOutcomeUnknownException.class, () -> connection.execute("DROP"));
            SpanData span = spans.getFinishedSpanItems().get(0);
            assertEquals("ConnectionFailed", attribute(span, "error.type", String.class));
            assertNull(attribute(span, "db.response.status_code", String.class));
        }
        ServerException answered = new ServerException(ErrorClass.CANCELLATION, "CANCELLED", "Cancelled.", null);
        CancelledException interrupted =
                new CancelledException("Interrupted.", null, new InterruptedException("interrupted"));
        interrupted.addSuppressed(answered);
        Object[][] cases = {
            {new ServerException(ErrorClass.CONFLICT, "TX_CONFLICT_FWW", "Conflict.", null), "Conflict/TX_CONFLICT_FWW"
            },
            {
                new SessionTerminatedException(ErrorClass.CANCELLATION, "SESSION_TERMINATED", "Stopping.", null),
                "Cancellation/SESSION_TERMINATED"
            },
            {new CancelledException("Cancelled.", null, answered), "Cancellation/CANCELLED"},
            {
                new CancelledException("Outer.", null, new CancelledException("Inner.", null, answered)),
                "Cancellation/CANCELLED"
            },
            {interrupted, "Cancellation/CANCELLED"},
            {new CancelledException("Withdrawn before it was written.", null, null), "Cancelled"},
            {new RequestTimeoutException("The request's own timeout, a prefix.", null, null), "Timeout"},
            {
                new RequestTimeoutException(
                        "The batch timed out.",
                        null,
                        new ServerException(ErrorClass.CANCELLATION, "CANCELLED", "Cancelled.", null)),
                "Cancellation/CANCELLED"
            },
            {
                new ConnectionException(
                        "The rows held after a cancel passed their bound.",
                        RequestOutcome.UNKNOWN,
                        new java.io.IOException("passed")),
                "ConnectionFailed"
            },
            {
                new ConnectionException(
                        "No answer to the Connect.", RequestOutcome.UNKNOWN, new TimeoutException("late")),
                "Timeout"
            },
            {
                new ConnectionException(
                        "Outer.",
                        RequestOutcome.UNKNOWN,
                        new ConnectionException("TLS.", RequestOutcome.NOT_SENT, new SocketTimeoutException("slow"))),
                "Timeout"
            },
            {new ConnectionException("Lost.", RequestOutcome.UNKNOWN, null), "ConnectionFailed"},
            {
                new TransactionOutcomeUnknownException(
                        ErrorClass.CANCELLATION,
                        "COMMIT_OUTCOME_UNKNOWN",
                        "In doubt.",
                        null,
                        new UUID(1, 1),
                        new ConnectionException("Lost.", RequestOutcome.UNKNOWN, null)),
                "ConnectionFailed"
            },
            {
                new TransactionOutcomeUnknownException(
                        ErrorClass.TRANSIENT, "WAL_FLUSH_FAILED", "In doubt.", null, new UUID(1, 1), null),
                "Transient/WAL_FLUSH_FAILED"
            },
            {new ProtocolException("A bad frame.", FaultCategory.GRAMMAR, RequestOutcome.UNKNOWN, null), "ProtocolFault"
            },
            {new PoolExhaustedException("127.0.0.1:1", 1, Duration.ofMillis(1)), "PoolExhausted"},
            {
                new NoServerException(NoServerException.NO_WRITABLE_SERVER, Duration.ofMillis(1), List.of(), true),
                "NoServer"
            },
            {new IllegalArgumentException("Not strict UTF-8."), "Refused"},
            {
                new BatchException(
                        1, List.of(), new ServerException(ErrorClass.USER, "UNIQUE_VIOLATION", "Taken.", null)),
                "User/UNIQUE_VIOLATION"
            },
            {new IllegalStateException("The pool is closed."), "Refused"},
            {new UnsupportedOperationException("Anything else."), "_OTHER"},
        };
        for (Object[] each : cases) {
            assertEquals(each[1], MnemicTelemetry.errorType((Throwable) each[0]), String.valueOf(each[0]));
        }
    }

    @Test
    void aStatementTheClientRefusesIsAnOperationOfItsOwn() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine());
                Connection connection = connect(server, "shop")) {
            assertThrows(IllegalArgumentException.class, () -> connection.subscribe("FROM [Shop].[Orders]"));
            assertThrows(
                    IllegalArgumentException.class,
                    () -> connection.batch(List.of(
                            Statement.of("INSERT INTO [S].[T] ([Id]: 1)"),
                            Statement.of("INSERT INTO [S].[T] -- \uD800"))));
            List<SpanData> finished = spans.getFinishedSpanItems();
            assertEquals(
                    List.of("FROM shop", "BATCH INSERT shop"),
                    finished.stream().map(SpanData::getName).toList());
            for (SpanData span : finished) {
                assertEquals("Refused", attribute(span, "error.type", String.class), span.getName());
            }
            assertEquals(
                    2,
                    metric(metrics.collectAllMetrics(), "db.client.operation.duration")
                            .orElseThrow()
                            .getHistogramData()
                            .getPoints()
                            .stream()
                            .mapToLong(HistogramPointData::getCount)
                            .sum(),
                    "each refusal has a duration");
        }
    }

    /** How a test ends a connection, before the statement whose telemetry it reads. */
    private interface Ending {
        void end(Connection connection, FakeServer server) throws Exception;
    }

    /** An end of a connection, and the {@code error.type} and status code of a statement run on it afterwards. */
    private record End(
            String what,
            Ending ending,
            String errorType,
            @Nullable String statusCode) {}

    /**
     * {@link FakeEngine}, refusing every reset, with statements of its own: {@code FAULT} is answered with a frame the
     * protocol forbids, {@code NOTICE} with a SessionTerminated notice and the stream's end behind it, as a server ends a
     * session, {@code NOTICE ALONE} with the notice alone, {@code NOTICE FAULT} with the notice, a frame the protocol
     * forbids and the stream's end, and {@code IGNORE} is never answered, its cancellation neither.
     */
    private static FakeServer endingServer() throws IOException {
        FakeEngine engine = new FakeEngine();
        engine.failResets = true;
        return new FakeServer((session, opcode, body) -> {
            if (opcode == Frames.EXECUTE_MQL) {
                switch (new FakeServer.Received(opcode, body).mql()) {
                    case "FAULT" -> {
                        session.send(Frames.frame(0x99, new byte[0]));
                        return;
                    }
                    case "NOTICE" -> {
                        session.send(FakeServer.sessionTerminated());
                        session.endStream();
                        return;
                    }
                    case "NOTICE ALONE" -> {
                        session.send(FakeServer.sessionTerminated());
                        return;
                    }
                    case "NOTICE FAULT" -> {
                        session.send(FakeServer.sessionTerminated(), Frames.frame(0x99, new byte[0]));
                        session.endStream();
                        return;
                    }
                    case "IGNORE" -> {
                        return;
                    }
                    default -> {}
                }
            }
            engine.handle(session, opcode, body);
        });
    }

    /**
     * A statement refused because its connection had already ended reports that end, whatever ended it:
     * {@code Cancellation/SESSION_TERMINATED} with its status code after a SessionTerminated notice, whatever followed
     * it, the stream's end, the application's close or a frame the protocol forbids; {@code ProtocolFault} after the client faulted the connection; {@code Timeout} after the client
     * closed it because one of its bounds passed; and {@code ConnectionFailed} after any other end, the server's stream
     * ending, a reset it refused or the application closing the connection.
     */
    @Test
    void aStatementOnAConnectionThatEndedReportsHowItEnded() {
        List<End> ends = List.of(
                new End(
                        "the application closed the connection",
                        (connection, server) -> connection.close(),
                        "ConnectionFailed",
                        null),
                new End(
                        "the server's stream ended",
                        (connection, server) ->
                                assertThrows(ConnectionException.class, () -> connection.execute("DROP")),
                        "ConnectionFailed",
                        null),
                new End(
                        "the server refused a reset",
                        (connection, server) -> assertThrows(ServerException.class, connection::reset),
                        "ConnectionFailed",
                        null),
                new End(
                        "the client faulted the connection",
                        (connection, server) ->
                                assertThrows(ProtocolException.class, () -> connection.execute("FAULT")),
                        "ProtocolFault",
                        null),
                new End(
                        "the client closed the connection when a cancelled statement's grace passed",
                        (connection, server) -> assertThrows(
                                ConnectionException.class,
                                () -> connection.execute(
                                        Statement.of("IGNORE"),
                                        RequestOptions.builder()
                                                .timeout(Duration.ofMillis(50))
                                                .build())),
                        "Timeout",
                        null),
                new End(
                        "a SessionTerminated notice, and the stream's end behind it",
                        (connection, server) -> {
                            assertThrows(SessionTerminatedException.class, () -> connection.execute("NOTICE"));
                            server.sessions().get(0).awaitClientClosed();
                        },
                        "Cancellation/SESSION_TERMINATED",
                        "SESSION_TERMINATED"),
                new End(
                        "a SessionTerminated notice, and the application's close behind it",
                        (connection, server) -> {
                            assertThrows(SessionTerminatedException.class, () -> connection.execute("NOTICE ALONE"));
                            connection.close();
                        },
                        "Cancellation/SESSION_TERMINATED",
                        "SESSION_TERMINATED"),
                new End(
                        "a SessionTerminated notice, and a frame the protocol forbids behind it",
                        (connection, server) -> {
                            assertThrows(SessionTerminatedException.class, () -> connection.execute("NOTICE FAULT"));
                            server.sessions().get(0).awaitClientClosed();
                        },
                        "Cancellation/SESSION_TERMINATED",
                        "SESSION_TERMINATED"));
        assertAll(ends.stream().map(each -> () -> {
            try (FakeServer server = endingServer();
                    Connection connection = Mnemic.connect(
                            server.url("shop"),
                            ConnectionOptions.builder()
                                    .instrumentation(MnemicTelemetry.create(sdk))
                                    .cancellationGrace(Duration.ofMillis(100))
                                    .build())) {
                each.ending().end(connection, server);
                spans.reset();
                assertThrows(RuntimeException.class, () -> connection.execute("FROM [S].[T]"), each.what());
                List<SpanData> finished = spans.getFinishedSpanItems();
                assertEquals(1, finished.size(), each.what());
                SpanData span = finished.get(0);
                assertEquals("FROM shop", span.getName(), each.what());
                assertEquals(StatusCode.ERROR, span.getStatus().getStatusCode(), each.what());
                assertEquals(each.errorType(), attribute(span, "error.type", String.class), each.what());
                assertEquals(each.statusCode(), attribute(span, "db.response.status_code", String.class), each.what());
            }
        }));
    }

    /** Uses up a connection's request identifiers, as 2^32 - 1 requests would, so it takes no further request. */
    private static void exhaust(Connection connection) throws ReflectiveOperationException {
        java.lang.reflect.Field core = connection.getClass().getDeclaredField("core");
        core.setAccessible(true);
        Object protocol = core.get(connection);
        java.lang.reflect.Field next = protocol.getClass().getDeclaredField("nextId");
        next.setAccessible(true);
        next.setLong(protocol, ClientProtocol.MAX_REQUEST_ID + 1);
    }

    /** A statement the client refuses, and the span its refusal is. */
    private record Refusal(String what, String span, Executable refuse) {}

    /**
     * A statement the client refuses for what it holds, for a limit or on a handle the application finished is
     * {@code Refused}, a span of its own: a value outside its type's range, text that is not strict UTF-8, a frame over
     * the limit in force, a connection that used every request identifier, which has not ended, and a statement on a
     * pool the application closed, a lease it gave back, a transaction made through such a lease included, or a
     * transaction that already ended.
     */
    @Test
    void aStatementRefusedForWhatItHoldsForALimitOrOnAFinishedHandleIsRefused() throws Exception {
        PoolOptions pooled = PoolOptions.builder()
                .connection(options(MnemicTelemetry.create(sdk)))
                .build();
        try (FakeServer server = new FakeServer(new FakeEngine());
                Connection connection = connect(server, "shop");
                Connection exhausted = connect(server, "shop");
                ConnectionPool pool = Mnemic.pool(server.url("shop"), pooled)) {
            exhaust(exhausted);
            ConnectionPool closed = Mnemic.pool(server.url("shop"), pooled);
            closed.close();
            Connection lease = pool.acquire();
            lease.close();
            Connection leased = pool.acquire();
            Transaction givenBack = leased.begin();
            leased.close();
            Transaction ended = connection.begin();
            ended.commit();
            List<Refusal> refusals = List.of(
                    new Refusal(
                            "a value outside its type's range",
                            "INSERT shop",
                            () -> connection.execute(
                                    "INSERT INTO [S].[T] ([D]: @d)", Map.of("d", new BigDecimal("1E+30")))),
                    new Refusal(
                            "text that is not strict UTF-8",
                            "FROM shop",
                            () -> connection.execute("FROM [S].[T] -- \uD800")),
                    new Refusal(
                            "a frame over the limit in force",
                            "INSERT shop",
                            () -> connection.execute(
                                    "INSERT INTO [S].[T] ([Text]: @t)",
                                    Map.of("t", "x".repeat(ClientProtocol.MAX_LENGTH)))),
                    new Refusal(
                            "a connection that used every request identifier",
                            "FROM shop",
                            () -> exhausted.execute("FROM [S].[T]")),
                    new Refusal(
                            "a statement on a pool the application closed",
                            "INSERT shop",
                            () -> closed.execute("INSERT INTO [S].[T] ([Id]: 1)")),
                    new Refusal(
                            "a transaction function on a pool the application closed",
                            "BEGIN shop",
                            () -> closed.runTransaction(transaction -> 0)),
                    new Refusal(
                            "a statement on a lease the application gave back",
                            "FROM shop",
                            () -> lease.execute("FROM [S].[T]")),
                    new Refusal(
                            "a batch on a lease the application gave back",
                            "BATCH INSERT shop",
                            () -> lease.batch(List.of(
                                    Statement.of("INSERT INTO [S].[T] ([Id]: 1)"),
                                    Statement.of("INSERT INTO [S].[T] ([Id]: 2)")))),
                    new Refusal(
                            "a statement of a transaction made through a lease the application gave back",
                            "INSERT shop",
                            () -> givenBack.execute("INSERT INTO [S].[T] ([Id]: 1)")),
                    new Refusal(
                            "the COMMIT of a transaction made through a lease the application gave back",
                            "COMMIT shop",
                            givenBack::commit),
                    new Refusal(
                            "a statement of a transaction that already ended",
                            "INSERT shop",
                            () -> ended.execute("INSERT INTO [S].[T] ([Id]: 1)")),
                    new Refusal("the COMMIT of a transaction that already ended", "COMMIT shop", ended::commit));
            for (Refusal refusal : refusals) {
                spans.reset();
                RuntimeException refused = assertThrows(RuntimeException.class, refusal.refuse(), refusal.what());
                assertTrue(
                        !(refused instanceof MnemicException),
                        refusal.what() + " is no failure of the database: " + refused);
                List<SpanData> finished = spans.getFinishedSpanItems();
                assertEquals(
                        List.of(refusal.span()),
                        finished.stream().map(SpanData::getName).toList(),
                        refusal.what());
                assertEquals("Refused", attribute(finished.get(0), "error.type", String.class), refusal.what());
                assertNull(attribute(finished.get(0), "db.response.status_code", String.class), refusal.what());
            }
            assertTrue(exhausted.isOpen(), "a connection that used every request identifier has not ended");
            // The ROLLBACK of a transaction whose lease was given back sends nothing, and is no operation.
            spans.reset();
            givenBack.rollback();
            assertEquals(List.of(), spans.getFinishedSpanItems());
        }
    }

    /**
     * A pool's statement that no connection is leased for is an operation like any other, named as its connection
     * would name it: refused before a lease, or failed when the pool leased none within its wait.
     */
    @Test
    void aPoolsStatementThatGetsNoConnectionIsAnOperationOfItsOwn() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine());
                ConnectionPool pool = Mnemic.pool(
                        server.url("shop"),
                        PoolOptions.builder()
                                .connection(options(MnemicTelemetry.create(sdk)))
                                .maxSize(1)
                                .acquireTimeout(Duration.ofMillis(50))
                                .build());
                Connection held = pool.acquire()) {
            assertThrows(IllegalArgumentException.class, () -> pool.subscribe("FROM [Shop].[Orders]"));
            assertThrows(PoolExhaustedException.class, () -> pool.subscribe("SUBSCRIBE TO [Shop].[Orders]"));
            assertThrows(PoolExhaustedException.class, () -> pool.execute("INSERT INTO [S].[T] ([Id]: 1)"));
            assertThrows(PoolExhaustedException.class, () -> pool.query("from [S].[T]"));
            assertThrows(
                    PoolExhaustedException.class,
                    () -> pool.batch(List.of(
                            Statement.of("INSERT INTO [S].[T] ([Id]: 1)"),
                            Statement.of("INSERT INTO [S].[T] ([Id]: 2)"))));
            List<SpanData> finished = spans.getFinishedSpanItems();
            assertEquals(
                    List.of("FROM shop", "SUBSCRIBE shop", "INSERT shop", "from shop", "BATCH INSERT shop"),
                    finished.stream().map(SpanData::getName).toList());
            assertEquals(
                    List.of("Refused", "PoolExhausted", "PoolExhausted", "PoolExhausted", "PoolExhausted"),
                    finished.stream()
                            .map(span -> attribute(span, "error.type", String.class))
                            .toList());
            for (SpanData span : finished) {
                assertEquals(SpanKind.CLIENT, span.getKind(), span.getName());
                assertEquals(StatusCode.ERROR, span.getStatus().getStatusCode(), span.getName());
                assertEquals("shop", attribute(span, "db.namespace", String.class), span.getName());
                assertEquals("127.0.0.1", attribute(span, "server.address", String.class), span.getName());
                assertEquals((long) server.port(), attribute(span, "server.port", Long.class), span.getName());
            }
            assertEquals(2L, attribute(finished.get(4), "db.operation.batch.size", Long.class));
            assertEquals(
                    5,
                    metric(metrics.collectAllMetrics(), "db.client.operation.duration")
                            .orElseThrow()
                            .getHistogramData()
                            .getPoints()
                            .stream()
                            .mapToLong(HistogramPointData::getCount)
                            .sum(),
                    "each has a duration");
            assertTrue(held.isOpen());
        }
    }

    /** How a test leaves a pool before it runs an empty batch on it. */
    private interface PoolState {
        void leave(ConnectionPool pool) throws Exception;
    }

    /**
     * A pool leases no connection for an empty batch, which sends nothing, so it returns the empty list, a success,
     * whether the pool is open, closed or exhausted, at once rather than after the acquire timeout, and reports it as a
     * batch of size 0 that did not fail.
     */
    @Test
    void anEmptyBatchOnAPoolLeasesNoConnectionAndSucceedsOpenClosedOrExhausted() {
        Map<String, PoolState> states = new java.util.LinkedHashMap<>();
        states.put("open", pool -> {});
        states.put("closed", ConnectionPool::close);
        states.put("exhausted", ConnectionPool::acquire);
        assertAll(states.entrySet().stream().map(each -> () -> {
            spans.reset();
            try (FakeServer server = new FakeServer(new FakeEngine());
                    ConnectionPool pool = Mnemic.pool(
                            server.url("shop"),
                            PoolOptions.builder()
                                    .connection(options(MnemicTelemetry.create(sdk)))
                                    .maxSize(1)
                                    .acquireTimeout(Duration.ofSeconds(30))
                                    .build())) {
                each.getValue().leave(pool);
                int opened = server.sessionsAccepted();
                spans.reset();
                List<?> outcomes = org.junit.jupiter.api.Assertions.assertTimeoutPreemptively(
                        Duration.ofSeconds(5), () -> pool.batch(List.of()), each.getKey());
                assertEquals(List.of(), outcomes, each.getKey());
                assertEquals(opened, server.sessionsAccepted(), each.getKey() + ": no connection was opened for it");
                List<SpanData> finished = spans.getFinishedSpanItems();
                assertEquals(
                        List.of("BATCH shop"),
                        finished.stream().map(SpanData::getName).toList(),
                        each.getKey());
                SpanData span = finished.get(0);
                assertEquals(StatusCode.UNSET, span.getStatus().getStatusCode(), each.getKey());
                assertNull(attribute(span, "error.type", String.class), each.getKey());
                assertEquals(0L, attribute(span, "db.operation.batch.size", Long.class), each.getKey());
            }
        }));
    }

    @Test
    void aServerLevelTargetBracketsAnIpv6AddressWhichTheAddressAttributeDoesNot() {
        MnemicTelemetry telemetry = MnemicTelemetry.create(sdk);
        telemetry
                .startOperation(new Instrumentation.OperationInfo("LIST", "", "::1", 5150, "LIST DATABASES", null))
                .end(null);
        SpanData span = spans.getFinishedSpanItems().get(0);
        assertEquals("LIST [::1]:5150", span.getName());
        assertEquals("::1", attribute(span, "server.address", String.class));
    }

    @Test
    void theTextIsRecordedOnlyWhenTheApplicationAsks() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine());
                Connection quiet = connect(server, "shop");
                Connection recording = Mnemic.connect(
                        server.url("shop"),
                        options(MnemicTelemetry.builder(sdk)
                                .recordQueryText(true)
                                .build()))) {
            quiet.execute("FROM [Shop].[Orders] WHERE [Id] = @id", java.util.Map.of("id", 7));
            recording.execute("FROM [Shop].[Orders] WHERE [Id] = @id", java.util.Map.of("id", 7));
            List<SpanData> finished = spans.getFinishedSpanItems();
            assertNull(attribute(finished.get(0), "db.query.text", String.class));
            assertEquals(
                    "FROM [Shop].[Orders] WHERE [Id] = @id", attribute(finished.get(1), "db.query.text", String.class));
            assertTrue(
                    metric(metrics.collectAllMetrics(), "db.client.operation.duration")
                            .orElseThrow()
                            .getHistogramData()
                            .getPoints()
                            .stream()
                            .noneMatch(point ->
                                    point.getAttributes().get(AttributeKey.stringKey("db.query.text")) != null),
                    "the text is no metric attribute");
        }
    }

    @Test
    void aQueryEndsWhenItsRowsEnd() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine());
                Connection connection = connect(server, "shop")) {
            try (Rows rows = connection.query("ROWS 3")) {
                var iterator = rows.iterator();
                iterator.next();
                assertTrue(spans.getFinishedSpanItems().isEmpty(), "the span lasts while the rows arrive");
                iterator.next();
                iterator.next();
                assertTrue(!iterator.hasNext());
                assertEquals(1, spans.getFinishedSpanItems().size(), "the rows' end ends the operation");
            }
            assertEquals("ROWS shop", spans.getFinishedSpanItems().get(0).getName());
            try (Rows rows = connection.query("ROWS 100")) {
                rows.iterator().next();
            }
            assertEquals(2, spans.getFinishedSpanItems().size(), "closing the rows ends the operation");
        }
    }

    @Test
    void aBatchIsOneOperationAndABatchOfOneIsItsStatement() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine());
                Connection connection = connect(server, "shop")) {
            connection.batch(List.of(
                    Statement.of("INSERT INTO [S].[T] ([Id]: 1)"),
                    Statement.of("INSERT INTO [S].[T] ([Id]: 2)"),
                    Statement.of("UPDATE [S].[T] SET ([N]: 1)")));
            List<SpanData> finished = spans.getFinishedSpanItems();
            assertEquals(1, finished.size(), "the batch's BEGIN, statements and COMMIT are no operations of their own");
            assertEquals("BATCH shop", finished.get(0).getName());
            assertEquals("BATCH", attribute(finished.get(0), "db.operation.name", String.class));
            assertEquals(3L, attribute(finished.get(0), "db.operation.batch.size", Long.class));
            connection.batch(List.of(
                    Statement.of("INSERT INTO [S].[T] ([Id]: 3)"), Statement.of("INSERT INTO [S].[T] ([Id]: 4)")));
            assertEquals(
                    "BATCH INSERT shop",
                    spans.getFinishedSpanItems().get(1).getName(),
                    "a batch whose statements share their keyword names it");
            assertEquals(
                    "BATCH INSERT", attribute(spans.getFinishedSpanItems().get(1), "db.operation.name", String.class));
            connection.batch(List.of(
                    Statement.of("INSERT INTO [S].[T] ([Id]: 5)"), Statement.of("insert INTO [S].[T] ([Id]: 6)")));
            assertEquals("BATCH", attribute(spans.getFinishedSpanItems().get(2), "db.operation.name", String.class));
            assertEquals(List.of(), connection.batch(List.of()));
            SpanData empty = spans.getFinishedSpanItems().get(3);
            assertEquals("BATCH shop", empty.getName(), "an empty batch is still reported");
            assertEquals(0L, attribute(empty, "db.operation.batch.size", Long.class));
            finished = spans.getFinishedSpanItems()
                    .subList(4, spans.getFinishedSpanItems().size());
            spans.reset();
            assertTrue(finished.isEmpty());
            connection.batch(List.of(Statement.of("DELETE [S].[T] WHERE [Id] = 1")));
            SpanData single = spans.getFinishedSpanItems().get(0);
            assertEquals("DELETE shop", single.getName());
            assertNull(attribute(single, "db.operation.batch.size", Long.class));
            assertNull(
                    metric(metrics.collectAllMetrics(), "db.client.operation.duration")
                            .orElseThrow()
                            .getHistogramData()
                            .getPoints()
                            .iterator()
                            .next()
                            .getAttributes()
                            .get(AttributeKey.longKey("db.operation.batch.size")),
                    "the batch size is a span attribute only");
        }
    }

    @Test
    void aBatchsTextIsTheTextItsStatementsShareOrTheirTextsJoined() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine());
                Connection connection = Mnemic.connect(
                        server.url("shop"),
                        options(MnemicTelemetry.builder(sdk)
                                .recordQueryText(true)
                                .build()))) {
            Statement insert = Statement.of("INSERT INTO [S].[T] ([Id]: @p1)", java.util.Map.of("p1", 1));
            connection.batch(
                    List.of(insert, Statement.of("INSERT INTO [S].[T] ([Id]: @p1)", java.util.Map.of("p1", 2))));
            connection.batch(List.of(insert, Statement.of("DELETE [S].[T]")));
            connection.batch(List.of());
            List<SpanData> finished = spans.getFinishedSpanItems();
            assertEquals("INSERT INTO [S].[T] ([Id]: @p1)", attribute(finished.get(0), "db.query.text", String.class));
            assertEquals(
                    "INSERT INTO [S].[T] ([Id]: @p1); DELETE [S].[T]",
                    attribute(finished.get(1), "db.query.text", String.class));
            assertNull(attribute(finished.get(2), "db.query.text", String.class), "an empty batch has no text");
        }
    }

    @Test
    void aServerLevelConnectionNamesItsTargetByAddressAndPort() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine());
                Connection connection = connect(server, "")) {
            connection.execute("SHOW DATABASES");
            connection.execute("@@@");
            List<SpanData> finished = spans.getFinishedSpanItems();
            assertEquals("SHOW 127.0.0.1:" + server.port(), finished.get(0).getName());
            assertNull(attribute(finished.get(0), "db.namespace", String.class));
            assertEquals("127.0.0.1:" + server.port(), finished.get(1).getName());
            assertNull(attribute(finished.get(1), "db.operation.name", String.class));
        }
    }

    /**
     * A database of white space alone, framing.md's White_Space with its no-break spaces, binds no database, so its
     * spans and its pool's metrics carry no {@code db.namespace} and name the server; U+001C, which Java's own space
     * test counts, is no white space, so a database of it is bound and named.
     */
    @Test
    void aDatabaseOfWhiteSpaceIsServerLevelByTheFramingPagesWhiteSpace() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine())) {
            String address = "127.0.0.1:" + server.port();
            for (String database : List.of("%20%09", "%C2%A0", "%E2%80%87", "%E2%80%AF", "%E3%80%80")) {
                spans.reset();
                try (Connection connection = connect(server, database);
                        ConnectionPool pool = Mnemic.pool(
                                server.url(database),
                                PoolOptions.builder()
                                        .connection(options(MnemicTelemetry.create(sdk)))
                                        .build())) {
                    connection.execute("SHOW DATABASES");
                    pool.execute("SHOW DATABASES");
                    List<SpanData> finished = spans.getFinishedSpanItems();
                    assertEquals(2, finished.size(), database);
                    for (SpanData span : finished) {
                        assertEquals("SHOW " + address, span.getName(), database);
                        assertNull(attribute(span, "db.namespace", String.class), database);
                    }
                    Attributes named = metric(metrics.collectAllMetrics(), "db.client.connection.limit")
                            .orElseThrow()
                            .getLongSumData()
                            .getPoints()
                            .iterator()
                            .next()
                            .getAttributes();
                    assertNull(named.get(AttributeKey.stringKey("db.namespace")), database);
                    assertEquals(
                            address + "/",
                            named.get(AttributeKey.stringKey("db.client.connection.pool.name")),
                            database);
                }
            }
            spans.reset();
            try (Connection connection = connect(server, "%1C")) {
                connection.execute("SHOW DATABASES");
                SpanData span = spans.getFinishedSpanItems().get(0);
                assertEquals("SHOW \u001c", span.getName());
                assertEquals("\u001c", attribute(span, "db.namespace", String.class));
            }
        }
    }

    @Test
    void anOperationIsAChildOfTheActiveSpan() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine());
                Connection connection = connect(server, "shop")) {
            Span parent = sdk.getTracer("test").spanBuilder("request").startSpan();
            try (Scope scope = parent.makeCurrent()) {
                assertEquals(parent, Span.current(), scope.toString());
                connection.execute("INSERT INTO [S].[T] ([Id]: 1)");
            } finally {
                parent.end();
            }
            SpanData child = spans.getFinishedSpanItems().get(0);
            assertEquals(parent.getSpanContext().getSpanId(), child.getParentSpanId());
            assertEquals(parent.getSpanContext().getTraceId(), child.getTraceId());
        }
    }

    /** Each carries the system alone, besides what it is measured by: no server and no database. */
    @Test
    void aPoolOfSeveralServersReportsItsChoicesByTheConventionsNames() {
        Instrumentation.ServerGroupInstruments observed =
                Objects.requireNonNull(MnemicTelemetry.create(sdk).startServerGroup());
        observed.serverWaited(Duration.ofMillis(20), true, true);
        observed.serverWaited(Duration.ofMillis(40), false, true);
        observed.serverWaited(Duration.ofSeconds(2), false, false);
        observed.callMoved();
        observed.writableServerChanged();
        observed.writableServerChanged();
        observed.outcomeUnknown();
        Collection<MetricData> collected = metrics.collectAllMetrics();
        MetricData waits = metric(collected, "mnemic.client.server.wait_time").orElseThrow();
        assertEquals("s", waits.getUnit());
        Map<Attributes, Double> sums = new HashMap<>();
        for (HistogramPointData point : waits.getHistogramData().getPoints()) {
            assertEquals(BUCKETS, point.getBoundaries());
            assertEquals(1, point.getCount());
            sums.put(point.getAttributes(), point.getSum());
        }
        assertEquals(
                Map.of(
                        attributes("db.system.name", "mnemic", "mnemic.client.access", "read"),
                        0.02,
                        attributes("db.system.name", "mnemic", "mnemic.client.access", "write"),
                        0.04,
                        attributes(
                                "db.system.name", "mnemic", "mnemic.client.access", "write", "error.type", "NoServer"),
                        2.0),
                sums);
        Map.of(
                        "mnemic.client.server.moves", "{move} 1",
                        "mnemic.client.server.writable_changes", "{change} 2",
                        "mnemic.client.unknown_outcomes", "{call} 1")
                .forEach((name, counted) -> {
                    MetricData counter = metric(collected, name).orElseThrow();
                    LongPointData point =
                            counter.getLongSumData().getPoints().iterator().next();
                    assertEquals(counted, counter.getUnit() + " " + point.getValue(), name);
                    assertEquals(attributes("db.system.name", "mnemic"), point.getAttributes(), name);
                });
    }

    /** What several pools report with the same attributes is added up, which the SDK does; none of it is lost. */
    @Test
    void poolsWithTheSameAttributesAreOneMeasurement() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine())) {
            MnemicTelemetry telemetry = MnemicTelemetry.create(sdk);
            PoolOptions options = PoolOptions.builder()
                    .connection(options(telemetry))
                    .maxSize(3)
                    .build();
            ConnectionPool first = Mnemic.pool(server.url("shop"), options);
            try (ConnectionPool second = Mnemic.pool(server.url("shop"), options);
                    Connection lease = second.acquire()) {
                first.query("SHOW DATABASES").toList();
                assertTrue(lease.isOpen());
                assertEquals(List.of(1L, 1L), observed("db.client.connection.count"));
                assertEquals(List.of(6L), observed("db.client.connection.limit"));
                assertEquals(List.of(0L), observed("db.client.connection.pending_requests"));
                first.close();
                assertEquals(List.of(0L, 1L), observed("db.client.connection.count"));
                assertEquals(List.of(3L), observed("db.client.connection.limit"));
            }
            assertTrue(metric(metrics.collectAllMetrics(), "db.client.connection.count")
                    .isEmpty());
        }
    }

    private List<Long> observed(String name) {
        return metric(metrics.collectAllMetrics(), name).orElseThrow().getLongSumData().getPoints().stream()
                .map(LongPointData::getValue)
                .sorted()
                .toList();
    }

    @Test
    void aPoolReportsItsConnectionsUnderItsName() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine())) {
            ConnectionPool pool = Mnemic.pool(
                    server.url("shop"),
                    PoolOptions.builder()
                            .connection(options(MnemicTelemetry.create(sdk)))
                            .maxSize(1)
                            .acquireTimeout(Duration.ofMillis(100))
                            .name("orders")
                            .build());
            Attributes named = attributes(
                    "db.client.connection.pool.name", "orders",
                    "db.system.name", "mnemic",
                    "db.namespace", "shop",
                    "server.address", "127.0.0.1",
                    "server.port", server.port());
            try (Connection lease = pool.acquire()) {
                lease.execute("INSERT INTO [S].[T] ([Id]: 1)");
                assertThrows(PoolExhaustedException.class, pool::acquire);
                Collection<MetricData> collected = metrics.collectAllMetrics();
                List<LongPointData> counts = List.copyOf(metric(collected, "db.client.connection.count")
                        .orElseThrow()
                        .getLongSumData()
                        .getPoints());
                assertEquals(2, counts.size());
                for (LongPointData count : counts) {
                    String state = count.getAttributes().get(AttributeKey.stringKey("db.client.connection.state"));
                    assertEquals("used".equals(state) ? 1 : 0, count.getValue(), state);
                    assertEquals(
                            named.toBuilder()
                                    .put(AttributeKey.stringKey("db.client.connection.state"), state)
                                    .build(),
                            count.getAttributes());
                }
                assertEquals(
                        "{connection}",
                        metric(collected, "db.client.connection.count")
                                .orElseThrow()
                                .getUnit());
                assertTrue(metric(collected, "db.client.connection.max").isEmpty());
                LongPointData max = metric(collected, "db.client.connection.limit")
                        .orElseThrow()
                        .getLongSumData()
                        .getPoints()
                        .iterator()
                        .next();
                assertEquals(1, max.getValue());
                assertEquals(named, max.getAttributes());
                LongPointData pending = metric(collected, "db.client.connection.pending_requests")
                        .orElseThrow()
                        .getLongSumData()
                        .getPoints()
                        .iterator()
                        .next();
                assertEquals(0, pending.getValue());
                assertEquals(named, pending.getAttributes());
                assertEquals(
                        "{request}",
                        metric(collected, "db.client.connection.pending_requests")
                                .orElseThrow()
                                .getUnit());
                LongPointData timeouts = metric(collected, "db.client.connection.timeouts")
                        .orElseThrow()
                        .getLongSumData()
                        .getPoints()
                        .iterator()
                        .next();
                assertEquals(1, timeouts.getValue());
                assertEquals(named, timeouts.getAttributes());
                assertEquals(
                        "{timeout}",
                        metric(collected, "db.client.connection.timeouts")
                                .orElseThrow()
                                .getUnit());
            }
            Collection<MetricData> collected = metrics.collectAllMetrics();
            for (String name : List.of(
                    "db.client.connection.create_time",
                    "db.client.connection.wait_time",
                    "db.client.connection.use_time")) {
                MetricData histogram = metric(collected, name).orElseThrow(() -> new AssertionError(name));
                assertEquals("s", histogram.getUnit(), name);
                HistogramPointData point =
                        histogram.getHistogramData().getPoints().iterator().next();
                assertEquals(1, point.getCount(), name);
                assertEquals(named, point.getAttributes(), name);
                assertEquals(BUCKETS, point.getBoundaries(), name);
            }
            pool.close();
            assertTrue(
                    metric(metrics.collectAllMetrics(), "db.client.connection.count")
                            .isEmpty(),
                    "a closed pool observes nothing");
        }
    }
}
