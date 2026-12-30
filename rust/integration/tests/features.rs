// SPDX-License-Identifier: Apache-2.0

//! Pools, transactions, batches, subscriptions and OpenTelemetry against a live server, through both APIs: a pool
//! runs work at once on several connections and resets a session its holder changed; a transaction function commits
//! and rolls back; a batch commits as one and commits nothing when a statement fails, a `COMMIT` of its own behind that
//! statement included, and one that ends with its own `COMMIT` is a success; a subscription on a pool
//! delivers a change another connection made; and the OpenTelemetry crate reports a span and a duration per
//! statement and a pool's connections. Every test fails, never skips, when the environment names no server.

use std::time::Duration;

use mnemic::{BatchStep, ChangeType, Error, Key, Notification, PoolConfig, Statement, TransactionOptions};
use mnemic_integration::{Database, servers};
use opentelemetry_sdk::metrics::{InMemoryMetricExporter, PeriodicReader, SdkMeterProvider};
use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};

const SCHEMA: [&str; 3] = [
    "BEGIN MIGRATION 0",
    "CREATE COLLECTION [Shop].[Stock] WITH SCHEMA ([Sku] STRING PRIMARY KEY, [Count] INT32 NOT NULL)",
    "COMMIT MIGRATION",
];

/// A database holding `[Shop].[Stock]`.
fn stock() -> Database {
    let database = Database::create(&servers(), "features");
    let conn = mnemic::blocking::Connection::connect_with(&database.config()).unwrap();
    for statement in SCHEMA {
        conn.execute(statement).unwrap_or_else(|e| panic!("{statement}: {e}"));
    }
    conn.close().unwrap();
    database
}

fn count(conn: &mnemic::blocking::Connection) -> i64 {
    conn.execute("FROM [Shop].[Stock] SELECT COUNT(*) AS [N]").unwrap().rows()[0].get("N").unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pool_runs_work_at_once_and_resets_what_a_holder_changed() {
    let database = stock();
    let pool = mnemic::Pool::with_config(PoolConfig::new(database.config()).with_max_connections(2)).unwrap();
    let tasks: Vec<_> = (0..6)
        .map(|i| {
            let pool = pool.clone();
            tokio::spawn(async move {
                pool.execute(mnemic::mql!("INSERT INTO [Shop].[Stock] ([Sku]: {}, [Count]: {i})", format!("S{i}")))
                    .await
            })
        })
        .collect();
    for task in tasks {
        task.await.unwrap().unwrap();
    }
    assert!(pool.stats().idle <= 2, "{:?}", pool.stats());
    let lease = pool.acquire().await.unwrap();
    lease.execute("SET STATEMENT TIMEOUT '5s'").await.unwrap();
    assert!(lease.holds_session_state());
    lease.release().await;
    let leases = [pool.acquire().await.unwrap(), pool.acquire().await.unwrap()];
    assert!(leases.iter().all(|l| !l.holds_session_state()), "every next holder gets a session like a new one");
    drop(leases);
    let total: i64 =
        pool.execute("FROM [Shop].[Stock] SELECT COUNT(*) AS [N]").await.unwrap().rows()[0].get("N").unwrap();
    assert_eq!(total, 6);
    pool.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_transaction_commits_and_rolls_back() {
    let database = stock();
    let shop = mnemic::Connection::connect_with(&database.config()).await.unwrap();
    let id = shop
        .transaction(TransactionOptions::default(), async |tx| -> mnemic::Result<Option<mnemic::Uuid>> {
            tx.execute("INSERT INTO [Shop].[Stock] ([Sku]: 'A', [Count]: 1)").await?;
            tx.execute("UPDATE [Shop].[Stock] SET ([Count]: 2) WHERE [Sku] = 'A'").await?;
            Ok(tx.id())
        })
        .await
        .unwrap();
    assert!(id.is_some());
    let failed = shop
        .transaction(TransactionOptions::default(), async |tx| -> mnemic::Result<()> {
            tx.execute("INSERT INTO [Shop].[Stock] ([Sku]: 'B', [Count]: 1)").await?;
            tx.execute("INSERT INTO [Shop].[Stock] ([Sku]: 'A', [Count]: 1)").await?;
            Ok(())
        })
        .await
        .unwrap_err();
    assert!(failed.code().is_some(), "{failed}");
    let rows = shop.execute("FROM [Shop].[Stock] ORDER BY [Sku] SELECT [Sku], [Count]").await.unwrap();
    let stock: Vec<(String, i32)> =
        rows.rows().iter().map(|r| (r.get("Sku").unwrap(), r.get("Count").unwrap())).collect();
    assert_eq!(stock, [("A".to_owned(), 2)], "the failed transaction committed nothing");
    assert!(!shop.holds_session_state() || !shop.session_state().contains(mnemic::SessionState::TRANSACTION));
    shop.close().await.unwrap();
}

/// Batches with a `COMMIT` of their own: one whose read fails in front of it, one that ends with it, and one given up at a slow
/// read behind it.
fn with_their_own_commit() -> [Vec<Statement>; 3] {
    let insert =
        |sku: &str| Statement::new("INSERT INTO [Shop].[Stock] ([Sku]: @sku, [Count]: 1)").bind("sku", &sku.to_owned());
    let slow = "FROM SERIES 1 TO 1000000 [a] CROSS JOIN SERIES 1 TO 1000000 [b] SELECT COUNT(*) AS [N]";
    let slow = Statement::new(slow).with_timeout(Duration::from_millis(500));
    let commit = || Statement::new("COMMIT");
    [
        vec![insert("A"), "FROM [Shop].[Nowhere]".into(), commit(), "BEGIN TRANSACTION".into(), insert("B")],
        vec![insert("A"), commit()],
        vec![insert("B"), commit(), slow, insert("C")],
    ]
}

/// Where a batch stopped, whose error holds the outcomes of every statement before that.
fn stopped_at(failure: &Error) -> usize {
    match failure {
        Error::Batch(batch) if batch.step() == BatchStep::Statement(batch.outcomes().len()) => batch.outcomes().len(),
        _ => panic!("a failed batch names where it stopped: {failure:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn async_a_batch_may_end_its_transaction_itself() {
    let database = stock();
    let shop = mnemic::Connection::connect_with(&database.config()).await.unwrap();
    let seen = mnemic::blocking::Connection::connect_with(&database.config()).unwrap();
    let [fails, ends, given_up] = with_their_own_commit();
    for _ in 0..20 {
        assert_eq!(stopped_at(&shop.batch(fails.clone()).await.unwrap_err()), 1);
        assert_eq!((count(&seen), shop.session_state().is_empty()), (0, true), "nothing is saved or left open");
    }
    assert_eq!(shop.batch(ends).await.unwrap().len(), 2);
    assert_eq!(count(&seen), 1);
    assert_eq!(stopped_at(&shop.batch(given_up).await.unwrap_err()), 2);
    assert_eq!(count(&seen), 2, "what the COMMIT saved stays");
    shop.close().await.unwrap();
}

#[test]
fn blocking_a_batch_may_end_its_transaction_itself() {
    let database = stock();
    let shop = mnemic::blocking::Connection::connect_with(&database.config()).unwrap();
    let seen = mnemic::blocking::Connection::connect_with(&database.config()).unwrap();
    let [fails, ends, given_up] = with_their_own_commit();
    for _ in 0..20 {
        assert_eq!(stopped_at(&shop.batch(fails.clone()).unwrap_err()), 1);
        assert_eq!((count(&seen), shop.session_state().is_empty()), (0, true), "nothing is saved or left open");
    }
    assert_eq!(shop.batch(ends).unwrap().len(), 2);
    assert_eq!(count(&seen), 1);
    assert_eq!(stopped_at(&shop.batch(given_up).unwrap_err()), 2);
    assert_eq!(count(&seen), 2, "what the COMMIT saved stays");
    shop.close().unwrap();
}

#[test]
fn a_batch_commits_as_one_and_nothing_when_a_statement_fails() {
    let database = stock();
    let shop = mnemic::blocking::Connection::connect_with(&database.config()).unwrap();
    let outcomes = shop
        .batch([
            "INSERT INTO [Shop].[Stock] ([Sku]: 'A', [Count]: 1)",
            "INSERT INTO [Shop].[Stock] ([Sku]: 'B', [Count]: 2)",
        ])
        .unwrap();
    assert_eq!(outcomes.iter().map(mnemic::Outcome::affected_count).collect::<Vec<_>>(), [Some(1), Some(1)]);
    let failure = shop
        .batch([
            "INSERT INTO [Shop].[Stock] ([Sku]: 'C', [Count]: 3)",
            "INSERT INTO [Shop].[Stock] ([Sku]: 'A', [Count]: 4)",
            "INSERT INTO [Shop].[Stock] ([Sku]: 'D', [Count]: 5)",
        ])
        .unwrap_err();
    let Error::Batch(batch) = &failure else {
        panic!("a failed batch names where it stopped: {failure:?}");
    };
    assert_eq!((batch.step(), batch.outcomes().len()), (BatchStep::Statement(1), 1));
    assert_eq!(count(&shop), 2, "the failed batch committed nothing");
    assert!(shop.batch(Vec::<&str>::new()).unwrap().is_empty());
    let pool = mnemic::blocking::Pool::with_config(PoolConfig::new(database.config())).unwrap();
    pool.transaction(TransactionOptions::default(), |tx| -> mnemic::Result<()> {
        tx.execute("UPDATE [Shop].[Stock] SET ([Count]: 9) WHERE [Sku] = 'B'")?;
        Ok(())
    })
    .unwrap();
    let nine: i32 =
        pool.execute("FROM [Shop].[Stock] WHERE [Sku] = 'B' SELECT [Count]").unwrap().rows()[0].get("Count").unwrap();
    assert_eq!(nine, 9);
    pool.close();
    shop.close().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pooled_subscription_delivers_a_change_another_connection_made() {
    let database = stock();
    let pool = mnemic::Pool::with_config(PoolConfig::new(database.config())).unwrap();
    let mut changes = pool.subscribe("SUBSCRIBE TO [Shop].[Stock]").await.unwrap();
    assert_eq!(changes.kind(), mnemic::SubscriptionKind::Change);
    pool.execute("INSERT INTO [Shop].[Stock] ([Sku]: 'A', [Count]: 1)").await.unwrap();
    let notification = tokio::time::timeout(Duration::from_secs(10), changes.next()).await.unwrap().unwrap().unwrap();
    let Notification::Change(change) = notification else {
        panic!("a change, not {notification:?}");
    };
    assert_eq!(change.collection(), "[Shop].[Stock]");
    assert_eq!(change.key(), &Key::String("A".to_owned()));
    assert_eq!(change.change_type(), ChangeType::Insert);
    changes.unsubscribe().await.unwrap();
    assert!(changes.next().await.is_none());
    drop(changes);
    pool.close().await;

    let shop = mnemic::blocking::Connection::connect_with(&database.config()).unwrap();
    let mut changes = shop.subscribe("SUBSCRIBE TO [Shop].[Stock] WHERE [Sku] = 'A'").unwrap();
    shop.execute("UPDATE [Shop].[Stock] SET ([Count]: 2) WHERE [Sku] = 'A'").unwrap();
    let Some(Ok(Some(Notification::Change(change)))) = changes.next_within(Duration::from_secs(10)) else {
        panic!("the update reached the subscription");
    };
    assert_eq!(change.change_type(), ChangeType::Update);
    drop(changes);
    shop.close().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn opentelemetry_reports_statements_and_pools() {
    let database = stock();
    let spans = InMemorySpanExporter::default();
    let metrics = InMemoryMetricExporter::default();
    let tracer = SdkTracerProvider::builder().with_simple_exporter(spans.clone()).build();
    let meter = SdkMeterProvider::builder().with_reader(PeriodicReader::builder(metrics.clone()).build()).build();
    let telemetry = mnemic_opentelemetry::OpenTelemetry::builder()
        .with_tracer_provider(&tracer)
        .with_meter_provider(&meter)
        .with_query_text(true)
        .build();
    let pool =
        mnemic::Pool::with_config(PoolConfig::new(database.config().with_telemetry(telemetry)).with_name("stock"))
            .unwrap();
    pool.execute("INSERT INTO [Shop].[Stock] ([Sku]: 'A', [Count]: 1)").await.unwrap();
    pool.execute("INSERT INTO [Shop].[Stock] ([Sku]: 'A', [Count]: 1)").await.unwrap_err();
    pool.close().await;

    let finished = spans.get_finished_spans().unwrap();
    let names: Vec<String> = finished.iter().map(|s| s.name.to_string()).collect();
    assert_eq!(names, [format!("INSERT {}", database.name), format!("INSERT {}", database.name)]);
    let failed: Vec<String> = finished[1]
        .attributes
        .iter()
        .filter(|kv| kv.key.as_str() == "error.type")
        .map(|kv| kv.value.to_string())
        .collect();
    assert_eq!(failed.len(), 1);
    assert!(failed[0].contains('/'), "a server error is named by its class and code: {failed:?}");
    meter.force_flush().unwrap();
    let mut names = Vec::new();
    for resource in metrics.get_finished_metrics().unwrap() {
        for scope in resource.scope_metrics() {
            names.extend(scope.metrics().map(|m| m.name().to_owned()));
        }
    }
    for name in ["db.client.operation.duration", "db.client.connection.count", "db.client.connection.create_time"] {
        assert!(names.iter().any(|n| n == name), "{name} in {names:?}");
    }
}
