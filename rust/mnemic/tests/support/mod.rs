// SPDX-License-Identifier: Apache-2.0

//! A scripted loopback server for the transport tests: each test writes, as a closure, the frames the server reads
//! and the frames it answers with, plain or inside TLS.

#![allow(dead_code, unreachable_pub)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

pub const CONNECT: u8 = 0x60;
pub const RESET: u8 = 0x61;
pub const CANCEL: u8 = 0x62;
pub const CONNECT_WITH_SESSION_PARAMETERS: u8 = 0x63;
pub const PING: u8 = 0x70;
pub const EXECUTE: u8 = 0xA0;

/// Statements whose first word, past white space and comments, is `SUBSCRIBE` in some case: a subscription is made
/// of each.
pub const SUBSCRIBES: [&str; 5] = [
    "subscribe TO [Shop].[Orders]",
    "SuBsCrIbE TO [Shop].[Orders]",
    "/* a /* nested */ comment */ SUBSCRIBE TO [Shop].[Orders]",
    "-- a line comment, which a carriage return ends\rSUBSCRIBE TO [Shop].[Orders]",
    " \t\n\u{b}\u{c}SUBSCRIBE TO [Shop].[Orders]",
];

/// Statements whose first word is no `SUBSCRIBE`: a word that only begins with it, `UNSUBSCRIBE`, a `SUBSCRIBE`
/// inside a comment, which nests or runs on past a line separator, in brackets or after white space MQL does not
/// skip, another statement and none. Each is refused before it is sent, and before a pool leases a connection for it.
pub const NOT_SUBSCRIBES: [&str; 14] = [
    "SUBSCRIBED TO [Shop].[Orders]",
    "SUBSCRIBE1 TO [Shop].[Orders]",
    "SUBSCRIBE_ TO [Shop].[Orders]",
    "UNSUBSCRIBE @subscription",
    "-- SUBSCRIBE TO [Shop].[Orders]",
    "/* /* */ SUBSCRIBE TO [Shop].[Orders] */ FROM [Shop].[Orders]",
    "[SUBSCRIBE] TO [Shop].[Orders]",
    "-- a line separator ends no comment\u{2028}SUBSCRIBE TO [Shop].[Orders]",
    "\u{a0}SUBSCRIBE TO [Shop].[Orders]",
    "\u{85}SUBSCRIBE TO [Shop].[Orders]",
    "\u{2028}SUBSCRIBE TO [Shop].[Orders]",
    " \u{3000}SUBSCRIBE TO [Shop].[Orders]",
    "FROM [Shop].[Orders]",
    "",
];

/// The kit's schema of `[Id] INT32 PRIMARY KEY, [Item] STRING NOT NULL, [Qty] INT32 NOT NULL`.
pub const ORDERS_SCHEMA: &str = "ff010100000000000300010200020049640c000004004974656d0100000300517479";

pub trait Stream: Read + Write + Send {}
impl<T: Read + Write + Send> Stream for T {}

/// The server's side of one connection.
pub struct Peer {
    stream: Box<dyn Stream>,
}

pub fn frame(opcode: u8, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&u32::try_from(body.len() + 1).unwrap().to_le_bytes());
    out.push(opcode);
    out.extend_from_slice(body);
    out
}

pub fn hex(text: &str) -> Vec<u8> {
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap()).collect()
}

fn text16(out: &mut Vec<u8>, text: &str) {
    out.extend_from_slice(&u16::try_from(text.len()).unwrap().to_le_bytes());
    out.extend_from_slice(text.as_bytes());
}

/// The frame of a `SessionTerminated` notice, as a server that is shutting down sends it.
fn terminated() -> Vec<u8> {
    let mut body = Vec::new();
    text16(&mut body, "The server is shutting down.");
    body.push(3);
    body.push(18);
    body.extend_from_slice(b"SESSION_TERMINATED");
    frame(0x75, &body)
}

/// The body of a `BEGIN TRANSACTION`'s `MqlOk`, which names the transaction the session holds.
fn begun_body(id: u32) -> Vec<u8> {
    let mut body = id.to_le_bytes().to_vec();
    body.push(0x01);
    body.push(2);
    body.extend_from_slice(&0i64.to_le_bytes());
    text16(&mut body, "");
    body.push(1);
    body.extend_from_slice(&[0x11; 16]);
    body.push(0);
    body
}

/// A row of the kit's orders schema.
pub fn order_row(id: i32, item: &str, qty: i32) -> Vec<u8> {
    let mut doc = vec![0u8];
    doc.extend_from_slice(&13u32.to_le_bytes());
    doc.extend_from_slice(&id.to_le_bytes());
    doc.extend_from_slice(&qty.to_le_bytes());
    doc.extend_from_slice(&u32::try_from(item.len()).unwrap().to_le_bytes());
    doc.extend_from_slice(item.as_bytes());
    doc
}

/// The identifier and the text of an `ExecuteMql`'s body.
pub fn statement_of(body: &[u8]) -> (u32, String) {
    let id = u32::from_le_bytes(body[..4].try_into().unwrap());
    let flags = body[4];
    let at = 5 + if flags & 0x04 != 0 { 8 } else { 0 } + if flags & 0x10 != 0 { 16 } else { 0 };
    let len = usize::try_from(u32::from_le_bytes(body[at..at + 4].try_into().unwrap())).unwrap();
    (id, String::from_utf8(body[at + 4..at + 4 + len].to_vec()).unwrap())
}

impl Peer {
    /// The next frame's opcode and body, `None` at the end of the client's stream.
    pub fn read(&mut self) -> Option<(u8, Vec<u8>)> {
        let mut header = [0u8; 4];
        if self.stream.read_exact(&mut header).is_err() {
            return None;
        }
        let mut body = vec![0u8; usize::try_from(u32::from_le_bytes(header)).unwrap()];
        self.stream.read_exact(&mut body).ok()?;
        let opcode = body.remove(0);
        Some((opcode, body))
    }

    /// The next frame, which must be of `opcode`; Pings in between are answered.
    pub fn expect(&mut self, opcode: u8) -> Vec<u8> {
        loop {
            let (got, body) = self.read().unwrap_or_else(|| panic!("the stream ended where a 0x{opcode:02x} was due"));
            if got == PING && opcode != PING {
                self.send(0x71, &body);
                continue;
            }
            assert_eq!(got, opcode, "a 0x{got:02x} arrived where a 0x{opcode:02x} was due");
            return body;
        }
    }

    pub fn send(&mut self, opcode: u8, body: &[u8]) {
        let _ = self.stream.write_all(&frame(opcode, body));
        let _ = self.stream.flush();
    }

    pub fn send_raw(&mut self, bytes: &[u8]) {
        let _ = self.stream.write_all(bytes);
        let _ = self.stream.flush();
    }

    /// Reads a Connect and answers it with a Connect-Ok of schema level 1.
    pub fn accept_connect(&mut self) -> u32 {
        let body = self.expect(CONNECT);
        let id = u32::from_le_bytes(body[..4].try_into().unwrap());
        self.connect_ok(id);
        id
    }

    /// The Connect-Ok of schema level 1.
    pub fn connect_ok(&mut self, id: u32) {
        let mut ok = id.to_le_bytes().to_vec();
        ok.extend_from_slice(&1i32.to_le_bytes());
        ok.extend_from_slice(&1u16.to_le_bytes());
        text16(&mut ok, "0.0.0-test");
        self.send(0x80, &ok);
    }

    /// Reads a statement, returning its identifier and text.
    pub fn statement(&mut self) -> (u32, String) {
        statement_of(&self.expect(EXECUTE))
    }

    pub fn mql_ok(&mut self, id: u32, affected: Option<i64>) {
        let mut body = id.to_le_bytes().to_vec();
        body.push(0);
        body.push(if affected.is_some() { 1 } else { 2 });
        body.extend_from_slice(&affected.unwrap_or(0).to_le_bytes());
        text16(&mut body, "");
        body.extend_from_slice(&[0, 0]);
        self.send(0xA3, &body);
    }

    pub fn error(&mut self, id: u32, class: u8, code: &str) {
        let mut body = id.to_le_bytes().to_vec();
        body.push(0);
        text16(&mut body, "refused");
        body.push(class);
        body.push(u8::try_from(code.len()).unwrap());
        body.extend_from_slice(code.as_bytes());
        self.send(0x81, &body);
    }

    pub fn schema(&mut self, id: u32) {
        let mut body = id.to_le_bytes().to_vec();
        body.extend_from_slice(&hex(ORDERS_SCHEMA));
        self.send(0xA5, &body);
    }

    pub fn row(&mut self, id: u32, row: &[u8]) {
        let mut body = id.to_le_bytes().to_vec();
        body.extend_from_slice(row);
        self.send(0xA4, &body);
    }

    pub fn end(&mut self, id: u32, statement_outcome: bool) {
        self.end_state(id, 0, statement_outcome);
    }

    /// A `ResultEnd` that reports the session's `state`, such as the transaction the statement ran in.
    pub fn end_state(&mut self, id: u32, state: u8, statement_outcome: bool) {
        let mut body = id.to_le_bytes().to_vec();
        body.push(state);
        body.push(u8::from(statement_outcome));
        body.extend_from_slice(&(-1i64).to_le_bytes());
        self.send(0xA2, &body);
    }

    pub fn terminate(&mut self) {
        self.send_raw(&terminated());
    }

    /// An `Error` the server marked with the transaction it left in doubt, to a request that asked for it.
    pub fn error_in_doubt(&mut self, id: u32, class: u8, code: &str, transaction: mnemic::Uuid) {
        let mut body = id.to_le_bytes().to_vec();
        body.push(0);
        text16(&mut body, "in doubt");
        body.push(class);
        body.push(u8::try_from(code.len()).unwrap());
        body.extend_from_slice(code.as_bytes());
        body.push(1);
        body.extend_from_slice(transaction.as_bytes());
        self.send(0x81, &body);
    }

    /// A `StatementAnnotations` of one text value, `kit.note`.
    pub fn annotated(&mut self, id: u32, note: &str) {
        let mut body = id.to_le_bytes().to_vec();
        body.extend_from_slice(&[1, 8]);
        body.extend_from_slice(b"kit.note");
        body.push(1);
        body.extend_from_slice(&u32::try_from(note.len()).unwrap().to_le_bytes());
        body.extend_from_slice(note.as_bytes());
        self.send(0xA6, &body);
    }

    /// The server's `SessionEnded`, for the reason `MAINTENANCE`.
    pub fn end_session(&mut self) {
        let mut body = vec![11];
        body.extend_from_slice(b"MAINTENANCE");
        text16(&mut body, "The session was ended by the server.");
        body.extend_from_slice(&[1, 13]);
        body.extend_from_slice(b"SESSION_ENDED");
        self.send(0x77, &body);
    }

    /// The server's `SessionTerminated`, and a frame after it in the same write, which no server sends after its last
    /// frame, so the client reads both before the caller goes on.
    pub fn terminate_then(&mut self, opcode: u8, body: &[u8]) {
        let mut bytes = terminated();
        bytes.extend_from_slice(&frame(opcode, body));
        self.send_raw(&bytes);
    }

    /// An `Error` reporting `state`, and the server's `SessionTerminated` after it in the same write, so the client
    /// reads the session's end before the caller of the failed request goes on.
    pub fn error_then_terminate(&mut self, id: u32, state: u8, class: u8, code: &str) {
        let mut body = id.to_le_bytes().to_vec();
        body.push(state);
        text16(&mut body, "refused");
        body.push(class);
        body.push(u8::try_from(code.len()).unwrap());
        body.extend_from_slice(code.as_bytes());
        let mut bytes = frame(0x81, &body);
        bytes.extend_from_slice(&terminated());
        self.send_raw(&bytes);
    }

    /// The `MqlOk` of a `BEGIN TRANSACTION`, and the server's `SessionTerminated` after it in the same write, so the
    /// session has ended when the client hands the transaction to its work.
    pub fn begun_then_terminate(&mut self, id: u32) {
        let mut bytes = frame(0xA3, &begun_body(id));
        bytes.extend_from_slice(&terminated());
        self.send_raw(&bytes);
    }

    /// An `MqlOk` reporting `state` as the session's state.
    pub fn mql_ok_state(&mut self, id: u32, state: u8, affected: Option<i64>) {
        let mut body = id.to_le_bytes().to_vec();
        body.push(state);
        body.push(if affected.is_some() { 1 } else { 2 });
        body.extend_from_slice(&affected.unwrap_or(0).to_le_bytes());
        text16(&mut body, "");
        body.extend_from_slice(&[0, 0]);
        self.send(0xA3, &body);
    }

    /// The `MqlOk` of a `BEGIN TRANSACTION` that began `transaction`.
    pub fn begun_as(&mut self, id: u32, transaction: mnemic::Uuid) {
        let mut body = begun_body(id);
        let at = body.len() - 17;
        body[at..at + 16].copy_from_slice(transaction.as_bytes());
        self.send(0xA3, &body);
    }

    /// The `MqlOk` of a `BEGIN TRANSACTION`: the session holds the transaction this names.
    pub fn begun(&mut self, id: u32) {
        self.send(0xA3, &begun_body(id));
    }

    /// An `Error` reporting `state` as the session's state.
    pub fn error_state(&mut self, id: u32, state: u8, class: u8, code: &str) {
        let mut body = id.to_le_bytes().to_vec();
        body.push(state);
        text16(&mut body, "refused");
        body.push(class);
        body.push(u8::try_from(code.len()).unwrap());
        body.extend_from_slice(code.as_bytes());
        self.send(0x81, &body);
    }

    /// The `MqlOk` of a `SUBSCRIBE` that made the subscription `sub` of `kind` (1 change, 2 dependency, 3 plugin).
    pub fn subscribed(&mut self, id: u32, sub: &str, kind: u8) {
        let mut body = id.to_le_bytes().to_vec();
        body.push(0x10);
        body.push(2);
        body.extend_from_slice(&0i64.to_le_bytes());
        text16(&mut body, "");
        body.push(0);
        body.push(1);
        text16(&mut body, sub);
        body.push(kind);
        self.send(0xA3, &body);
    }

    /// A change of the document with the INT32 key `key` to the change subscription `sub`.
    pub fn change(&mut self, sub: &str, key: i32, change_type: &str) {
        let mut body = Vec::new();
        text16(&mut body, sub);
        text16(&mut body, "[Shop].[Orders]");
        body.push(2);
        body.extend_from_slice(&key.to_le_bytes());
        text16(&mut body, change_type);
        body.extend_from_slice(&638_000_000_000_000_000i64.to_le_bytes());
        body.push(0);
        self.send(0x72, &body);
    }

    /// The server ends the change subscription `sub`.
    pub fn subscription_ended(&mut self, sub: &str) {
        let mut body = Vec::new();
        text16(&mut body, sub);
        text16(&mut body, "Subscription ended: Collection '[Shop].[Orders]' was dropped.");
        body.push(0);
        body.push(20);
        body.extend_from_slice(b"COLLECTION_NOT_FOUND");
        self.send(0x76, &body);
    }

    /// Reads a `ResetSession` and answers it with a Reset-Ok of schema level 1.
    pub fn accept_reset(&mut self) -> u32 {
        let body = self.expect(RESET);
        let id = u32::from_le_bytes(body[..4].try_into().unwrap());
        self.reset_ok(id);
        id
    }

    /// The Reset-Ok of schema level 1.
    pub fn reset_ok(&mut self, id: u32) {
        let mut ok = id.to_le_bytes().to_vec();
        ok.extend_from_slice(&1i32.to_le_bytes());
        self.send(0x80, &ok);
    }

    /// Answers rows of the orders schema and their end.
    pub fn rows(&mut self, id: u32, rows: &[(i32, &str, i32)]) {
        self.schema(id);
        for (i, item, q) in rows {
            self.row(id, &order_row(*i, item, *q));
        }
        self.end(id, false);
    }

    /// Reads until the client's stream ends, answering every Ping.
    pub fn drain(&mut self) {
        while let Some((opcode, body)) = self.read() {
            if opcode == PING {
                self.send(0x71, &body);
            }
        }
    }

    pub fn into_stream(self) -> Box<dyn Stream> {
        self.stream
    }
}

/// A server for one connection, plain TCP; the script runs on a thread of its own.
pub fn serve(script: impl FnOnce(&mut Peer) + Send + 'static) -> (String, JoinHandle<()>) {
    serve_with(None, script)
}

/// A server for one connection inside TLS with this configuration.
pub fn serve_tls(
    config: Arc<rustls::ServerConfig>,
    script: impl FnOnce(&mut Peer) + Send + 'static,
) -> (String, JoinHandle<()>) {
    serve_with(Some(config), script)
}

fn serve_with(
    tls: Option<Arc<rustls::ServerConfig>>,
    script: impl FnOnce(&mut Peer) + Send + 'static,
) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = std::thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        socket.set_nodelay(true).unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        let stream: Box<dyn Stream> = match tls {
            None => Box::new(socket),
            Some(config) => {
                let mut connection = rustls::ServerConnection::new(config).unwrap();
                let mut socket: TcpStream = socket;
                // A handshake the client refuses ends the script here.
                while connection.is_handshaking() {
                    if connection.complete_io(&mut socket).is_err() {
                        return;
                    }
                }
                Box::new(rustls::StreamOwned::new(connection, socket))
            }
        };
        let mut peer = Peer { stream };
        script(&mut peer);
    });
    let scheme = "tcp";
    (format!("{scheme}://sa:pw@127.0.0.1:{port}/shop"), handle)
}

/// A server for `n` connections in turn, each scripted by `script` with its index on a thread of its own.
pub fn serve_each(n: usize, script: impl Fn(usize, &mut Peer) + Send + Sync + 'static) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let script = Arc::new(script);
    let handle = std::thread::spawn(move || {
        let mut threads = Vec::new();
        for i in 0..n {
            let (socket, _) = listener.accept().unwrap();
            socket.set_nodelay(true).unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
            let script = Arc::clone(&script);
            threads.push(std::thread::spawn(move || {
                let mut peer = Peer { stream: Box::new(socket) };
                script(i, &mut peer);
            }));
        }
        for thread in threads {
            thread.join().unwrap();
        }
    });
    (format!("tcp://sa:pw@127.0.0.1:{port}/shop"), handle)
}

/// A self-signed certificate for `localhost` and 127.0.0.1, valid from `from` to `to` (years), and its key.
pub fn certificate(
    from: i32,
    to: i32,
) -> (rustls::pki_types::CertificateDer<'static>, rustls::pki_types::PrivateKeyDer<'static>) {
    let (_, cert, key, _) = issued(from, to);
    (cert, key)
}

/// [`certificate`], with the certificate also as PEM.
pub fn certificate_pem(
    from: i32,
    to: i32,
) -> (String, rustls::pki_types::CertificateDer<'static>, rustls::pki_types::PrivateKeyDer<'static>) {
    let (pem, cert, key, _) = issued(from, to);
    (pem, cert, key)
}

/// [`certificate`], with its fingerprint's text, the SHA-256 of the `subjectPublicKeyInfo` its key pair writes,
/// which the certificate holds as written: a source of the fingerprint apart from the client's own DER walk.
pub fn fingerprinted_certificate(
    from: i32,
    to: i32,
) -> (rustls::pki_types::CertificateDer<'static>, rustls::pki_types::PrivateKeyDer<'static>, String) {
    let (_, cert, key, subject_public_key_info) = issued(from, to);
    (cert, key, sha256_text(&subject_public_key_info))
}

/// A self-signed certificate as PEM and as DER, its key, and its key's `subjectPublicKeyInfo`.
fn issued(
    from: i32,
    to: i32,
) -> (String, rustls::pki_types::CertificateDer<'static>, rustls::pki_types::PrivateKeyDer<'static>, Vec<u8>) {
    use rcgen::PublicKeyData;
    let mut params = rcgen::CertificateParams::new(vec!["localhost".to_owned(), "127.0.0.1".to_owned()]).unwrap();
    params.not_before = rcgen::date_time_ymd(from, 1, 1);
    params.not_after = rcgen::date_time_ymd(to, 1, 1);
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = params.self_signed(&key).unwrap();
    let subject_public_key_info = key.subject_public_key_info();
    let der = rustls::pki_types::PrivateKeyDer::Pkcs8(key.serialize_der().into());
    (cert.pem(), cert.der().clone(), der, subject_public_key_info)
}

pub fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

/// A TLS server configuration presenting this certificate.
pub fn server_config(
    cert: rustls::pki_types::CertificateDer<'static>,
    key: rustls::pki_types::PrivateKeyDer<'static>,
) -> Arc<rustls::ServerConfig> {
    Arc::new(
        rustls::ServerConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .unwrap(),
    )
}

/// The SHA-256 of a certificate's whole DER, as a fingerprint's text: a hash of the certificate rather than of its key,
/// which a renewal changes, so no connection trusts it.
pub fn whole_certificate_hash(cert: &rustls::pki_types::CertificateDer<'_>) -> String {
    sha256_text(cert.as_ref())
}

/// The SHA-256 of these bytes as 64 upper-case hexadecimal digits.
fn sha256_text(bytes: &[u8]) -> String {
    use rustls::crypto::hash::HashAlgorithm;
    let provider = provider();
    let sha256 = provider
        .cipher_suites
        .iter()
        .find_map(|suite| match suite {
            rustls::SupportedCipherSuite::Tls13(s) if s.common.hash_provider.algorithm() == HashAlgorithm::SHA256 => {
                Some(s.common.hash_provider)
            }
            _ => None,
        })
        .unwrap();
    sha256.hash(bytes).as_ref().iter().fold(String::new(), |mut text, b| {
        use std::fmt::Write;
        let _ = write!(text, "{b:02X}");
        text
    })
}

/// The URL of a scripted server with another scheme.
pub fn tls_url(url: &str) -> String {
    url.replacen("tcp://", "tcps://", 1)
}
