// SPDX-License-Identifier: Apache-2.0

//! Support for the integration tests: the servers the environment names (`AGENTS.md`, testing against a server),
//! names unique to a run, databases that drop themselves, and the certificate a TLS server presents. A test fails, never
//! skips, when a variable is missing.

#![allow(clippy::must_use_candidate)]

use std::ffi::OsString;
use std::net::TcpStream;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mnemic::Config;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme};

/// The servers the tests run against.
pub struct Servers {
    /// A `tcp://` URL of a plaintext server whose user may create and drop databases, without a database.
    pub url: String,
    /// A `tcps://` URL of a TLS server with an automatic self-signed certificate.
    pub tls_url: String,
    /// That server's certificate fingerprint, the SHA-256 of its public key, as its startup log prints it.
    pub fingerprint: String,
}

/// The servers `MNEMIC_TEST_URL`, `MNEMIC_TEST_TLS_URL` and `MNEMIC_TEST_TLS_FINGERPRINT` name; a missing one fails the
/// test.
pub fn servers() -> Servers {
    let mut missing = Vec::new();
    let mut read = |name: &str| {
        let value = std::env::var(name).unwrap_or_default().trim().to_owned();
        if value.is_empty() {
            missing.push(name.to_owned());
        }
        value
    };
    let servers = Servers {
        url: read("MNEMIC_TEST_URL"),
        tls_url: read("MNEMIC_TEST_TLS_URL"),
        fingerprint: read("MNEMIC_TEST_TLS_FINGERPRINT"),
    };
    assert!(
        missing.is_empty(),
        "FAIL: {} not set: the integration tests need a running Mnemic server (see rust/AGENTS.md)",
        missing.join(", ")
    );
    servers
}

/// A name unique to this run: the prefix, the process, the time and a counter.
pub fn unique(prefix: &str) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or_default();
    format!("{prefix}_{:x}_{:x}_{}", std::process::id(), nanos & 0xFFFF_FFFF, NEXT.fetch_add(1, Ordering::Relaxed))
}

/// The environment `mnemic-codegen` reads in a test, through `cli::main_with`: `RUSTFMT` as the process holds it, so the
/// command formats with the rustfmt the library does, and `MNEMIC_URL` and `MNEMIC_TLS_FINGERPRINT` unset, so the command
/// takes the URL and the fingerprint only from the test's options, whatever the caller's shell exports.
pub fn codegen_environment(name: &str) -> Option<OsString> {
    match name {
        "RUSTFMT" => std::env::var_os(name),
        _ => None,
    }
}

/// The configuration of a URL bound to `database`, empty for a server-level connection.
pub fn config(url: &str, database: &str) -> Config {
    Config::parse(url).expect("the test URL").with_database(database)
}

/// A server-level blocking connection to the plaintext server.
pub fn admin(servers: &Servers) -> mnemic::blocking::Connection {
    mnemic::blocking::Connection::connect_with(&config(&servers.url, "")).expect("a server-level connection")
}

/// A database made for one test, dropped when it is.
pub struct Database {
    pub name: String,
    url: String,
}

impl Database {
    /// Creates a database whose name starts with `prefix` on the plaintext server.
    pub fn create(servers: &Servers, prefix: &str) -> Self {
        let name = unique(prefix);
        admin(servers).execute(format!("CREATE DATABASE [{name}]")).expect("CREATE DATABASE");
        Self { name, url: servers.url.clone() }
    }

    /// The configuration of a connection bound to it.
    pub fn config(&self) -> Config {
        config(&self.url, &self.name)
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        if let Ok(conn) = mnemic::blocking::Connection::connect_with(&config(&self.url, "")) {
            let _ = conn.execute(format!("DROP DATABASE [{}]", self.name));
        }
    }
}

/// Records the certificate a server presents, and accepts it.
#[derive(Debug)]
struct Capture {
    certificate: Arc<Mutex<Option<CertificateDer<'static>>>>,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for Capture {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        *self.certificate.lock().unwrap() = Some(end_entity.clone().into_owned());
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

/// The certificate the TLS server at `url` presents, read by a handshake of its own that accepts any certificate and
/// sends nothing after it.
pub fn presented_certificate(url: &str) -> CertificateDer<'static> {
    let tls = Config::parse(url).expect("the TLS test URL");
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let certificate = Arc::new(Mutex::new(None));
    let verifier = Capture { certificate: certificate.clone(), provider: provider.clone() };
    let client = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    let name = ServerName::try_from(tls.host().to_owned()).unwrap();
    let mut connection = ClientConnection::new(Arc::new(client), name).unwrap();
    let mut socket = TcpStream::connect((tls.host(), tls.port())).unwrap();
    socket.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    while connection.is_handshaking() {
        connection.complete_io(&mut socket).unwrap();
    }
    certificate.lock().unwrap().take().expect("the TLS server presented a certificate")
}
