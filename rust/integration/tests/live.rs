// SPDX-License-Identifier: Apache-2.0

//! The client against a live server: `results.json` on a fresh database through both APIs, the server scenarios of
//! `sessions.json` without a gate over raw sockets, a wrong password, a missing database, values of every scalar type
//! through parameters, and columns an alias names in another case, which a model matches as MQL compares names and a
//! row only by their exact names; TLS is `tls.rs`'s. Every test fails, never skips, when the environment names no
//! server.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use mnemic::{Error, ErrorClass, ResultSchema, Row, Statement};
use mnemic_integration::{Database, Servers, admin, config, servers, unique};
use mnemic_kit::{
    Json, StepKind, compare_row, int_of, parameters_of, read, schema_json, server_fields, sessions, str_of, to_hex,
    wire,
};

/// The values a server chose, bound at their first place in `varies`.
#[derive(Default)]
struct Bindings {
    varies: Vec<String>,
    bound: HashMap<String, Json>,
}

impl Bindings {
    fn new(varies: &[String]) -> Self {
        Self { varies: varies.to_vec(), bound: HashMap::new() }
    }

    fn varies_under(&self, prefix: &str) -> bool {
        self.varies.iter().any(|p| p.starts_with(&format!("{prefix}/")))
    }

    /// Compares a live value with the kit's, binding it instead at a place `varies` lists.
    fn check(&mut self, pointer: &str, kit: &Json, live: &Json) {
        if !self.varies.iter().any(|p| p == pointer) {
            assert_eq!(live, kit, "{pointer}");
            return;
        }
        let key = kit.to_string();
        match self.bound.get(&key) {
            Some(bound) => assert_eq!(live, bound, "{pointer}: bound earlier"),
            None => {
                self.bound.insert(key, live.clone());
            }
        }
    }
}

/// The cases whose rows carry `Meta`, whose `CreatedAt` the server's clock writes and an online run leaves
/// uncompared (`conformance.md#results-against-a-live-server`).
const CLOCK_CASES: [&str; 2] = ["a polymorphic collection's rows", "subtype fields added after the rows were written"];

fn case_statement(case: &Json) -> Statement {
    let mut statement = Statement::new(str_of(&case["mql"]));
    for parameter in parameters_of(&case["parameters"]) {
        statement = statement.bind(&parameter.name, &parameter.value);
    }
    let options = &case["options"];
    if options["includeTotalCount"] == Json::Bool(true) {
        statement = statement.with_total_count();
    }
    if options["readSources"] == Json::Bool(true) {
        statement = statement.with_read_sources();
    }
    if let Some(offset) = options.get("pageOffset") {
        let offset = u32::try_from(int_of(offset)).unwrap();
        statement = statement.with_page(offset, u32::try_from(int_of(&options["pageLimit"])).unwrap());
    }
    statement
}

/// Checks one case's live answer: its schema, `varies` bound, its rows and its end.
fn check_case(case: &Json, schema: &ResultSchema, rows: &[Row], completed: bool, total: Option<i64>) {
    let name = str_of(&case["name"]);
    let mut expected = case["expected"].clone();
    let live = schema_json(schema);
    let mut bindings =
        Bindings::new(&case["varies"].as_array().unwrap().iter().map(|p| str_of(p).to_owned()).collect::<Vec<_>>());
    for pointer in bindings.varies.clone() {
        let place = pointer.strip_prefix("/expected").expect("a place in expected");
        let live_value = live.pointer(place.strip_prefix("/schema").unwrap()).cloned().unwrap_or(Json::Null);
        bindings.check(&pointer, expected.pointer(place).unwrap(), &live_value);
        *expected.pointer_mut(place).unwrap() = live_value;
    }
    assert_eq!(live, expected["schema"], "{name}: the schema");
    let wanted = expected["rows"].as_array().unwrap();
    assert_eq!(rows.len(), wanted.len(), "{name}: the row count");
    let extensions = expected.get("extensions").and_then(Json::as_array).cloned();
    for (i, row) in rows.iter().enumerate() {
        let mut want = wanted[i].clone();
        if CLOCK_CASES.contains(&name)
            && let Some(mnemic::Value::Object(meta)) = row.value("Meta")
            && let Some(mnemic::Value::DateTime(created)) = meta.get("CreatedAt")
        {
            want["Meta"]["CreatedAt"] = Json::String(created.to_string());
        }
        compare_row(schema, &row.clone().into_inner(), &want, extensions.as_ref().map(|e| &e[i]))
            .unwrap_or_else(|e| panic!("{name}: row {i}: {e}"));
    }
    let end = &case["end"];
    assert_eq!(completed, end["statementOutcome"] == Json::Bool(true), "{name}: the statement outcome");
    assert_eq!(total.unwrap_or(-1), int_of(&end["totalCount"]), "{name}: the total count");
}

fn results_setup(servers: &Servers) -> (Database, Json) {
    let kit = read("results.json");
    let database = Database::create(servers, "rust_kit");
    let conn = mnemic::blocking::Connection::connect_with(&database.config()).unwrap();
    for statement in kit["setup"].as_array().unwrap() {
        conn.execute(str_of(statement)).unwrap_or_else(|e| panic!("{statement}: {e}"));
    }
    (database, kit)
}

#[tokio::test(flavor = "multi_thread")]
async fn results_online_async() {
    let servers = servers();
    let (database, kit) = results_setup(&servers);
    let conn = mnemic::Connection::connect_with(&database.config()).await.unwrap();
    for case in kit["cases"].as_array().unwrap() {
        let mut rows = conn.query(case_statement(case)).await.unwrap_or_else(|e| panic!("{}: {e}", case["name"]));
        let schema = rows.schema().cloned().expect("an answer with rows");
        let mut read = Vec::new();
        while let Some(row) = rows.next().await {
            read.push(row.unwrap());
        }
        let outcome = rows.outcome().unwrap();
        check_case(case, &schema, &read, outcome.is_statement_outcome(), outcome.total_count());
    }
    conn.close().await.unwrap();
}

#[test]
fn results_online_blocking() {
    let servers = servers();
    let (database, kit) = results_setup(&servers);
    let conn = mnemic::blocking::Connection::connect_with(&database.config()).unwrap();
    for case in kit["cases"].as_array().unwrap() {
        let outcome = conn.execute(case_statement(case)).unwrap_or_else(|e| panic!("{}: {e}", case["name"]));
        let schema = outcome.schema().cloned().expect("an answer with rows");
        check_case(case, &schema, outcome.rows(), outcome.is_statement_outcome(), outcome.total_count());
    }
    conn.close().unwrap();
}

fn read_frame(socket: &mut TcpStream) -> Option<Vec<u8>> {
    let mut header = [0u8; 4];
    socket.read_exact(&mut header).ok()?;
    let mut body = vec![0u8; usize::try_from(u32::from_le_bytes(header)).unwrap()];
    socket.read_exact(&mut body).expect("the stream ended inside a frame");
    let mut frame = header.to_vec();
    frame.extend_from_slice(&body);
    Some(frame)
}

/// How a live run rewrites the frames it sends: the server's root password for the kit's, and a database of its own
/// name for `setup.database` (`conformance.md#the-databases-name`).
struct Rewrite<'a> {
    kit_root: &'a str,
    password: &'a str,
    kit_database: &'a str,
    database: &'a str,
}

/// The bytes a send step writes: a Connect or a statement that names the kit's database or carries the kit's root
/// password rebuilt from its fields with the run's, and every other frame, a raw one included, as it is.
fn outgoing(frame: &Json, raw: bool, rewrite: &Rewrite<'_>) -> Vec<u8> {
    let fields = &frame["fields"];
    if raw {
        return wire(frame);
    }
    let id = || u32::try_from(int_of(&fields["requestId"])).unwrap();
    let mut out = Vec::new();
    match frame.get("opcode").map(int_of) {
        Some(0x60 | 0x63) => {
            let mut connect = mnemic_kit::connect_of(fields);
            if connect.database == rewrite.kit_database {
                rewrite.database.clone_into(&mut connect.database);
            }
            if connect.password == rewrite.kit_root {
                rewrite.password.clone_into(&mut connect.password);
            }
            mnemic_protocol::encode_connect(&mut out, id(), &connect).unwrap();
        }
        Some(0xA0) if str_of(&fields["mql"]).contains(&format!("[{}]", rewrite.kit_database)) => {
            let mut request = mnemic_kit::execute_of(fields);
            request.mql =
                request.mql.replace(&format!("[{}]", rewrite.kit_database), &format!("[{}]", rewrite.database));
            mnemic_protocol::encode_execute(&mut out, id(), &request).unwrap();
        }
        _ => return wire(frame),
    }
    out
}

fn fresh_kit_database(servers: &Servers, setup: &Json, name: &str) {
    let server = admin(servers);
    server.execute(format!("CREATE DATABASE [{name}]")).unwrap();
    let conn = mnemic::blocking::Connection::connect_with(&config(&servers.url, name)).unwrap();
    for statement in setup["statements"].as_array().unwrap() {
        conn.execute(str_of(statement)).unwrap_or_else(|e| panic!("{statement}: {e}"));
    }
}

#[test]
fn sessions_online() {
    let servers = servers();
    let (setup, scenarios) = sessions();
    let server = admin(&servers);
    for statement in setup["server"].as_array().unwrap() {
        if let Err(e) = server.execute(str_of(statement)) {
            // A user an earlier run created stays; anything else fails.
            assert!(str_of(statement).contains("USER") && e.class() == Some(ErrorClass::User), "{statement}: {e}");
        }
    }
    drop(server);
    let kit_root = setup["users"].as_array().unwrap().iter().find(|u| u["administrator"] == Json::Bool(true)).unwrap()
        ["password"]
        .clone();
    let base = config(&servers.url, "");
    let password = url_password(&servers.url);
    let address = format!("{}:{}", base.host(), base.port());
    let mut ran = 0;
    for scenario in scenarios.iter().filter(|s| s.kind == "server" && s.gate.is_none()) {
        ran += 1;
        let database = unique("rust_shop");
        let rewrite = Rewrite {
            kit_root: str_of(&kit_root),
            password: &password,
            kit_database: str_of(&setup["database"]),
            database: &database,
        };
        fresh_kit_database(&servers, &setup, &database);
        let mut bindings = Bindings::new(&scenario.varies);
        let mut sockets: HashMap<u32, TcpStream> = HashMap::new();
        for (index, step) in scenario.steps.iter().enumerate() {
            if matches!(step.kind, StepKind::Expect(_)) {
                continue;
            }
            let socket = sockets.entry(step.connection).or_insert_with(|| {
                let socket = TcpStream::connect(&address).unwrap();
                socket.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
                socket
            });
            let pointer = format!("/steps/{index}/receive");
            let context = format!("{}: step {index}", scenario.name);
            match &step.kind {
                StepKind::Send { frame, raw } => {
                    socket.write_all(&outgoing(frame, *raw, &rewrite)).unwrap_or_else(|e| panic!("{context}: {e}"));
                }
                StepKind::Receive(frame) => {
                    let live = read_frame(socket)
                        .unwrap_or_else(|| panic!("{context}: the stream ended, where the kit has a frame"));
                    if bindings.varies_under(&pointer) {
                        let opcode = live[4];
                        assert_eq!(i64::from(opcode), int_of(&frame["opcode"]), "{context}: the opcode");
                        let connect_ok = frame["fields"].get("protocolVersion").is_some();
                        let asked_outcome = frame["fields"].get("outcome").is_some();
                        let fields = server_fields(opcode, &live[5..], connect_ok, asked_outcome)
                            .unwrap_or_else(|e| panic!("{context}: {e}"));
                        for (name, kit_value) in frame["fields"].as_object().unwrap() {
                            bindings.check(&format!("{pointer}/fields/{name}"), kit_value, &fields[name]);
                        }
                    } else {
                        assert_eq!(to_hex(&live), str_of(&frame["frame"]), "{context}: the frame");
                    }
                }
                StepKind::Close(side) if side == "client" => {
                    sockets.remove(&step.connection);
                }
                StepKind::Close(_) => {
                    assert!(read_frame(socket).is_none(), "{context}: a frame, where the server ends its stream");
                }
                StepKind::Expect(_) => {}
            }
        }
        drop(sockets);
        let _ = admin(&servers).execute(format!("DROP DATABASE [{database}]"));
    }
    assert!(ran > 0, "sessions.json holds no ungated server scenario");
    println!("replayed {ran} server scenarios online");
}

/// The password of a test URL's user information, which the test URLs write without percent-encoding.
fn url_password(url: &str) -> String {
    let userinfo = url.split("://").nth(1).unwrap().rsplit_once('@').map_or("", |(userinfo, _)| userinfo);
    userinfo.split_once(':').map_or("", |(_, p)| p).to_owned()
}

#[test]
fn a_wrong_password_is_refused() {
    let servers = servers();
    let wrong = config(&servers.url, "").with_credentials("sa", "not-the-password");
    match mnemic::blocking::Connection::connect_with(&wrong).unwrap_err() {
        Error::Server(e) => assert_eq!((e.class(), e.code()), (ErrorClass::User, "AUTHENTICATION_FAILED")),
        other => panic!("{other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_database_is_refused_for_a_user_who_cannot_create_it() {
    let servers = servers();
    let user = unique("rust_user");
    let password = "Rust-User-Password-9";
    let server = admin(&servers);
    server
        .execute(Statement::new(format!("CREATE USER [{user}] WITH PASSWORD @password")).bind("password", password))
        .unwrap();
    let missing = config(&servers.url, &unique("rust_missing")).with_credentials(user.as_str(), password);
    let error = mnemic::Connection::connect_with(&missing).await.unwrap_err();
    assert_eq!(error.code(), Some("INSUFFICIENT_PRIVILEGE"), "{error}");
    server.execute(format!("DROP USER [{user}]")).unwrap();
}

#[test]
fn values_of_every_scalar_type_round_trip_through_parameters() {
    let servers = servers();
    let database = Database::create(&servers, "rust_values");
    let conn = mnemic::blocking::Connection::connect_with(&database.config()).unwrap();
    let kit = read("parameters.json");
    for vector in kit["parameters"].as_array().unwrap() {
        let type_name = str_of(&vector["type"]);
        if matches!(type_name, "NULL") {
            continue;
        }
        let param = mnemic_kit::param_of(type_name, &vector["value"]);
        let outcome =
            conn.execute(Statement::new("FROM [Mnemic].[Version] SELECT @v AS [V]").bind("v", &param)).unwrap();
        let value = outcome.rows()[0].value("V").cloned().unwrap();
        let t = mnemic::Type::from_name(type_name).unwrap();
        mnemic_kit::same_value(t, &value, &vector["value"]).unwrap_or_else(|e| panic!("{}: {e}", vector["name"]));
    }
}

/// A model of an item, whose fields read the columns `Sku` and `Stock`.
#[derive(Debug, PartialEq, mnemic::FromRow)]
struct Stocked {
    #[mnemic(rename = "Sku")]
    sku: String,
    #[mnemic(rename = "Stock")]
    stock: i32,
}

#[test]
fn a_model_matches_columns_as_mql_compares_names_and_a_row_by_their_exact_names() {
    let servers = servers();
    let database = Database::create(&servers, "rust_names");
    let conn = mnemic::blocking::Connection::connect_with(&database.config()).unwrap();
    for statement in [
        "BEGIN MIGRATION 0",
        "CREATE COLLECTION [Shop].[Items] WITH SCHEMA ([Sku] STRING PRIMARY KEY, [Stock] INT32 NOT NULL)",
        "COMMIT MIGRATION",
        "INSERT INTO [Shop].[Items] ([Sku]: 'a', [Stock]: 2)",
    ] {
        conn.execute(statement).unwrap_or_else(|e| panic!("{statement}: {e}"));
    }
    // An alias is the column's name as written, so these columns match the fields only as MQL compares names.
    let aliased = conn.execute("FROM [Shop].[Items] SELECT [Sku] AS [sKU], [Stock] AS [STOCK]").unwrap();
    assert_eq!(aliased.rows()[0].names(), ["sKU", "STOCK"]);
    assert_eq!(aliased.decode::<Stocked>().unwrap(), [Stocked { sku: "a".to_owned(), stock: 2 }]);
    let row = &aliased.rows()[0];
    assert!(row.get::<String>("Sku").is_err(), "a row is read by a column's exact name");
    assert_eq!(row.get::<String>("sKU").unwrap(), "a");
    // Every name before any value: a column no field takes is refused before the field no column fills.
    let renamed = conn.execute("FROM [Shop].[Items] SELECT [Sku] AS [Code], [Stock] AS [STOCK]").unwrap();
    let refused = renamed.decode::<Stocked>().unwrap_err().to_string();
    assert!(refused.contains("the row has the column \"Code\", which no field of Stocked takes"), "{refused}");
    conn.close().unwrap();
}
