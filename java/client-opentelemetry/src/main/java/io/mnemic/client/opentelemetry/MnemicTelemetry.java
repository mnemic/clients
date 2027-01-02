// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.opentelemetry;

import io.mnemic.client.BatchException;
import io.mnemic.client.CancelledException;
import io.mnemic.client.ConnectionException;
import io.mnemic.client.Instrumentation;
import io.mnemic.client.NoServerException;
import io.mnemic.client.PoolExhaustedException;
import io.mnemic.client.PoolStatistics;
import io.mnemic.client.ProtocolException;
import io.mnemic.client.RequestTimeoutException;
import io.mnemic.client.ServerException;
import io.mnemic.client.ShapeException;
import io.mnemic.client.TransactionOutcomeUnknownException;
import io.opentelemetry.api.OpenTelemetry;
import io.opentelemetry.api.common.AttributeKey;
import io.opentelemetry.api.common.Attributes;
import io.opentelemetry.api.common.AttributesBuilder;
import io.opentelemetry.api.metrics.DoubleHistogram;
import io.opentelemetry.api.metrics.LongCounter;
import io.opentelemetry.api.metrics.Meter;
import io.opentelemetry.api.metrics.ObservableLongUpDownCounter;
import io.opentelemetry.api.trace.Span;
import io.opentelemetry.api.trace.SpanKind;
import io.opentelemetry.api.trace.StatusCode;
import io.opentelemetry.api.trace.Tracer;
import java.lang.module.ModuleDescriptor;
import java.net.SocketTimeoutException;
import java.time.Duration;
import java.util.Collections;
import java.util.IdentityHashMap;
import java.util.List;
import java.util.Objects;
import java.util.Set;
import java.util.concurrent.TimeoutException;
import java.util.concurrent.atomic.AtomicBoolean;
import org.jspecify.annotations.Nullable;

/**
 * Reports what the client does to OpenTelemetry, by the database-client semantic conventions with the values the
 * conventions page lists: each operation (a statement, or a batch of two or more as one) is a span of kind
 * {@code CLIENT}, a child of the span active where it started, and a {@code db.client.operation.duration} measurement;
 * each pool reports the {@code db.client.connection.*} metrics under its name, and one that follows several servers the
 * {@code mnemic.client.*} metrics of its choices, which name no server. Give it to a connection or pool through
 * {@link io.mnemic.client.ConnectionOptions.Builder#instrumentation}.
 *
 * <p>A span is named {@code {db.operation.name} {target}}, or {@code {target}} for text that starts with no keyword,
 * where the target is the database, or {@code address:port} for a connection bound to none. A failure sets
 * {@code error.type} to the class and code of the error the server answered, a cancellation it answered included, such
 * as {@code Conflict/TX_CONFLICT_FWW}, and {@code db.response.status_code} to its code; a failure the server did not
 * answer sets it to the value every Mnemic client reports for it ({@link #errorType}). Either sets the span's status to
 * {@code ERROR}. The statement's text is {@code db.query.text} only when the application asks for it
 * ({@link Builder#recordQueryText}); its values never appear in it, since they are parameters.
 *
 * <p>The instrumentation scope is the client's package as Maven Central lists it, {@code io.mnemic:mnemic-client}, with
 * the client's release as its version.
 */
public final class MnemicTelemetry implements Instrumentation {
    /** The instrumentation scope: the client's package, as its registry lists it. */
    static final String SCOPE = "io.mnemic:mnemic-client";

    /** The bucket boundaries the conventions advise for database durations, in seconds. */
    static final List<Double> DURATION_BUCKETS = List.of(0.001, 0.005, 0.01, 0.05, 0.1, 0.5, 1.0, 5.0, 10.0);

    private static final AttributeKey<String> SYSTEM = AttributeKey.stringKey("db.system.name");
    private static final AttributeKey<String> NAMESPACE = AttributeKey.stringKey("db.namespace");
    private static final AttributeKey<String> OPERATION = AttributeKey.stringKey("db.operation.name");
    private static final AttributeKey<Long> BATCH_SIZE = AttributeKey.longKey("db.operation.batch.size");
    private static final AttributeKey<String> QUERY_TEXT = AttributeKey.stringKey("db.query.text");
    private static final AttributeKey<String> ERROR_TYPE = AttributeKey.stringKey("error.type");
    private static final AttributeKey<String> STATUS_CODE = AttributeKey.stringKey("db.response.status_code");
    private static final AttributeKey<String> SERVER_ADDRESS = AttributeKey.stringKey("server.address");
    private static final AttributeKey<Long> SERVER_PORT = AttributeKey.longKey("server.port");
    private static final AttributeKey<String> POOL_NAME = AttributeKey.stringKey("db.client.connection.pool.name");
    private static final AttributeKey<String> CONNECTION_STATE = AttributeKey.stringKey("db.client.connection.state");
    private static final AttributeKey<String> ACCESS = AttributeKey.stringKey("mnemic.client.access");

    private static final Attributes GROUP = Attributes.of(SYSTEM, "mnemic");
    private static final Attributes READ = GROUP.toBuilder().put(ACCESS, "read").build();
    private static final Attributes WRITE =
            GROUP.toBuilder().put(ACCESS, "write").build();

    private final Tracer tracer;
    private final Meter meter;
    private final DoubleHistogram duration;
    private final ServerGroup serverGroup;
    private final boolean recordQueryText;

    private MnemicTelemetry(OpenTelemetry openTelemetry, boolean recordQueryText) {
        String version = clientRelease();
        var tracers = openTelemetry.getTracerProvider().tracerBuilder(SCOPE);
        var meters = openTelemetry.getMeterProvider().meterBuilder(SCOPE);
        if (version != null) {
            tracers.setInstrumentationVersion(version);
            meters.setInstrumentationVersion(version);
        }
        this.tracer = tracers.build();
        this.meter = meters.build();
        this.recordQueryText = recordQueryText;
        this.duration = seconds(meter, "db.client.operation.duration", "Duration of database client operations.");
        this.serverGroup = new ServerGroup(meter);
    }

    /** Reports to the OpenTelemetry given, without recording statements' texts. */
    public static MnemicTelemetry create(OpenTelemetry openTelemetry) {
        return builder(openTelemetry).build();
    }

    /** Starts the options of a telemetry that reports to the OpenTelemetry given. */
    public static Builder builder(OpenTelemetry openTelemetry) {
        return new Builder(Objects.requireNonNull(openTelemetry, "openTelemetry"));
    }

    private static DoubleHistogram seconds(Meter meter, String name, String description) {
        return meter.histogramBuilder(name)
                .setDescription(description)
                .setUnit("s")
                .setExplicitBucketBoundariesAdvice(DURATION_BUCKETS)
                .build();
    }

    /**
     * The client's release, which its module records, or its jar's manifest on the class path; {@code null} for classes
     * that came from neither, such as a build's own output.
     */
    static @Nullable String clientRelease() {
        ModuleDescriptor descriptor = Instrumentation.class.getModule().getDescriptor();
        String version = descriptor == null ? null : descriptor.rawVersion().orElse(null);
        if (version == null) {
            Package named = Instrumentation.class.getPackage();
            version = named == null ? null : named.getImplementationVersion();
        }
        return version;
    }

    /**
     * The conventions' {@code error.type}: for an error the server answered, a cancellation it answered included, its
     * class and code, such as {@code Conflict/TX_CONFLICT_FWW}, as for the SessionTerminated notice's
     * {@code SessionTerminatedException} and the SessionEnded notice's {@code SessionEndedException}, which fail every
     * later statement too; for a commit written and never answered, the connection's failure; otherwise {@code Timeout} for a
     * request's or batch's own timeout the client settled without a server error and for a connection that ended
     * because a bound of the client's passed, {@code Cancelled} for the application's own cancellation,
     * {@code ProtocolFault}, {@code ConnectionFailed}, {@code PoolExhausted}, and {@code Refused} for a statement the
     * client refused before sending it for what it holds ({@link IllegalArgumentException}), or for a limit or on a
     * handle the application finished ({@link IllegalStateException}); {@code _OTHER} for any other failure. A
     * statement refused because its connection had already ended throws the end's own exception, so it reports that
     * end.
     */
    static String errorType(Throwable failure) {
        Throwable reported = reported(failure);
        ServerException server = answered(reported);
        if (server != null) {
            return server.errorClass().mqlName() + "/" + server.code();
        }
        return switch (reported) {
            case RequestTimeoutException timedOut -> "Timeout";
            case CancelledException cancelled -> "Cancelled";
            case ProtocolException fault -> "ProtocolFault";
            case ConnectionException lost -> timedOut(lost) ? "Timeout" : "ConnectionFailed";
            case PoolExhaustedException exhausted -> "PoolExhausted";
            case NoServerException none -> "NoServer";
            case ShapeException shape -> "_OTHER";
            case IllegalArgumentException refused -> "Refused";
            case IllegalStateException finished -> "Refused";
            default -> "_OTHER";
        };
    }

    /**
     * The failure telemetry names: a batch's own, and the connection's for a commit written and never answered, to which
     * the server answered nothing.
     */
    private static Throwable reported(Throwable failure) {
        if (failure instanceof BatchException stopped) {
            return stopped.failure();
        }
        Throwable lost = failure instanceof TransactionOutcomeUnknownException ? failure.getCause() : null;
        return lost == null ? failure : lost;
    }

    /**
     * The error the server answered that a failure reports: the failure itself, or for a cancellation the server's
     * answer it carries, as its cause or beside an interruption.
     */
    private static @Nullable ServerException answered(Throwable failure) {
        return switch (failure) {
            case ServerException server -> server;
            case CancelledException cancelled -> cancelled.serverError().orElse(null);
            default -> null;
        };
    }

    /** Whether a connection failed because a bound of the client's passed: a timeout is among its causes. */
    private static boolean timedOut(ConnectionException failure) {
        Set<Throwable> seen = Collections.newSetFromMap(new IdentityHashMap<>());
        for (Throwable each = failure; each != null && seen.add(each); each = each.getCause()) {
            if (each instanceof TimeoutException || each instanceof SocketTimeoutException) {
                return true;
            }
        }
        return false;
    }

    @Override
    public Instrumentation.Operation startOperation(OperationInfo operation) {
        AttributesBuilder measured = Attributes.builder()
                .put(SYSTEM, "mnemic")
                .put(SERVER_ADDRESS, operation.serverAddress())
                .put(SERVER_PORT, (long) operation.serverPort());
        // The client reports a server-level connection's database empty, white space alone included, by the framing
        // page's White_Space, which String.isBlank does not test.
        boolean bound = !operation.database().isEmpty();
        if (bound) {
            measured.put(NAMESPACE, operation.database());
        }
        String name = operation.name();
        if (name != null) {
            measured.put(OPERATION, name);
        }
        Attributes attributes = measured.build();
        String target = bound
                ? operation.database()
                : (operation.serverAddress().contains(":")
                                ? "[" + operation.serverAddress() + "]"
                                : operation.serverAddress())
                        + ":" + operation.serverPort();
        var span = tracer.spanBuilder(name == null ? target : name + " " + target)
                .setSpanKind(SpanKind.CLIENT)
                .setAllAttributes(attributes);
        Integer batchSize = operation.batchSize();
        if (batchSize != null) {
            span.setAttribute(BATCH_SIZE, batchSize.longValue());
        }
        String text = operation.text();
        if (recordQueryText && text != null) {
            span.setAttribute(QUERY_TEXT, text);
        }
        return new Measured(span.startSpan(), attributes, System.nanoTime());
    }

    @Override
    public PoolInstruments startPool(PoolInfo pool) {
        return new Pool(pool);
    }

    @Override
    public ServerGroupInstruments startServerGroup() {
        return serverGroup;
    }

    /** The choices of every pool that follows several servers. */
    private static final class ServerGroup implements ServerGroupInstruments {
        private final DoubleHistogram waitTime;
        private final LongCounter moves;
        private final LongCounter changes;
        private final LongCounter unknown;

        ServerGroup(Meter meter) {
            this.waitTime = seconds(
                    meter, "mnemic.client.server.wait_time", "The time a call waited until a server fitted it.");
            this.moves = counter(
                    meter,
                    "mnemic.client.server.moves",
                    "{move}",
                    "The number of times a call went on at another server than its attempt before.");
            this.changes = counter(
                    meter,
                    "mnemic.client.server.writable_changes",
                    "{change}",
                    "The number of times a pool saw another server take over the writes.");
            this.unknown = counter(
                    meter,
                    "mnemic.client.unknown_outcomes",
                    "{call}",
                    "The number of calls that failed without anybody knowing whether their work took effect.");
        }

        private static LongCounter counter(Meter meter, String name, String unit, String description) {
            return meter.counterBuilder(name)
                    .setDescription(description)
                    .setUnit(unit)
                    .build();
        }

        @Override
        public void serverWaited(Duration time, boolean read, boolean found) {
            Attributes access = read ? READ : WRITE;
            waitTime.record(
                    time.toNanos() / 1e9,
                    found
                            ? access
                            : access.toBuilder().put(ERROR_TYPE, "NoServer").build());
        }

        @Override
        public void callMoved() {
            moves.add(1, GROUP);
        }

        @Override
        public void writableServerChanged() {
            changes.add(1, GROUP);
        }

        @Override
        public void outcomeUnknown() {
            unknown.add(1, GROUP);
        }
    }

    /** One operation in flight: its span, and its duration when it ends. */
    private final class Measured implements Instrumentation.Operation {
        private final Span span;
        private final Attributes attributes;
        private final long started;
        private final AtomicBoolean ended = new AtomicBoolean();

        Measured(Span span, Attributes attributes, long started) {
            this.span = span;
            this.attributes = attributes;
            this.started = started;
        }

        @Override
        public void end(@Nullable Throwable failure) {
            if (!ended.compareAndSet(false, true)) {
                return;
            }
            long elapsed = System.nanoTime() - started;
            Attributes measured = attributes;
            if (failure != null) {
                String type = errorType(failure);
                AttributesBuilder failed = attributes.toBuilder().put(ERROR_TYPE, type);
                span.setAttribute(ERROR_TYPE, type);
                ServerException server = answered(reported(failure));
                if (server != null) {
                    failed.put(STATUS_CODE, server.code());
                    span.setAttribute(STATUS_CODE, server.code());
                }
                String message = failure.getMessage();
                span.setStatus(StatusCode.ERROR, message == null ? type : message);
                measured = failed.build();
            }
            span.end();
            duration.record(elapsed / 1e9, measured);
        }
    }

    /** The metrics of one pool, observing its counts until it closes. */
    private final class Pool implements PoolInstruments {
        private final Attributes named;
        private final DoubleHistogram createTime;
        private final DoubleHistogram waitTime;
        private final DoubleHistogram useTime;
        private final LongCounter timeouts;
        private final List<ObservableLongUpDownCounter> observed;

        Pool(PoolInfo pool) {
            AttributesBuilder naming =
                    Attributes.builder().put(POOL_NAME, pool.name()).put(SYSTEM, "mnemic");
            if (!pool.database().isEmpty()) {
                naming.put(NAMESPACE, pool.database());
            }
            this.named = naming.put(SERVER_ADDRESS, pool.serverAddress())
                    .put(SERVER_PORT, (long) pool.serverPort())
                    .build();
            Attributes idle = named.toBuilder().put(CONNECTION_STATE, "idle").build();
            Attributes used = named.toBuilder().put(CONNECTION_STATE, "used").build();
            this.observed = List.of(
                    meter.upDownCounterBuilder("db.client.connection.count")
                            .setDescription(
                                    "The number of connections that are currently in the state described by the state"
                                            + " attribute.")
                            .setUnit("{connection}")
                            .buildWithCallback(measurement -> {
                                PoolStatistics now = pool.counts().get();
                                measurement.record(now.idle(), idle);
                                measurement.record(now.used(), used);
                            }),
                    meter.upDownCounterBuilder("db.client.connection.limit")
                            .setDescription("The maximum number of open connections allowed.")
                            .setUnit("{connection}")
                            .buildWithCallback(measurement -> measurement.record(pool.maxSize(), named)),
                    meter.upDownCounterBuilder("db.client.connection.pending_requests")
                            .setDescription("The number of current pending requests for an open connection.")
                            .setUnit("{request}")
                            .buildWithCallback(measurement ->
                                    measurement.record(pool.counts().get().pending(), named)));
            this.createTime =
                    seconds(meter, "db.client.connection.create_time", "The time it took to create a new connection.");
            this.waitTime = seconds(
                    meter,
                    "db.client.connection.wait_time",
                    "The time it took to obtain an open connection from the pool.");
            this.useTime = seconds(
                    meter,
                    "db.client.connection.use_time",
                    "The time between borrowing a connection and returning it to the pool.");
            this.timeouts = meter.counterBuilder("db.client.connection.timeouts")
                    .setDescription("The number of connection timeouts that have occurred trying to obtain a connection"
                            + " from the pool.")
                    .setUnit("{timeout}")
                    .build();
        }

        @Override
        public void connectionCreated(Duration time) {
            createTime.record(time.toNanos() / 1e9, named);
        }

        @Override
        public void acquireWaited(Duration time) {
            waitTime.record(time.toNanos() / 1e9, named);
        }

        @Override
        public void connectionUsed(Duration time) {
            useTime.record(time.toNanos() / 1e9, named);
        }

        @Override
        public void acquireTimedOut() {
            timeouts.add(1, named);
        }

        @Override
        public void close() {
            for (ObservableLongUpDownCounter each : observed) {
                each.close();
            }
        }
    }

    /** The options of a {@link MnemicTelemetry}. */
    public static final class Builder {
        private final OpenTelemetry openTelemetry;
        private boolean recordQueryText;

        private Builder(OpenTelemetry openTelemetry) {
            this.openTelemetry = openTelemetry;
        }

        /**
         * Whether each span records its statement's text as {@code db.query.text}; off by default. A batch's text is the
         * text all its statements have, or their texts joined by {@code ; }, and an empty batch has none.
         */
        public Builder recordQueryText(boolean record) {
            this.recordQueryText = record;
            return this;
        }

        /** The telemetry these options describe. */
        public MnemicTelemetry build() {
            return new MnemicTelemetry(openTelemetry, recordQueryText);
        }
    }
}
