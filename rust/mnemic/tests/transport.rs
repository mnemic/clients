// SPDX-License-Identifier: Apache-2.0

//! Both transports against a scripted loopback server: rows that stream, outcomes, refusals, cancellation by a
//! dropped call and by a timeout with the committed-outcome rule, the cancellation grace, faults, the end of the
//! stream, session termination, the heartbeat, Pings, backpressure on a slow reader, and TLS with certificate
//! fingerprints, in the options and the URL, an expired certificate, roots and mutual TLS.

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use mnemic::tls::PemObject;
use mnemic::{
    CancelReason, CertificateFingerprint, ClientCertificate, Config, Error, ErrorClass, FaultCategory, OutcomeKind,
    RequestOutcome,
};
use support::{
    CANCEL, PING, Peer, certificate, certificate_pem, fingerprinted_certificate, serve, serve_tls, server_config,
    tls_url, whole_certificate_hash,
};

fn config(url: &str) -> Config {
    Config::parse(url).unwrap().with_connect_timeout(Duration::from_secs(10))
}

fn orders(peer: &mut Peer) {
    peer.accept_connect();
    let (id, text) = peer.statement();
    assert_eq!(text, "FROM [Shop].[Orders]");
    peer.rows(id, &[(1, "kettle", 2), (2, "teapot", 1)]);
    let (id, _) = peer.statement();
    peer.mql_ok(id, Some(3));
    peer.drain();
}

#[tokio::test(flavor = "multi_thread")]
async fn async_rows_stream_and_outcomes_report() {
    let (url, server) = serve(orders);
    let conn = mnemic::Connection::connect(&url).await.unwrap();
    assert_eq!((conn.server_version(), conn.schema_level()), ("0.0.0-test".to_owned(), 1));
    let mut rows = conn.query("FROM [Shop].[Orders]").await.unwrap();
    assert_eq!(rows.schema().unwrap().fields.len(), 3);
    let first = rows.next().await.unwrap().unwrap();
    assert_eq!((first.get::<i32>("Id").unwrap(), first.get::<String>("Item").unwrap()), (1, "kettle".to_owned()));
    let second = rows.next().await.unwrap().unwrap();
    assert_eq!(second.get::<i64>(2).unwrap(), 1);
    assert!(rows.next().await.is_none());
    assert_eq!(rows.outcome().unwrap().kind(), OutcomeKind::Rows(2));
    let outcome = conn.execute("UPDATE [Shop].[Orders] SET ([Qty]: 0)").await.unwrap();
    assert_eq!(outcome.affected_count(), Some(3));
    conn.close().await.unwrap();
    server.join().unwrap();
}

#[test]
fn blocking_rows_stream_and_outcomes_report() {
    let (url, server) = serve(orders);
    let conn = mnemic::blocking::Connection::connect(&url).unwrap();
    let rows: Vec<_> = conn.query("FROM [Shop].[Orders]").unwrap().collect::<mnemic::Result<_>>().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].get::<String>("Item").unwrap(), "teapot");
    let outcome = conn.execute("UPDATE [Shop].[Orders] SET ([Qty]: 0)").unwrap();
    assert_eq!(outcome.affected_count(), Some(3));
    conn.close().unwrap();
    server.join().unwrap();
}

/// A URL whose database is white space alone, by the `White_Space` set, opens a server-level connection, whose
/// database is empty (`conventions.md#connection-urls`).
const BLANK_DATABASES: [&str; 3] = ["/%C2%A0", "/%E3%80%80%C2%85", "/%20%E2%80%AF"];

#[tokio::test(flavor = "multi_thread")]
async fn async_a_blank_database_opens_a_server_level_connection() {
    for blank in BLANK_DATABASES {
        let (url, server) = serve(|peer| {
            peer.accept_connect();
            peer.drain();
        });
        let conn = mnemic::Connection::connect(&url.replace("/shop", blank)).await.unwrap();
        assert_eq!(conn.database(), "", "{blank}");
        conn.close().await.unwrap();
        server.join().unwrap();
    }
}

#[test]
fn blocking_a_blank_database_opens_a_server_level_connection() {
    for blank in BLANK_DATABASES {
        let (url, server) = serve(|peer| {
            peer.accept_connect();
            peer.drain();
        });
        let conn = mnemic::blocking::Connection::connect(&url.replace("/shop", blank)).unwrap();
        assert_eq!(conn.database(), "", "{blank}");
        conn.close().unwrap();
        server.join().unwrap();
    }
}

fn refuse_connect(peer: &mut Peer) {
    let body = peer.expect(support::CONNECT);
    peer.error(u32::from_le_bytes(body[..4].try_into().unwrap()), 0, "AUTHENTICATION_FAILED");
    peer.drain();
}

#[tokio::test(flavor = "multi_thread")]
async fn async_a_refused_connect_is_the_servers_error() {
    let (url, server) = serve(refuse_connect);
    let error = mnemic::Connection::connect(&url).await.unwrap_err();
    assert_eq!((error.class(), error.code()), (Some(ErrorClass::User), Some("AUTHENTICATION_FAILED")));
    server.join().unwrap();
}

#[test]
fn blocking_a_refused_connect_is_the_servers_error() {
    let (url, server) = serve(refuse_connect);
    let error = mnemic::blocking::Connection::connect(&url).unwrap_err();
    assert_eq!(error.code(), Some("AUTHENTICATION_FAILED"));
    server.join().unwrap();
}

/// Rows dropped early cancel the rest: the server reads one `CancelRequest` and answers the query's end, and the
/// connection serves the next statement.
fn cancel_on_drop(peer: &mut Peer) {
    peer.accept_connect();
    let (id, _) = peer.statement();
    peer.schema(id);
    peer.row(id, &support::order_row(1, "kettle", 2));
    let body = peer.expect(CANCEL);
    assert_eq!(u32::from_le_bytes(body[..4].try_into().unwrap()), id);
    peer.row(id, &support::order_row(2, "teapot", 1));
    peer.end(id, false);
    let (id, _) = peer.statement();
    peer.mql_ok(id, None);
    peer.drain();
}

#[tokio::test(flavor = "multi_thread")]
async fn async_dropped_rows_cancel_the_rest_of_the_answer() {
    let (url, server) = serve(cancel_on_drop);
    let conn = mnemic::Connection::connect(&url).await.unwrap();
    let mut rows = conn.query("FROM [Shop].[Orders]").await.unwrap();
    rows.next().await.unwrap().unwrap();
    drop(rows);
    assert_eq!(conn.execute("SET X 1").await.unwrap().kind(), OutcomeKind::Done);
    conn.close().await.unwrap();
    server.join().unwrap();
}

#[test]
fn blocking_dropped_rows_cancel_the_rest_of_the_answer() {
    let (url, server) = serve(cancel_on_drop);
    let conn = mnemic::blocking::Connection::connect(&url).unwrap();
    let mut rows = conn.query("FROM [Shop].[Orders]").unwrap();
    rows.next().unwrap().unwrap();
    drop(rows);
    assert_eq!(conn.execute("SET X 1").unwrap().kind(), OutcomeKind::Done);
    drop(conn);
    server.join().unwrap();
}

/// A statement whose timeout passes gets one `CancelRequest`; its own answer decides what the call reports.
fn cancel_on_timeout(answer: fn(&mut Peer, u32)) -> impl FnOnce(&mut Peer) + Send {
    move |peer| {
        peer.accept_connect();
        let (id, _) = peer.statement();
        let body = peer.expect(CANCEL);
        assert_eq!(u32::from_le_bytes(body[..4].try_into().unwrap()), id);
        answer(peer, id);
        peer.drain();
    }
}

fn answer_cancelled(peer: &mut Peer, id: u32) {
    peer.error(id, 3, "CANCELLED");
}

fn answer_completed(peer: &mut Peer, id: u32) {
    peer.mql_ok(id, Some(1));
}

fn answer_returning(peer: &mut Peer, id: u32) {
    peer.schema(id);
    peer.row(id, &support::order_row(1, "kettle", 2));
    peer.end(id, true);
}

fn timed(text: &str) -> mnemic::Statement {
    mnemic::Statement::new(text).with_timeout(Duration::from_millis(100))
}

#[tokio::test(flavor = "multi_thread")]
async fn async_a_timeout_reports_cancellation_or_the_completed_write() {
    let (url, server) = serve(cancel_on_timeout(answer_cancelled));
    let conn = mnemic::Connection::connect(&url).await.unwrap();
    match conn.execute(timed("FROM [Shop].[Orders]")).await.unwrap_err() {
        Error::Cancelled(c) => {
            assert!(matches!(c.reason(), CancelReason::Timeout(_)) && c.was_sent());
            assert_eq!(c.server_error().unwrap().code(), "CANCELLED");
        }
        other => panic!("{other:?}"),
    }
    drop(conn);
    server.join().unwrap();

    let (url, server) = serve(cancel_on_timeout(answer_completed));
    let conn = mnemic::Connection::connect(&url).await.unwrap();
    let outcome = conn.execute(timed("INSERT INTO [Shop].[Orders] ([Id]: 3)")).await.unwrap();
    assert_eq!(outcome.affected_count(), Some(1), "a write that completed is reported, never cancelled");
    drop(conn);
    server.join().unwrap();

    let (url, server) = serve(cancel_on_timeout(answer_returning));
    let conn = mnemic::Connection::connect(&url).await.unwrap();
    let outcome =
        conn.execute(timed("UPDATE [Shop].[Orders] SET ([Qty]: 2) RETURNING [Id], [Item], [Qty]")).await.unwrap();
    assert_eq!(outcome.rows().len(), 1, "a completed write's RETURNING rows are its outcome");
    assert!(outcome.is_statement_outcome());
    drop(conn);
    server.join().unwrap();
}

#[test]
fn blocking_a_timeout_reports_cancellation_or_the_completed_write() {
    let (url, server) = serve(cancel_on_timeout(answer_cancelled));
    let conn = mnemic::blocking::Connection::connect(&url).unwrap();
    assert!(matches!(conn.execute(timed("FROM [Shop].[Orders]")), Err(Error::Cancelled(_))));
    drop(conn);
    server.join().unwrap();

    let (url, server) = serve(cancel_on_timeout(answer_returning));
    let conn = mnemic::blocking::Connection::connect(&url).unwrap();
    let outcome = conn.execute(timed("UPDATE [Shop].[Orders] SET ([Qty]: 2) RETURNING [Id], [Item], [Qty]")).unwrap();
    assert_eq!(outcome.rows().len(), 1);
    drop(conn);
    server.join().unwrap();
}

/// A cancelled statement whose answer does not arrive within the grace closes the connection: its outcome is unknown.
fn ignore_cancel(peer: &mut Peer) {
    peer.accept_connect();
    peer.statement();
    peer.expect(CANCEL);
    peer.drain();
}

#[tokio::test(flavor = "multi_thread")]
async fn async_a_lapsed_grace_closes_the_connection() {
    let (url, server) = serve(ignore_cancel);
    let conn =
        mnemic::Connection::connect_with(&config(&url).with_cancel_grace(Duration::from_millis(200))).await.unwrap();
    let error = conn.execute(timed("FROM [Shop].[Orders]")).await.unwrap_err();
    assert_eq!(error.outcome(), Some(RequestOutcome::Unknown), "{error}");
    assert!(!conn.is_open());
    drop(conn);
    server.join().unwrap();
}

#[test]
fn blocking_a_lapsed_grace_closes_the_connection() {
    let (url, server) = serve(ignore_cancel);
    let conn = mnemic::blocking::Connection::connect_with(&config(&url).with_cancel_grace(Duration::from_millis(200)))
        .unwrap();
    let error = conn.execute(timed("FROM [Shop].[Orders]")).unwrap_err();
    assert_eq!(error.outcome(), Some(RequestOutcome::Unknown), "{error}");
    assert!(!conn.is_open());
    drop(conn);
    server.join().unwrap();
}

fn fault(peer: &mut Peer) {
    peer.accept_connect();
    peer.statement();
    peer.send(0x99, &[1, 0, 0, 0]);
    peer.drain();
}

fn end_of_stream(peer: &mut Peer) {
    peer.accept_connect();
    peer.statement();
}

fn terminated(peer: &mut Peer) {
    peer.accept_connect();
    peer.statement();
    peer.terminate();
}

#[tokio::test(flavor = "multi_thread")]
async fn async_faults_ends_and_termination_fail_the_pending_request() {
    let (url, server) = serve(fault);
    let conn = mnemic::Connection::connect(&url).await.unwrap();
    match conn.execute("FROM [Shop].[Orders]").await.unwrap_err() {
        Error::Protocol(p) => {
            assert_eq!((p.category(), p.outcome()), (FaultCategory::Opcode, Some(RequestOutcome::Unknown)));
        }
        other => panic!("{other:?}"),
    }
    assert!(conn.execute("FROM [Shop].[Orders]").await.is_err(), "a faulted connection is never reused");
    drop(conn);
    server.join().unwrap();

    let (url, server) = serve(end_of_stream);
    let conn = mnemic::Connection::connect(&url).await.unwrap();
    let error = conn.execute("INSERT INTO [Shop].[Orders] ([Id]: 3)").await.unwrap_err();
    assert!(matches!(&error, Error::Connection(c) if c.outcome() == RequestOutcome::Unknown), "{error}");
    server.join().unwrap();

    let (url, server) = serve(terminated);
    let conn = mnemic::Connection::connect(&url).await.unwrap();
    let error = conn.execute("FROM [Shop].[Orders]").await.unwrap_err();
    assert_eq!((error.class(), error.code()), (Some(ErrorClass::Cancellation), Some("SESSION_TERMINATED")));
    let later = conn.execute("FROM [Shop].[Orders]").await.unwrap_err();
    assert_eq!(later.code(), Some("SESSION_TERMINATED"), "every later request fails with the notice");
    server.join().unwrap();
}

#[test]
fn blocking_faults_ends_and_termination_fail_the_pending_request() {
    let (url, server) = serve(fault);
    let conn = mnemic::blocking::Connection::connect(&url).unwrap();
    assert!(matches!(conn.execute("FROM [Shop].[Orders]"), Err(Error::Protocol(_))));
    drop(conn);
    server.join().unwrap();

    let (url, server) = serve(end_of_stream);
    let conn = mnemic::blocking::Connection::connect(&url).unwrap();
    assert_eq!(conn.execute("FROM [Shop].[Orders]").unwrap_err().outcome(), Some(RequestOutcome::Unknown));
    server.join().unwrap();

    let (url, server) = serve(terminated);
    let conn = mnemic::blocking::Connection::connect(&url).unwrap();
    assert_eq!(conn.execute("FROM [Shop].[Orders]").unwrap_err().code(), Some("SESSION_TERMINATED"));
    assert_eq!(conn.execute("FROM [Shop].[Orders]").unwrap_err().code(), Some("SESSION_TERMINATED"));
    server.join().unwrap();
}

/// The heartbeat sends a Ping after an interval without sending anything; a caller's Ping is answered by its Pong.
/// Tells when the first one came.
fn pings(tell: std::sync::mpsc::Sender<Instant>) -> impl FnOnce(&mut Peer) + Send {
    move |peer| {
        peer.accept_connect();
        let (opcode, payload) = peer.read().unwrap();
        assert_eq!(opcode, PING, "the heartbeat's Ping");
        tell.send(Instant::now()).unwrap();
        peer.send(0x71, &payload);
        let (opcode, payload) = peer.read().unwrap();
        assert_eq!(opcode, PING, "the caller's Ping, or the next of the heartbeat");
        peer.send(0x71, &payload);
        peer.drain();
    }
}

const HEARTBEAT: Duration = Duration::from_millis(200);

#[tokio::test(flavor = "multi_thread")]
async fn async_the_heartbeat_and_pings() {
    let (tell, told) = std::sync::mpsc::channel();
    let (url, server) = serve(pings(tell));
    let began = Instant::now();
    let conn = mnemic::Connection::connect_with(&config(&url).with_heartbeat_interval(Some(HEARTBEAT))).await.unwrap();
    let first = tokio::task::block_in_place(|| told.recv_timeout(Duration::from_secs(30))).unwrap();
    assert!(first.duration_since(began) >= HEARTBEAT, "the heartbeat waited for its interval");
    conn.ping().await.unwrap();
    drop(conn);
    server.join().unwrap();
}

#[test]
fn blocking_the_heartbeat_and_pings() {
    let (tell, told) = std::sync::mpsc::channel();
    let (url, server) = serve(pings(tell));
    let began = Instant::now();
    let conn =
        mnemic::blocking::Connection::connect_with(&config(&url).with_heartbeat_interval(Some(HEARTBEAT))).unwrap();
    let first = told.recv_timeout(Duration::from_secs(30)).unwrap();
    assert!(first.duration_since(began) >= HEARTBEAT, "the heartbeat waited for its interval");
    conn.ping().unwrap();
    drop(conn);
    server.join().unwrap();
}

const MANY: i32 = 200_000;

/// The server writes far more rows than the socket buffers hold; while the client reads nothing, the server is held
/// back, and once the client reads, every row arrives.
fn many_rows(progress: Arc<AtomicUsize>) -> impl FnOnce(&mut Peer) + Send {
    move |peer| {
        peer.accept_connect();
        let (id, _) = peer.statement();
        peer.schema(id);
        let item = "x".repeat(300);
        for i in 0..MANY {
            let mut body = id.to_le_bytes().to_vec();
            body.extend_from_slice(&support::order_row(i, &item, 0));
            let frame = support::frame(0xA4, &body);
            peer.send_raw(&frame);
            progress.fetch_add(frame.len(), Ordering::Relaxed);
        }
        peer.end(id, false);
        peer.drain();
    }
}

fn total_bytes() -> usize {
    usize::try_from(MANY).unwrap() * (5 + 4 + 13 + 4 + 300)
}

#[tokio::test(flavor = "multi_thread")]
async fn async_a_slow_reader_holds_the_server_back() {
    let progress = Arc::new(AtomicUsize::new(0));
    let (url, server) = serve(many_rows(Arc::clone(&progress)));
    let conn = mnemic::Connection::connect_with(&config(&url).with_row_buffer_bytes(256 * 1024)).await.unwrap();
    let mut rows = conn.query("FROM [Shop].[Orders]").await.unwrap();
    rows.next().await.unwrap().unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let written = progress.load(Ordering::Relaxed);
    assert!(
        written < total_bytes() / 2,
        "the server wrote {written} of {} bytes while nothing was read",
        total_bytes()
    );
    let mut count = 1;
    while let Some(row) = rows.next().await {
        row.unwrap();
        count += 1;
    }
    assert_eq!(count, MANY);
    drop((rows, conn));
    server.join().unwrap();
}

#[test]
fn blocking_a_slow_reader_holds_the_server_back() {
    let progress = Arc::new(AtomicUsize::new(0));
    let (url, server) = serve(many_rows(Arc::clone(&progress)));
    let conn = mnemic::blocking::Connection::connect_with(&config(&url).with_row_buffer_bytes(256 * 1024)).unwrap();
    let mut rows = conn.query("FROM [Shop].[Orders]").unwrap();
    rows.next().unwrap().unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let written = progress.load(Ordering::Relaxed);
    assert!(
        written < total_bytes() / 2,
        "the server wrote {written} of {} bytes while nothing was read",
        total_bytes()
    );
    assert_eq!(rows.by_ref().map(Result::unwrap).count() + 1, usize::try_from(MANY).unwrap());
    drop((rows, conn));
    server.join().unwrap();
}

fn tls_session(peer: &mut Peer) {
    peer.accept_connect();
    let (id, _) = peer.statement();
    peer.mql_ok(id, None);
    peer.drain();
}

/// A URL of a scripted TLS server that carries this fingerprint.
fn fingerprint_url(url: &str, fingerprint: &str) -> String {
    format!("{}?fingerprint={fingerprint}", tls_url(url))
}

#[tokio::test(flavor = "multi_thread")]
async fn async_tls_fingerprints_roots_and_validity() {
    let (pem, cert, key) = certificate_pem(2000, 2999);
    let fingerprint = CertificateFingerprint::of_certificate(&cert).unwrap();
    let (url, server) = serve_tls(server_config(cert.clone(), key.clone_key()), tls_session);
    let trusted = config(&tls_url(&url)).with_certificate_fingerprint(fingerprint);
    let conn = mnemic::Connection::connect_with(&trusted).await.unwrap();
    conn.execute("SET X 1").await.unwrap();
    conn.close().await.unwrap();
    server.join().unwrap();

    let wrong: CertificateFingerprint = "00".repeat(32).parse().unwrap();
    let (url, server) = serve_tls(server_config(cert.clone(), key.clone_key()), tls_session);
    let error = mnemic::Connection::connect_with(&config(&tls_url(&url)).with_certificate_fingerprint(wrong))
        .await
        .unwrap_err();
    let message = error.to_string();
    assert!(message.contains(&format!("its fingerprint is {fingerprint}, not the trusted {wrong}")), "{message}");
    server.join().unwrap();

    // An authority read from PEM through the re-exported reader, as the guide reads one from a file.
    let (url, server) = serve_tls(server_config(cert.clone(), key.clone_key()), tls_session);
    let authority = mnemic::tls::CertificateDer::pem_slice_iter(pem.as_bytes()).collect::<Result<Vec<_>, _>>().unwrap();
    assert_eq!(authority, std::slice::from_ref(&cert));
    let roots = config(&tls_url(&url).replace("127.0.0.1", "localhost")).with_root_certificates(authority);
    mnemic::Connection::connect_with(&roots).await.unwrap().execute("SET X 1").await.unwrap();
    server.join().unwrap();

    // The same authority added to the platform's trust store, as mnemic-codegen --ca-file adds one.
    let (url, server) = serve_tls(server_config(cert.clone(), key.clone_key()), tls_session);
    let extra = config(&tls_url(&url).replace("127.0.0.1", "localhost")).with_extra_root_certificates([cert.clone()]);
    mnemic::Connection::connect_with(&extra).await.unwrap().execute("SET X 1").await.unwrap();
    server.join().unwrap();

    let (expired, expired_key, fingerprint) = fingerprinted_certificate(2000, 2001);
    let (url, server) = serve_tls(server_config(expired, expired_key), tls_session);
    let error = mnemic::Connection::connect_with(&config(&fingerprint_url(&url, &fingerprint))).await.unwrap_err();
    let message = error.to_string().to_lowercase();
    assert!(message.contains("expired"), "a trusted certificate outside its validity: {error}");
    server.join().unwrap();
}

/// How a test trusts a scripted server: from its URL, the fingerprint's text and the fingerprint.
type Trusting = fn(&str, &str, CertificateFingerprint) -> Config;

/// The fingerprint is the SHA-256 of the certificate's `subjectPublicKeyInfo`, which the client takes from the
/// certificate the server presents, and in the URL it trusts the server as in the options, both together when they
/// name the same bytes in any spelling: the hash of the whole certificate names no key and is refused.
#[tokio::test(flavor = "multi_thread")]
async fn async_a_fingerprint_names_the_servers_key_in_the_url_and_the_options() {
    let (cert, key, fingerprint) = fingerprinted_certificate(2000, 2999);
    assert_eq!(CertificateFingerprint::of_certificate(&cert).unwrap().to_string(), fingerprint);
    let option: CertificateFingerprint = fingerprint.parse().unwrap();
    let cases: [(&str, Trusting); 3] = [
        ("the options", |url, _, option| config(&tls_url(url)).with_certificate_fingerprint(option)),
        ("the URL", |url, text, _| config(&fingerprint_url(url, text))),
        ("both", |url, text, option| config(&fingerprint_url(url, text)).with_certificate_fingerprint(option)),
    ];
    for (case, trusting) in cases {
        let (url, server) = serve_tls(server_config(cert.clone(), key.clone_key()), tls_session);
        let trusted = trusting(&url, &fingerprint.to_lowercase(), option);
        let conn = mnemic::Connection::connect_with(&trusted).await.unwrap_or_else(|e| panic!("{case}: {e}"));
        conn.execute("SET X 1").await.unwrap();
        conn.close().await.unwrap();
        server.join().unwrap();
    }
    let whole = whole_certificate_hash(&cert);
    let (url, server) = serve_tls(server_config(cert.clone(), key.clone_key()), tls_session);
    let error = mnemic::Connection::connect_with(&config(&fingerprint_url(&url, &whole))).await.unwrap_err();
    let message = error.to_string();
    assert!(message.contains(&format!("its fingerprint is {fingerprint}, not the trusted {whole}")), "{message}");
    server.join().unwrap();
}

#[test]
fn a_root_certificate_that_is_none_is_refused_by_what_it_is_before_a_socket_opens() {
    // Nothing listens on the port: the refusal comes first.
    let not_a_certificate = mnemic::tls::CertificateDer::from(vec![0u8, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
    let (cert, _) = certificate(2000, 2999);
    mnemic::tls::check_root_certificates(std::slice::from_ref(&cert)).unwrap();
    let checked = mnemic::tls::check_root_certificates(&[cert.clone(), not_a_certificate.clone()]).unwrap_err();
    assert!(checked.to_string().contains("root certificate 2 is no certificate"), "{checked}");
    let url = "tcps://sa:pw@127.0.0.1:1/shop";
    for (trust, config) in [
        ("extra roots", config(url).with_extra_root_certificates([cert.clone(), not_a_certificate.clone()])),
        ("roots", config(url).with_root_certificates([cert.clone(), not_a_certificate.clone()])),
    ] {
        let error = mnemic::blocking::Connection::connect_with(&config).unwrap_err();
        assert!(matches!(error, Error::Refused(_)), "{trust}: {error:?}");
        let message = error.to_string();
        assert!(message.contains("root certificate 2 is no certificate"), "{trust}: {message}");
        assert!(!message.contains("platform"), "{trust}: the refusal names the certificate: {message}");
    }
}

#[test]
fn blocking_tls_fingerprints_and_validity() {
    let (cert, key, fingerprint) = fingerprinted_certificate(2000, 2999);
    let (url, server) = serve_tls(server_config(cert.clone(), key.clone_key()), tls_session);
    let trusted = config(&tls_url(&url)).with_certificate_fingerprint(fingerprint.parse().unwrap());
    let conn = mnemic::blocking::Connection::connect_with(&trusted).unwrap();
    conn.execute("SET X 1").unwrap();
    conn.close().unwrap();
    server.join().unwrap();

    let (url, server) = serve_tls(server_config(cert.clone(), key.clone_key()), tls_session);
    let conn = mnemic::blocking::Connection::connect_with(&config(&fingerprint_url(&url, &fingerprint))).unwrap();
    conn.execute("SET X 1").unwrap();
    conn.close().unwrap();
    server.join().unwrap();

    let wrong: CertificateFingerprint = "11".repeat(32).parse().unwrap();
    let (url, server) = serve_tls(server_config(cert.clone(), key.clone_key()), tls_session);
    let wrongly = config(&tls_url(&url)).with_certificate_fingerprint(wrong);
    let error = mnemic::blocking::Connection::connect_with(&wrongly).unwrap_err();
    let message = error.to_string();
    assert!(message.contains(&format!("its fingerprint is {fingerprint}, not the trusted {wrong}")), "{message}");
    server.join().unwrap();

    let whole = whole_certificate_hash(&cert);
    let (url, server) = serve_tls(server_config(cert, key), tls_session);
    let error = mnemic::blocking::Connection::connect_with(&config(&fingerprint_url(&url, &whole))).unwrap_err();
    assert!(error.to_string().contains("not the trusted"), "the whole certificate's hash is refused: {error}");
    server.join().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn mutual_tls_presents_the_client_certificate() {
    let (cert, key) = certificate(2000, 2999);
    let (client_cert, client_key) = certificate(2000, 2999);
    let mut roots = rustls::RootCertStore::empty();
    roots.add(client_cert.clone()).unwrap();
    let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(Arc::new(roots), support::provider())
        .build()
        .unwrap();
    let server_tls = Arc::new(
        rustls::ServerConfig::builder_with_provider(support::provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_client_cert_verifier(verifier)
            .with_single_cert(vec![cert.clone()], key)
            .unwrap(),
    );
    let fingerprint = CertificateFingerprint::of_certificate(&cert).unwrap();
    let (url, server) = serve_tls(Arc::clone(&server_tls), tls_session);
    let with_cert = config(&tls_url(&url))
        .with_certificate_fingerprint(fingerprint)
        .with_client_certificate(ClientCertificate::new(vec![client_cert], client_key));
    mnemic::Connection::connect_with(&with_cert).await.unwrap().execute("SET X 1").await.unwrap();
    server.join().unwrap();

    let (url, server) = serve_tls(server_tls, tls_session);
    let without = config(&tls_url(&url)).with_certificate_fingerprint(fingerprint);
    assert!(mnemic::Connection::connect_with(&without).await.is_err());
    server.join().unwrap();
}

/// Rows that arrive after a cancel are held until the answer says what they are, up to a bound: past it the
/// connection closes and the request's outcome is unknown.
fn rows_after_cancel(peer: &mut Peer) {
    peer.accept_connect();
    let (id, _) = peer.statement();
    peer.expect(CANCEL);
    peer.schema(id);
    let item = "x".repeat(1000);
    for i in 0..200 {
        peer.row(id, &support::order_row(i, &item, 0));
    }
    peer.drain();
}

#[tokio::test(flavor = "multi_thread")]
async fn async_rows_held_after_a_cancel_are_bounded() {
    let (url, server) = serve(rows_after_cancel);
    let conn = mnemic::Connection::connect_with(&config(&url).with_cancelled_rows_bytes(16 * 1024)).await.unwrap();
    let error = conn.execute(timed("UPDATE [Shop].[Orders] SET ([Qty]: 0) RETURNING [Id]")).await.unwrap_err();
    assert_eq!(error.outcome(), Some(RequestOutcome::Unknown), "{error}");
    assert!(!conn.is_open());
    drop(conn);
    server.join().unwrap();
}

#[test]
fn blocking_rows_held_after_a_cancel_are_bounded() {
    let (url, server) = serve(rows_after_cancel);
    let conn = mnemic::blocking::Connection::connect_with(&config(&url).with_cancelled_rows_bytes(16 * 1024)).unwrap();
    let error = conn.execute(timed("UPDATE [Shop].[Orders] SET ([Qty]: 0) RETURNING [Id]")).unwrap_err();
    assert_eq!(error.outcome(), Some(RequestOutcome::Unknown), "{error}");
    assert!(!conn.is_open());
    drop(conn);
    server.join().unwrap();
}

/// A refused `ResetSession` closes the connection at once: the client sends nothing more on it.
fn refuse_reset(peer: &mut Peer) {
    peer.accept_connect();
    let body = peer.expect(support::RESET);
    peer.error(u32::from_le_bytes(body[..4].try_into().unwrap()), 9, "INTERNAL_ERROR");
    assert!(peer.read().is_none(), "the client sent something after the refused reset");
}

#[tokio::test(flavor = "multi_thread")]
async fn async_a_refused_reset_closes_the_connection() {
    let (url, server) = serve(refuse_reset);
    let conn = mnemic::Connection::connect(&url).await.unwrap();
    assert_eq!(conn.reset().await.unwrap_err().code(), Some("INTERNAL_ERROR"));
    assert!(!conn.is_open());
    server.join().unwrap();
}

#[test]
fn blocking_a_refused_reset_closes_the_connection() {
    let (url, server) = serve(refuse_reset);
    let conn = mnemic::blocking::Connection::connect(&url).unwrap();
    assert_eq!(conn.reset().unwrap_err().code(), Some("INTERNAL_ERROR"));
    assert!(!conn.is_open());
    server.join().unwrap();
}

/// A connection that ends before its Connect is answered is a connection failure, which a Connect has no outcome of.
fn end_before_connect_ok(peer: &mut Peer) {
    peer.expect(support::CONNECT);
}

#[tokio::test(flavor = "multi_thread")]
async fn async_a_connect_without_its_answer_is_a_connection_failure() {
    let (url, server) = serve(end_before_connect_ok);
    let error = mnemic::Connection::connect(&url).await.unwrap_err();
    assert!(matches!(&error, Error::Connection(c) if c.outcome() == RequestOutcome::NotSent), "{error}");
    server.join().unwrap();
}

#[test]
fn blocking_a_connect_without_its_answer_is_a_connection_failure() {
    let (url, server) = serve(end_before_connect_ok);
    let error = mnemic::blocking::Connection::connect(&url).unwrap_err();
    assert!(matches!(&error, Error::Connection(c) if c.outcome() == RequestOutcome::NotSent), "{error}");
    server.join().unwrap();
}
