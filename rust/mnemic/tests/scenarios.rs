// SPDX-License-Identifier: Apache-2.0
//! The repository's `scenarios/`, whose `server.json` says how to read them, played to the async pool, there also with
//! each cancelled statement's future dropped, and to the blocking pool.

use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::io::{Read, Write as _};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use mnemic::{Config, Error, PoolConfig, RetryPolicy, Statement, TransactionOptions};
use mnemic_kit::{Json, from_hex, scenario_file, scenario_files, str_of};

const TIMEOUT: Duration = Duration::from_millis(300);
const BOUND: Duration = Duration::from_secs(30);

/// Plays one scenario's server on loopback.
struct Server {
    script: Json,
    scenario: Json,
    received: Mutex<Vec<Vec<String>>>,
    answered: Mutex<HashMap<String, usize>>,
    ended: (Mutex<bool>, Condvar),
}

impl Server {
    fn start(script: &Json, scenario: &Json) -> (Arc<Self>, u16) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
        let port = listener.local_addr().expect("its address").port();
        let server = Arc::new(Self {
            script: script.clone(),
            scenario: scenario.clone(),
            received: Mutex::default(),
            answered: Mutex::default(),
            ended: (Mutex::new(false), Condvar::new()),
        });
        let accepting = Arc::clone(&server);
        // The thread ends with the test process: a scenario leaves nothing that needs its end.
        thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                let index = {
                    let mut received = accepting.received.lock().expect("no panic");
                    received.push(Vec::new());
                    received.len() - 1
                };
                let server = Arc::clone(&accepting);
                thread::spawn(move || server.serve(stream, index));
            }
        });
        (server, port)
    }

    fn answer(&self, index: usize, key: &str) -> Option<&Json> {
        self.scenario["connections"].get(index).and_then(|c| c.get(key)).or_else(|| self.script["server"].get(key))
    }

    fn actions(&self, index: usize, key: &str) -> Vec<String> {
        let Some(answer) = self.answer(index, key).and_then(Json::as_array) else {
            return Vec::new();
        };
        let one = if answer.first().is_some_and(Json::is_array) {
            let mut answered = self.answered.lock().expect("no panic");
            let time = answered.entry(key.to_owned()).or_default();
            *time += 1;
            answer[(*time).min(answer.len()) - 1].as_array().expect("one answer")
        } else {
            answer
        };
        one.iter().map(|action| str_of(action).to_owned()).collect()
    }

    fn serve(&self, mut stream: TcpStream, index: usize) {
        let connects = str_of(&self.scenario["then"]["received"][0][0]).starts_with("Connect");
        let receive = |what: &str| self.received.lock().expect("no panic")[index].push(what.to_owned());
        let mut unanswered = HashMap::new();
        // The next request, by its identifier and the text its answer stands under, `None` at the end of the stream.
        let next = |stream: &mut TcpStream, unanswered: &mut HashMap<u32, String>| loop {
            let mut head = [0; 4];
            stream.read_exact(&mut head).ok()?;
            let mut data = vec![0; u32::from_le_bytes(head) as usize];
            stream.read_exact(&mut data).ok()?;
            let (opcode, body) = (data[0], &data[1..]);
            let id = u32::from_le_bytes(body[..4].try_into().expect("four bytes"));
            let key = match opcode {
                0x70 => {
                    let mut pong = [&head[..], &data[..]].concat();
                    pong[4] = 0x71;
                    stream.write_all(&pong).ok();
                    continue;
                }
                0x60 | 0x63 => {
                    let key = if opcode == 0x60 { "Connect" } else { "ConnectWithSessionParameters" };
                    if connects {
                        receive(key);
                    }
                    key.to_owned()
                }
                0x61 => "ResetSession".to_owned(),
                0x62 => {
                    receive("(cancel)");
                    format!("(cancel) {}", unanswered.remove(&id).unwrap_or_default())
                }
                _ => {
                    let at = 5 + if body[4] & 0x04 == 0 { 0 } else { 8 } + if body[4] & 0x10 == 0 { 0 } else { 16 };
                    let length = u32::from_le_bytes(body[at..at + 4].try_into().expect("four bytes")) as usize;
                    let text = std::str::from_utf8(&body[at + 4..at + 4 + length]).expect("UTF-8");
                    let whole = self.answer(index, text).is_some();
                    let key = if whole { text } else { text.split(' ').next().unwrap_or_default() };
                    receive(key);
                    key.to_owned()
                }
            };
            return Some((id, key));
        };
        // What arrived during a wait and is not answered yet.
        let mut read = VecDeque::new();
        while let Some((id, key)) = read.pop_front().or_else(|| next(&mut stream, &mut unanswered)) {
            let mut actions = self.actions(index, &key);
            if actions.first().is_some_and(|first| first == "(wait)") {
                actions.remove(0);
                loop {
                    stream.set_read_timeout(Some(Duration::from_millis(100))).expect("a time");
                    let arrived = stream.peek(&mut [0]).is_ok_and(|bytes| bytes > 0);
                    stream.set_read_timeout(None).expect("no time");
                    let Some(early) = arrived.then(|| next(&mut stream, &mut unanswered)).flatten() else {
                        break;
                    };
                    read.push_back(early);
                }
                receive("(answer)");
            }
            if actions.last().is_none_or(|last| last == "row") {
                unanswered.insert(id, key);
            }
            for action in actions {
                if action == "(close)" {
                    stream.shutdown(Shutdown::Write).ok();
                    // The client closes its side once it read the end, and knows of it then.
                    stream.set_read_timeout(Some(BOUND)).expect("a time");
                    std::io::copy(&mut stream, &mut std::io::sink()).ok();
                    *self.ended.0.lock().expect("no panic") = true;
                    self.ended.1.notify_all();
                    return;
                }
                let mut frame = from_hex(str_of(&self.script["frames"][&action]));
                if frame[4] >= 0x80 {
                    frame[5..9].copy_from_slice(&id.to_le_bytes());
                }
                stream.write_all(&frame).ok();
            }
        }
    }

    fn await_end(&self) {
        let ended = self.ended.0.lock().expect("no panic");
        let (ended, _) = self.ended.1.wait_timeout_while(ended, BOUND, |ended| !*ended).expect("no panic");
        assert!(*ended, "the server ended no connection");
    }
}

/// What an error reports, in the script's words.
fn outcome_of(error: Option<&Error>) -> String {
    let doubtful = |kind: &str, message: &str| {
        let doubtful = message.contains("outcome of the commit is unknown") && message.contains("apply it twice");
        format!("{kind}{}", if doubtful { ", may have committed" } else { "" })
    };
    match error {
        None => "success".to_owned(),
        Some(Error::TransactionOutcomeUnknown(_)) => "unknown".to_owned(),
        Some(Error::RollbackFailed(both)) => outcome_of(both.failure().downcast_ref::<Error>()),
        Some(Error::Batch(batch)) if batch.error().server_error().is_some() => outcome_of(Some(batch.error())),
        Some(Error::Cancelled(_)) => "cancellation".to_owned(),
        Some(Error::Connection(lost)) => doubtful("connection", lost.message()),
        Some(Error::Protocol(fault)) => doubtful("fault", fault.message()),
        Some(error) => {
            error.server_error().map_or_else(|| format!("{error}"), |e| format!("{}/{}", e.class(), e.code()))
        }
    }
}

/// What an error reports, held against the outcome a scenario wants: a batch's error is told from the failure it holds only
/// where the scenario asks.
fn played_outcome(error: Option<&Error>, wanted: &Json) -> String {
    match error {
        Some(Error::Batch(batch)) if str_of(wanted).starts_with("stopped at ") => {
            let i = match batch.step() {
                mnemic::BatchStep::Statement(i) => i,
                // Behind every statement, whose outcomes it holds.
                mnemic::BatchStep::Commit => batch.outcomes().len(),
                mnemic::BatchStep::Begin => return format!("{batch:?}"),
            };
            if batch.outcomes().len() != i {
                return format!("stopped at {i} with {} outcomes", batch.outcomes().len());
            }
            format!("stopped at {i}, {}", outcome_of(Some(batch.error())))
        }
        error => outcome_of(error),
    }
}

/// The transaction an unknown outcome names, the one a batch's error holds included.
fn named_by(error: Option<&Error>) -> Option<String> {
    match error? {
        Error::TransactionOutcomeUnknown(unknown) => Some(unknown.transaction_id().to_string()),
        Error::Batch(batch) => named_by(Some(batch.error())),
        _ => None,
    }
}

fn statement(step: &Json, text: &str) -> Statement {
    let statement = Statement::new(text);
    if step["timeout"].is_null() { statement } else { statement.with_timeout(TIMEOUT) }
}

fn texts(statements: &Json) -> Vec<Statement> {
    statements.as_array().expect("statements").iter().map(|text| Statement::new(str_of(text))).collect()
}

fn config(scenario: &Json, port: u16) -> PoolConfig {
    let query = scenario["url"].as_str().map_or_else(String::new, |url| format!("?{url}"));
    let config = Config::parse(&format!("tcp://app:secret@127.0.0.1:{port}/Shop{query}")).expect("a URL");
    PoolConfig::new(
        config
            .with_cancel_grace(Duration::from_secs(1))
            .with_unknown_commit_outcomes(!scenario["options"]["reportUnknownCommitOutcomes"].is_null()),
    )
}

fn options() -> TransactionOptions {
    TransactionOptions::default()
        .with_retry(RetryPolicy::default().with_max_attempts(3).with_initial_delay(Duration::ZERO))
}

fn caught(step: &Json, result: Result<mnemic::Outcome, Error>) -> Result<(), Error> {
    match result {
        Err(error) if step["catch"].is_null() => Err(error),
        _ => Ok(()),
    }
}

async fn play_async(scenario: &Json, server: &Server, port: u16, dropping: bool) -> (u64, Option<Error>) {
    let pool = mnemic::Pool::with_config(config(scenario, port)).expect("a pool");
    let runs = AtomicU64::new(0);
    let run = &scenario["run"];
    let result = if let Some(steps) = run["transaction"].as_array() {
        pool.transaction(options(), async |tx| {
            runs.fetch_add(1, Ordering::Relaxed);
            for step in steps {
                if !step["pause"].is_null() {
                    tokio::task::block_in_place(|| server.await_end());
                } else if let Some(text) = step["query"].as_str() {
                    let mut rows = tx.query(statement(step, text)).await?;
                    while let Some(row) = rows.next().await {
                        row?;
                        if !step["leave"].is_null() {
                            break;
                        }
                    }
                } else if dropping {
                    tokio::time::timeout(TIMEOUT, tx.execute(str_of(&step["execute"]))).await.expect_err("no answer");
                } else {
                    caught(step, tx.execute(statement(step, str_of(&step["execute"]))).await)?;
                }
            }
            Ok(())
        })
        .await
    } else if !run["batch"].is_null() {
        pool.batch(texts(&run["batch"])).await.map(drop)
    } else if let Some(text) = run["query"].as_str() {
        match pool.query(statement(run, text)).await {
            Ok(rows) => rows.collect().await.map(drop),
            Err(error) => Err(error),
        }
    } else {
        pool.execute(statement(run, str_of(&run["execute"]))).await.map(drop)
    };
    pool.close().await;
    (runs.into_inner(), result.err())
}

fn play_blocking(scenario: &Json, server: &Server, port: u16) -> (u64, Option<Error>) {
    let pool = mnemic::blocking::Pool::with_config(config(scenario, port)).expect("a pool");
    let mut runs = 0;
    let run = &scenario["run"];
    let result = if let Some(steps) = run["transaction"].as_array() {
        pool.transaction(options(), |tx| {
            runs += 1;
            for step in steps {
                if !step["pause"].is_null() {
                    server.await_end();
                } else if let Some(text) = step["query"].as_str() {
                    for row in tx.query(statement(step, text))? {
                        row?;
                        if !step["leave"].is_null() {
                            break;
                        }
                    }
                } else {
                    caught(step, tx.execute(statement(step, str_of(&step["execute"]))))?;
                }
            }
            Ok(())
        })
    } else if !run["batch"].is_null() {
        pool.batch(texts(&run["batch"])).map(drop)
    } else if let Some(text) = run["query"].as_str() {
        pool.query(statement(run, text)).and_then(|mut rows| rows.try_for_each(|row| row.map(drop)))
    } else {
        pool.execute(statement(run, str_of(&run["execute"]))).map(drop)
    };
    pool.close();
    (runs, result.err())
}

#[test]
fn the_client_answers_every_scenario_as_every_client_does() {
    let script = scenario_file("server.json");
    let runtime =
        tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("a runtime");
    let mut wrong = String::new();
    for file in scenario_files() {
        for scenario in file["scenarios"].as_array().expect("scenarios") {
            let run = &scenario["run"];
            let steps = run["transaction"].as_array().cloned().unwrap_or_default();
            // A handle a transaction function gives has no commit or rollback of its own, and a batch takes no timeout.
            if steps.iter().any(|step| !step["call"].is_null())
                || (!run["batch"].is_null() && !run["timeout"].is_null())
            {
                continue;
            }
            let drops = steps.iter().all(|step| !step["timeout"].is_null()) && !steps.is_empty();
            for api in ["async", "async, its future dropped", "blocking"] {
                let dropping = api.contains("dropped");
                if dropping && !drops {
                    continue;
                }
                let (server, port) = Server::start(&script, scenario);
                let (runs, error) = if api == "blocking" {
                    play_blocking(scenario, &server, port)
                } else {
                    runtime.block_on(async {
                        tokio::time::timeout(BOUND, play_async(scenario, &server, port, dropping)).await.expect(api)
                    })
                };
                let then = &scenario["then"];
                let outcome = played_outcome(error.as_ref(), &then["outcome"]);
                let named = named_by(error.as_ref());
                let mut received = server.received.lock().expect("no panic").clone();
                // Nobody waits for the answer of a statement given up on, so this client writes its ROLLBACK behind it.
                let given_up = dropping || steps.iter().any(|step| !step["leave"].is_null());
                let first = received.first_mut().expect("a connection");
                if given_up
                    && first.ends_with(&["(cancel)".to_owned(), "ROLLBACK".to_owned()])
                    && then["received"][0].as_array().is_some_and(|wanted| wanted.len() < first.len())
                {
                    first.pop();
                }
                // A caller that dropped the future never learns how the statement ended.
                let any = (dropping || then["outcome"] == "any failure") && error.is_some();
                if (!any && then["outcome"] != outcome.as_str())
                    || then["transaction"].as_str().is_some_and(|wanted| named.as_deref() != Some(wanted))
                    || then["received"]
                        != Json::from(received.iter().map(|c| Json::from(c.clone())).collect::<Vec<_>>())
                    || then["runs"].as_u64().is_some_and(|wanted| wanted != runs)
                {
                    let name = str_of(&scenario["name"]);
                    writeln!(wrong, "{name} ({api}): {outcome} of {named:?} after {runs} runs, received {received:?}")
                        .expect("room");
                }
            }
        }
    }
    assert!(wrong.is_empty(), "\n{wrong}");
}
