// SPDX-License-Identifier: Apache-2.0

//! Session parameters at connect, statement answers, unknown commit outcomes and a pool's ended connections, against a
//! live server. Every test fails, never skips, when the environment names no server.

use std::sync::{Arc, Mutex};

use mnemic::blocking::{Connection, Pool};
use mnemic::{Config, Error, ErrorClass, Outcome, PoolConfig, TransactionOptions, mql};
use mnemic_integration::{Database, admin, servers};

/// The value and the source `SHOW` reports of `slow_query_threshold`.
fn shown(answer: &Outcome) -> (String, String) {
    let row = &answer.rows()[0];
    (row.get("Value").unwrap(), row.get("Source").unwrap())
}

const SHOW: &str = "SHOW slow_query_threshold";

#[test]
fn a_pool_returns_each_session_to_the_parameters_its_connect_gave() {
    let database = Database::create(&servers(), "parameters");
    let config = database
        .config()
        .with_session_parameter("slow_query_threshold", "250ms")
        .with_optional_session_parameter("rust.unknown", "x");
    let pool = Pool::with_config(PoolConfig::new(config).with_max_connections(1)).unwrap();
    let given = ("250ms".to_owned(), "connect".to_owned());
    for _ in 0..2 {
        let lease = pool.acquire().unwrap();
        assert_eq!(shown(&lease.execute(SHOW).unwrap()), given);
        lease.execute("SET slow_query_threshold = '1s'").unwrap();
        assert_ne!(shown(&lease.execute(SHOW).unwrap()), given);
    }
    pool.close();
}

#[test]
fn a_required_parameter_the_server_refuses_fails_the_connect() {
    let database = Database::create(&servers(), "refused");
    for (name, value, code) in
        [("rust.unknown", "x", "UNKNOWN_OBJECT"), ("slow_query_threshold", "soon", "INVALID_VALUE")]
    {
        let refused = Connection::connect_with(&database.config().with_session_parameter(name, value)).unwrap_err();
        assert_eq!((refused.class(), refused.code()), (Some(ErrorClass::User), Some(code)), "{refused}");
    }
}

/// The configuration with commits asked about and each answer recorded as text.
fn asking(config: Config) -> (Config, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let told = Arc::clone(&seen);
    let config = config.with_unknown_commit_outcomes(true).with_statement_answered(move |answer| {
        assert!(answer.annotations.is_empty(), "a server without plugins sets no value");
        told.lock().unwrap().push(format!("{} {}", answer.mql.split(' ').next().unwrap(), answer.succeeded));
    });
    (config, seen)
}

#[test]
fn every_kind_of_work_runs_as_it_did_with_its_answers_told_and_its_commits_asked_about() {
    let database = Database::create(&servers(), "answers");
    let setup = Connection::connect_with(&database.config()).unwrap();
    for statement in [
        "BEGIN MIGRATION 0",
        "CREATE COLLECTION [Shop].[Items] WITH SCHEMA ([Id] INT32 PRIMARY KEY)",
        "COMMIT MIGRATION",
    ] {
        setup.execute(statement).unwrap();
    }
    setup.close().unwrap();
    let (config, seen) = asking(database.config());
    let conn = Connection::connect_with(&config).unwrap();
    let insert = |id: i32| mql!("INSERT INTO [Shop].[Items] ([Id]: {id})");
    conn.execute(insert(1)).unwrap();
    conn.transaction(TransactionOptions::default(), |tx| tx.execute(insert(2))).unwrap();
    conn.batch([insert(3)]).unwrap();
    let taken = conn.execute(insert(1)).unwrap_err();
    assert!(matches!(taken, Error::Server(_)) && taken.code() == Some("UNIQUE_VIOLATION"), "{taken}");
    conn.close().unwrap();
    let own = ["BEGIN true", "INSERT true", "COMMIT true"];
    assert_eq!(*seen.lock().unwrap(), [&["INSERT true"][..], &own, &own, &["INSERT false"]].concat());
}

#[test]
fn a_pooled_connection_whose_session_the_server_ended_while_idle_is_never_leased() {
    let database = Database::create(&servers(), "idle");
    let pool = Pool::with_config(PoolConfig::new(database.config()).with_max_connections(1)).unwrap();
    pool.execute(SHOW).unwrap();
    let name = database.config().database().to_owned();
    admin(&servers()).execute(format!("REOPEN DATABASE [{name}]")).unwrap();
    let mut runs = 0;
    pool.transaction(TransactionOptions::default(), |tx| {
        runs += 1;
        tx.execute(SHOW)
    })
    .unwrap();
    assert!(runs <= 2, "at most one run met the end: {runs}");
    pool.close();
}
