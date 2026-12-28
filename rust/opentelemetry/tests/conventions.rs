// SPDX-License-Identifier: Apache-2.0

//! The OpenTelemetry this crate reports, through the SDK's in-memory exporters (`conventions.md#telemetry`): CLIENT
//! spans named by the operation and its target under the scope `mnemic`, the conventions' attributes, `error.type` and
//! `db.response.status_code` for a failure, `db.query.text` only when asked for, the duration histogram with the
//! span's attributes but the text and the batch size, and a pool's metrics with their units and attributes.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use mnemic::telemetry::{Operation, PoolInfo, PoolStats, Telemetry};
use mnemic_opentelemetry::{DURATION_BUCKETS, OpenTelemetry};
use opentelemetry::KeyValue;
use opentelemetry::trace::{SpanKind, Status};
use opentelemetry_sdk::metrics::data::{AggregatedMetrics, MetricData};
use opentelemetry_sdk::metrics::{InMemoryMetricExporter, PeriodicReader, SdkMeterProvider};
use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};

struct Providers {
    spans: InMemorySpanExporter,
    metrics: InMemoryMetricExporter,
    tracer: SdkTracerProvider,
    meter: SdkMeterProvider,
}

fn providers() -> Providers {
    let spans = InMemorySpanExporter::default();
    let metrics = InMemoryMetricExporter::default();
    let tracer = SdkTracerProvider::builder().with_simple_exporter(spans.clone()).build();
    let meter = SdkMeterProvider::builder().with_reader(PeriodicReader::builder(metrics.clone()).build()).build();
    Providers { spans, metrics, tracer, meter }
}

fn attributes(list: &[KeyValue]) -> BTreeMap<String, String> {
    list.iter().map(|kv| (kv.key.to_string(), kv.value.to_string())).collect()
}

fn operation<'a>(name: Option<&'a str>, batch: Option<usize>, text: &'a str) -> Operation<'a> {
    Operation {
        name: name.map(Cow::Borrowed),
        batch_size: batch,
        namespace: Some("shop"),
        server_address: "db.example.com",
        server_port: 5150,
        text: Some(Cow::Borrowed(text)),
    }
}

/// A server error, as a statement could fail with.
fn conflict() -> mnemic::Error {
    let mut body = 7u32.to_le_bytes().to_vec();
    body.push(0);
    body.extend_from_slice(&7u16.to_le_bytes());
    body.extend_from_slice(b"refused");
    body.push(2);
    body.push(15);
    body.extend_from_slice(b"TX_CONFLICT_FWW");
    mnemic::Error::Server(mnemic::protocol::ErrorFrame::parse(&body, false).unwrap().to_error())
}

#[test]
fn spans_follow_the_conventions() {
    let p = providers();
    let telemetry = OpenTelemetry::builder().with_tracer_provider(&p.tracer).with_meter_provider(&p.meter).build();
    telemetry.operation(&operation(Some("insert"), None, "insert INTO [A].[B] ([Id]: @id)")).end(None);
    telemetry
        .operation(&operation(Some("BATCH INSERT"), Some(2), "INSERT INTO [A].[B] ([Id]: 1)"))
        .end(Some(&conflict()));
    let refused = mnemic::Config::parse("ftp://db.example.com").unwrap_err();
    telemetry.operation(&operation(None, None, "(1)")).end(Some(&refused));

    let spans = p.spans.get_finished_spans().unwrap();
    assert_eq!(
        spans.iter().map(|s| s.name.to_string()).collect::<Vec<_>>(),
        ["insert shop", "BATCH INSERT shop", "shop"]
    );
    for span in &spans {
        assert_eq!(span.span_kind, SpanKind::Client);
        assert_eq!(span.instrumentation_scope.name(), "mnemic");
        assert_eq!(span.instrumentation_scope.version(), Some(mnemic::VERSION));
        assert_eq!(span.instrumentation_scope.schema_url(), Some("https://opentelemetry.io/schemas/1.45.0"));
    }
    let first = attributes(&spans[0].attributes);
    let expected: BTreeMap<String, String> = [
        ("db.system.name", "mnemic"),
        ("db.namespace", "shop"),
        ("db.operation.name", "insert"),
        ("server.address", "db.example.com"),
        ("server.port", "5150"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect();
    assert_eq!(first, expected, "no text without the opt-in, and no error on a success");
    assert_eq!(spans[0].status, Status::Unset);
    let batch = attributes(&spans[1].attributes);
    assert_eq!(batch["db.operation.batch.size"], "2");
    assert_eq!(batch["error.type"], "Conflict/TX_CONFLICT_FWW");
    assert_eq!(batch["db.response.status_code"], "TX_CONFLICT_FWW");
    assert!(matches!(spans[1].status, Status::Error { .. }));
    let refused = attributes(&spans[2].attributes);
    assert_eq!((refused["error.type"].as_str(), refused.get("db.response.status_code")), ("Refused", None));
    assert!(!refused.contains_key("db.operation.name"));
}

#[test]
fn the_text_is_recorded_only_when_asked_for_and_never_on_the_duration() {
    let p = providers();
    let telemetry = OpenTelemetry::builder()
        .with_tracer_provider(&p.tracer)
        .with_meter_provider(&p.meter)
        .with_query_text(true)
        .build();
    telemetry.operation(&operation(Some("BATCH"), Some(0), "")).end(None);
    telemetry.operation(&operation(Some("FROM"), None, "FROM [A].[B] WHERE [Id] = @id")).end(None);
    let spans = p.spans.get_finished_spans().unwrap();
    assert_eq!(attributes(&spans[1].attributes)["db.query.text"], "FROM [A].[B] WHERE [Id] = @id");
    assert_eq!(attributes(&spans[0].attributes)["db.operation.batch.size"], "0");

    p.meter.force_flush().unwrap();
    let mut seen = false;
    for resource in p.metrics.get_finished_metrics().unwrap() {
        for scope in resource.scope_metrics() {
            assert_eq!(scope.scope().name(), "mnemic");
            for metric in scope.metrics() {
                assert_eq!(metric.name(), "db.client.operation.duration");
                assert_eq!(metric.unit(), "s");
                let AggregatedMetrics::F64(MetricData::Histogram(histogram)) = metric.data() else {
                    panic!("the duration is an f64 histogram");
                };
                for point in histogram.data_points() {
                    seen = true;
                    assert_eq!(point.bounds().collect::<Vec<_>>(), DURATION_BUCKETS);
                    let keys: Vec<String> = point.attributes().map(|kv| kv.key.to_string()).collect();
                    assert!(keys.contains(&"db.operation.name".to_owned()), "{keys:?}");
                    assert!(!keys.iter().any(|k| k == "db.query.text" || k == "db.operation.batch.size"), "{keys:?}");
                }
            }
        }
    }
    assert!(seen, "the duration was recorded");
}

#[test]
fn a_pools_metrics_carry_its_name_and_its_connections_attributes() {
    let p = providers();
    let telemetry = OpenTelemetry::builder().with_tracer_provider(&p.tracer).with_meter_provider(&p.meter).build();
    let info = PoolInfo {
        name: "shop".into(),
        namespace: Some("shop".into()),
        server_address: "db.example.com".into(),
        server_port: 5150,
    };
    let stats = PoolStats { idle: 3, used: 2, opening: 1, pending: 4, max: 16 };
    let record = telemetry.pool(&info, Arc::new(move || Some(stats)));
    record.connection_created(Duration::from_millis(5));
    record.lease_waited(Duration::from_millis(1));
    record.lease_used(Duration::from_millis(9));
    record.lease_timed_out();
    record.server_waited(Duration::from_millis(2), true, true);
    record.server_waited(Duration::from_secs(15), false, false);
    record.server_moved();
    record.writable_changed();
    record.outcome_unknown();
    p.meter.force_flush().unwrap();

    let mut found = BTreeMap::new();
    for resource in p.metrics.get_finished_metrics().unwrap() {
        for scope in resource.scope_metrics() {
            for metric in scope.metrics() {
                let points: Vec<(BTreeMap<String, String>, String)> = match metric.data() {
                    AggregatedMetrics::I64(MetricData::Sum(sum)) => sum
                        .data_points()
                        .map(|d| (attributes(&d.attributes().cloned().collect::<Vec<_>>()), d.value().to_string()))
                        .collect(),
                    AggregatedMetrics::U64(MetricData::Sum(sum)) => sum
                        .data_points()
                        .map(|d| (attributes(&d.attributes().cloned().collect::<Vec<_>>()), d.value().to_string()))
                        .collect(),
                    AggregatedMetrics::F64(MetricData::Histogram(h)) => h
                        .data_points()
                        .map(|d| (attributes(&d.attributes().cloned().collect::<Vec<_>>()), d.count().to_string()))
                        .collect(),
                    other => panic!("an unexpected aggregation {other:?}"),
                };
                found.insert(metric.name().to_owned(), (metric.unit().to_owned(), points));
            }
        }
    }
    let units: BTreeMap<&str, &str> = found.iter().map(|(name, (unit, _))| (name.as_str(), unit.as_str())).collect();
    assert_eq!(
        units,
        BTreeMap::from([
            ("db.client.connection.count", "{connection}"),
            ("db.client.connection.create_time", "s"),
            ("db.client.connection.limit", "{connection}"),
            ("db.client.connection.pending_requests", "{request}"),
            ("db.client.connection.timeouts", "{timeout}"),
            ("db.client.connection.use_time", "s"),
            ("db.client.connection.wait_time", "s"),
            ("mnemic.client.server.moves", "{move}"),
            ("mnemic.client.server.wait_time", "s"),
            ("mnemic.client.server.writable_changes", "{change}"),
            ("mnemic.client.unknown_outcomes", "{call}"),
        ])
    );
    let by_state: BTreeMap<String, String> = found["db.client.connection.count"]
        .1
        .iter()
        .map(|(attrs, value)| (attrs["db.client.connection.state"].clone(), value.clone()))
        .collect();
    assert_eq!(by_state, BTreeMap::from([("idle".to_owned(), "3".to_owned()), ("used".to_owned(), "2".to_owned())]));
    assert_eq!(found["db.client.connection.limit"].1[0].1, "16");
    assert_eq!(found["db.client.connection.pending_requests"].1[0].1, "4");
    assert_eq!(found["db.client.connection.timeouts"].1[0].1, "1");
    // These name no server and no database.
    let named = |more: &[(&str, &str)]| -> BTreeMap<String, String> {
        let all = [("db.system.name", "mnemic")];
        all.iter().chain(more).map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect()
    };
    for name in ["server.moves", "server.writable_changes", "unknown_outcomes"] {
        assert_eq!(found[&format!("mnemic.client.{name}")].1, [(named(&[]), "1".to_owned())], "{name}");
    }
    let waits: Vec<_> = found["mnemic.client.server.wait_time"].1.iter().map(|(attributes, _)| attributes).collect();
    assert_eq!(waits.len(), 2);
    assert!(waits.contains(&&named(&[("mnemic.client.access", "read")])), "{waits:?}");
    let none = named(&[("mnemic.client.access", "write"), ("error.type", "NoServer")]);
    assert!(waits.contains(&&none), "{waits:?}");
    let shared = &found["db.client.connection.create_time"].1[0].0;
    for (key, value) in [
        ("db.client.connection.pool.name", "shop"),
        ("db.system.name", "mnemic"),
        ("db.namespace", "shop"),
        ("server.address", "db.example.com"),
        ("server.port", "5150"),
    ] {
        assert_eq!(shared[key], value);
    }
}
