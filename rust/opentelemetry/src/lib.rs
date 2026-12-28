// SPDX-License-Identifier: Apache-2.0

//! OpenTelemetry for the Mnemic client: a client span and a duration for every statement and batch, and the
//! connections of each pool, by the OpenTelemetry semantic conventions for database clients, version 1.45.0, with the
//! values every Mnemic client shares (`conventions.md#telemetry`). Beside those it counts what a pool that works with
//! several servers meets, as `mnemic.client.*`: the waits for a server, the moves to another, the takeovers of the writes
//! and the calls of unknown outcome.
//!
//! [`OpenTelemetry`] is the [`mnemic::telemetry::Telemetry`] a [`mnemic::Config`] takes. It reports under the
//! instrumentation scope `mnemic`, the client's crate as crates.io lists it, whose version is the client's release
//! and whose schema URL names the conventions' version, to the global tracer and meter providers or to the ones its
//! [`Builder`] names.
//!
//! ```no_run
//! # async fn run() -> mnemic::Result<()> {
//! let config = mnemic::Config::parse("tcps://app:secret@db.example.com/shop")?
//!     .with_telemetry(mnemic_opentelemetry::OpenTelemetry::new());
//! let shop = mnemic::Connection::connect_with(&config).await?;
//! shop.execute("FROM [Shop].[Orders] SELECT COUNT(*) AS [Count]").await?;
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use mnemic::Error;
use mnemic::telemetry::{
    Operation, OperationRecord, PoolInfo, PoolRecord, PoolStatsSource, SCHEMA_URL, SCOPE_NAME, Telemetry, error_type,
};
use opentelemetry::global::{BoxedSpan, BoxedTracer};
use opentelemetry::metrics::{Counter, Histogram, Meter, MeterProvider, ObservableUpDownCounter};
use opentelemetry::trace::{Span, SpanBuilder, SpanKind, Status, Tracer, TracerProvider};
use opentelemetry::{InstrumentationScope, KeyValue};

/// The buckets the conventions advise for `db.client.operation.duration`, in seconds.
pub const DURATION_BUCKETS: [f64; 9] = [0.001, 0.005, 0.01, 0.05, 0.1, 0.5, 1.0, 5.0, 10.0];

/// The instrumentation scope the client reports under.
#[must_use]
pub fn scope() -> InstrumentationScope {
    InstrumentationScope::builder(SCOPE_NAME).with_version(mnemic::VERSION).with_schema_url(SCHEMA_URL).build()
}

/// Reports the client to OpenTelemetry; give it to [`mnemic::Config::with_telemetry`].
pub struct OpenTelemetry {
    tracer: BoxedTracer,
    meter: Meter,
    duration: Histogram<f64>,
    query_text: bool,
}

impl std::fmt::Debug for OpenTelemetry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenTelemetry").field("query_text", &self.query_text).finish_non_exhaustive()
    }
}

impl Default for OpenTelemetry {
    fn default() -> Self {
        Self::new()
    }
}

impl OpenTelemetry {
    /// Reports to the global tracer and meter providers, without statements' text.
    #[must_use]
    pub fn new() -> Self {
        Self::builder().build()
    }

    /// A builder for other providers, or for recording statements' text.
    #[must_use]
    pub fn builder() -> Builder {
        Builder::default()
    }
}

/// How an [`OpenTelemetry`] reports: to which providers, and whether it records statements' text.
#[derive(Default)]
pub struct Builder {
    tracer: Option<BoxedTracer>,
    meter: Option<Meter>,
    query_text: bool,
}

impl std::fmt::Debug for Builder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Builder").field("query_text", &self.query_text).finish_non_exhaustive()
    }
}

impl Builder {
    /// Reports spans to this provider rather than the global one.
    #[must_use]
    pub fn with_tracer_provider<P, T>(mut self, provider: &P) -> Self
    where
        P: TracerProvider<Tracer = T>,
        T: Tracer + Send + Sync + 'static,
        T::Span: Send + Sync + 'static,
    {
        self.tracer = Some(BoxedTracer::new(Box::new(provider.tracer_with_scope(scope()))));
        self
    }

    /// Reports metrics to this provider rather than the global one.
    #[must_use]
    pub fn with_meter_provider<P: MeterProvider>(mut self, provider: &P) -> Self {
        self.meter = Some(provider.meter_with_scope(scope()));
        self
    }

    /// Records each statement's text as `db.query.text`, its parameters' names and never their values; off by
    /// default.
    #[must_use]
    pub fn with_query_text(mut self, record: bool) -> Self {
        self.query_text = record;
        self
    }

    /// The telemetry.
    #[must_use]
    pub fn build(self) -> OpenTelemetry {
        let tracer = self.tracer.unwrap_or_else(|| opentelemetry::global::tracer_with_scope(scope()));
        let meter = self.meter.unwrap_or_else(|| opentelemetry::global::meter_with_scope(scope()));
        let duration = meter
            .f64_histogram("db.client.operation.duration")
            .with_unit("s")
            .with_description("Duration of database client operations.")
            .with_boundaries(DURATION_BUCKETS.to_vec())
            .build();
        OpenTelemetry { tracer, meter, duration, query_text: self.query_text }
    }
}

/// The attribute everything the client reports has.
fn system() -> KeyValue {
    KeyValue::new("db.system.name", "mnemic")
}

/// The attributes an operation's span and its duration share.
fn shared_attributes(operation: &Operation<'_>) -> Vec<KeyValue> {
    let mut attributes = vec![system()];
    if let Some(namespace) = operation.namespace {
        attributes.push(KeyValue::new("db.namespace", namespace.to_owned()));
    }
    if let Some(name) = &operation.name {
        attributes.push(KeyValue::new("db.operation.name", name.to_string()));
    }
    attributes.push(KeyValue::new("server.address", operation.server_address.to_owned()));
    attributes.push(KeyValue::new("server.port", i64::from(operation.server_port)));
    attributes
}

impl Telemetry for OpenTelemetry {
    fn operation(&self, operation: &Operation<'_>) -> Box<dyn OperationRecord> {
        let attributes = shared_attributes(operation);
        let mut span_attributes = attributes.clone();
        if let Some(size) = operation.batch_size {
            span_attributes.push(KeyValue::new("db.operation.batch.size", i64::try_from(size).unwrap_or(i64::MAX)));
        }
        if self.query_text
            && let Some(text) = &operation.text
        {
            span_attributes.push(KeyValue::new("db.query.text", text.to_string()));
        }
        let builder =
            SpanBuilder::from_name(operation.span_name()).with_kind(SpanKind::Client).with_attributes(span_attributes);
        Box::new(Record {
            span: self.tracer.build(builder),
            attributes,
            started: Instant::now(),
            duration: self.duration.clone(),
        })
    }

    fn pool(&self, pool: &PoolInfo, stats: PoolStatsSource) -> Box<dyn PoolRecord> {
        Box::new(PoolMetrics::new(&self.meter, pool, stats))
    }
}

/// One operation's span and the start of its duration.
struct Record {
    span: BoxedSpan,
    attributes: Vec<KeyValue>,
    started: Instant,
    duration: Histogram<f64>,
}

impl OperationRecord for Record {
    fn server(&mut self, address: &str, port: u16) {
        let reached =
            [KeyValue::new("server.address", address.to_owned()), KeyValue::new("server.port", i64::from(port))];
        self.attributes.retain(|known| reached.iter().all(|new| known.key != new.key));
        self.attributes.extend(reached.clone());
        self.span.set_attributes(reached);
    }

    fn end(mut self: Box<Self>, error: Option<&Error>) {
        let mut attributes = std::mem::take(&mut self.attributes);
        if let Some(error) = error {
            let (kind, code) = error_type(error);
            let mut failed = vec![KeyValue::new("error.type", kind.into_owned())];
            if let Some(code) = code {
                failed.push(KeyValue::new("db.response.status_code", code));
            }
            self.span.set_attributes(failed.clone());
            self.span.set_status(Status::error(error.to_string()));
            attributes.extend(failed);
        }
        self.span.end();
        self.duration.record(self.started.elapsed().as_secs_f64(), &attributes);
    }
}

/// A pool's metrics: its connections by state, its size and waiting leases, read whenever metrics are collected,
/// and the times it opens connections, leases wait and hold them, and the leases that gave up; and how its calls and its
/// servers fared, without a server or a database among the attributes, since each would be a series of its own.
struct PoolMetrics {
    attributes: Vec<KeyValue>,
    create_time: Histogram<f64>,
    wait_time: Histogram<f64>,
    use_time: Histogram<f64>,
    timeouts: Counter<u64>,
    server_wait_time: Histogram<f64>,
    moves: Counter<u64>,
    writable_changes: Counter<u64>,
    unknown_outcomes: Counter<u64>,
    _observed: [ObservableUpDownCounter<i64>; 3],
}

fn count(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

impl PoolMetrics {
    fn new(meter: &Meter, pool: &PoolInfo, stats: PoolStatsSource) -> Self {
        let mut attributes = vec![KeyValue::new("db.client.connection.pool.name", pool.name.clone()), system()];
        if let Some(namespace) = &pool.namespace {
            attributes.push(KeyValue::new("db.namespace", namespace.clone()));
        }
        attributes.push(KeyValue::new("server.address", pool.server_address.clone()));
        attributes.push(KeyValue::new("server.port", i64::from(pool.server_port)));
        let with_state = |state: &'static str| {
            let mut attributes = attributes.clone();
            attributes.push(KeyValue::new("db.client.connection.state", state));
            attributes
        };
        let (idle, used) = (with_state("idle"), with_state("used"));
        let source = Arc::clone(&stats);
        let connections = meter
            .i64_observable_up_down_counter("db.client.connection.count")
            .with_unit("{connection}")
            .with_description("The number of connections that are currently in state described by the state attribute.")
            .with_callback(move |observer| {
                if let Some(stats) = source() {
                    observer.observe(count(stats.idle), &idle);
                    observer.observe(count(stats.used), &used);
                }
            })
            .build();
        let (source, shared) = (Arc::clone(&stats), attributes.clone());
        let limit = meter
            .i64_observable_up_down_counter("db.client.connection.limit")
            .with_unit("{connection}")
            .with_description("The maximum number of open connections allowed.")
            .with_callback(move |observer| {
                if let Some(stats) = source() {
                    observer.observe(count(stats.max), &shared);
                }
            })
            .build();
        let shared = attributes.clone();
        let pending = meter
            .i64_observable_up_down_counter("db.client.connection.pending_requests")
            .with_unit("{request}")
            .with_description("The number of current pending requests for an open connection.")
            .with_callback(move |observer| {
                if let Some(stats) = stats() {
                    observer.observe(count(stats.pending), &shared);
                }
            })
            .build();
        let seconds = |name: &'static str, description: &'static str| {
            meter.f64_histogram(name).with_unit("s").with_description(description).build()
        };
        let counter = |name: &'static str, unit: &'static str, description: &'static str| {
            meter.u64_counter(name).with_unit(unit).with_description(description).build()
        };
        Self {
            create_time: seconds("db.client.connection.create_time", "The time it took to create a new connection."),
            wait_time: seconds(
                "db.client.connection.wait_time",
                "The time it took to obtain an open connection from the pool.",
            ),
            use_time: seconds(
                "db.client.connection.use_time",
                "The time between borrowing a connection and returning it to the pool.",
            ),
            timeouts: counter(
                "db.client.connection.timeouts",
                "{timeout}",
                "The number of connection timeouts that have occurred trying to obtain a connection from the pool.",
            ),
            server_wait_time: meter
                .f64_histogram("mnemic.client.server.wait_time")
                .with_unit("s")
                .with_description("The time a call waited until a server fitted it.")
                .with_boundaries(DURATION_BUCKETS.to_vec())
                .build(),
            moves: counter(
                "mnemic.client.server.moves",
                "{move}",
                "The number of times a call went on at another server than its attempt before.",
            ),
            writable_changes: counter(
                "mnemic.client.server.writable_changes",
                "{change}",
                "The number of times another server took over the writes.",
            ),
            unknown_outcomes: counter(
                "mnemic.client.unknown_outcomes",
                "{call}",
                "The number of calls that failed without anybody knowing whether their work took effect.",
            ),
            attributes,
            _observed: [connections, limit, pending],
        }
    }
}

impl PoolRecord for PoolMetrics {
    fn connection_created(&self, took: Duration) {
        self.create_time.record(took.as_secs_f64(), &self.attributes);
    }

    fn lease_waited(&self, waited: Duration) {
        self.wait_time.record(waited.as_secs_f64(), &self.attributes);
    }

    fn lease_used(&self, held: Duration) {
        self.use_time.record(held.as_secs_f64(), &self.attributes);
    }

    fn lease_timed_out(&self) {
        self.timeouts.add(1, &self.attributes);
    }

    fn server_waited(&self, waited: Duration, read: bool, found: bool) {
        let access = KeyValue::new("mnemic.client.access", if read { "read" } else { "write" });
        let attributes = [system(), access, KeyValue::new("error.type", "NoServer")];
        self.server_wait_time.record(waited.as_secs_f64(), if found { &attributes[..2] } else { &attributes });
    }

    fn server_moved(&self) {
        self.moves.add(1, &[system()]);
    }

    fn writable_changed(&self) {
        self.writable_changes.add(1, &[system()]);
    }

    fn outcome_unknown(&self) {
        self.unknown_outcomes.add(1, &[system()]);
    }
}
