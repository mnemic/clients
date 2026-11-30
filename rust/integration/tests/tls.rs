// SPDX-License-Identifier: Apache-2.0

//! TLS against a live server's own certificate: trusted by the fingerprint its startup log prints, in the options, in
//! the URL and in both, through both APIs; the fingerprint the client takes from the certificate the server presents,
//! the SHA-256 of its `subjectPublicKeyInfo`, is the logged one; a wrong fingerprint and the hash of the whole
//! certificate are refused, naming the fingerprint the server presented; and without a fingerprint the platform's
//! trust store refuses the certificate. Every test fails, never skips, when the environment names no server.

use mnemic::{CertificateFingerprint, Config, Error};
use mnemic_integration::{config, presented_certificate, servers};
use rustls::pki_types::CertificateDer;

/// The TLS test URL with this fingerprint's text as its query.
fn fingerprint_url(tls_url: &str, fingerprint: &str) -> String {
    format!("{tls_url}?fingerprint={fingerprint}")
}

#[tokio::test(flavor = "multi_thread")]
async fn the_logged_fingerprint_trusts_the_server_in_the_options_the_url_and_both() {
    let servers = servers();
    let fingerprint: CertificateFingerprint = servers.fingerprint.parse().unwrap();
    let by_url = Config::parse(&fingerprint_url(&servers.tls_url, &servers.fingerprint.to_lowercase())).unwrap();
    for (case, trusted) in [
        ("the options", config(&servers.tls_url, "").with_certificate_fingerprint(fingerprint)),
        ("both", by_url.clone().with_certificate_fingerprint(fingerprint)),
        ("the URL", by_url),
    ] {
        let conn = mnemic::Connection::connect_with(&trusted).await.unwrap_or_else(|e| panic!("{case}: {e}"));
        conn.execute("LIST DATABASE").await.unwrap();
        conn.close().await.unwrap();
        let blocking = mnemic::blocking::Connection::connect_with(&trusted).unwrap_or_else(|e| panic!("{case}: {e}"));
        blocking.execute("LIST DATABASE").unwrap();
        blocking.close().unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_presented_certificates_fingerprint_is_the_logged_one_and_its_whole_hash_trusts_nothing() {
    let servers = servers();
    let presented = presented_certificate(&servers.tls_url);
    let fingerprint = CertificateFingerprint::of_certificate(&presented).unwrap();
    assert_eq!(fingerprint.to_string(), servers.fingerprint.to_uppercase().replace(':', ""));
    let whole = whole_certificate_hash(&presented);
    assert_ne!(whole, fingerprint.to_string());
    let by_whole = Config::parse(&fingerprint_url(&servers.tls_url, &whole)).unwrap();
    let expected = format!("its fingerprint is {fingerprint}, not the trusted {whole}");
    let error = mnemic::Connection::connect_with(&by_whole).await.unwrap_err();
    assert!(matches!(error, Error::Connection(_)) && error.to_string().contains(&expected), "{error}");
    let error = mnemic::blocking::Connection::connect_with(&by_whole).unwrap_err();
    assert!(matches!(error, Error::Connection(_)) && error.to_string().contains(&expected), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_fingerprint_and_none_are_refused() {
    let servers = servers();
    let fingerprint: CertificateFingerprint = servers.fingerprint.parse().unwrap();
    let mut bytes = *fingerprint.as_bytes();
    bytes[0] ^= 0xFF;
    let wrong = CertificateFingerprint::from_bytes(bytes);
    let wrongly = config(&servers.tls_url, "").with_certificate_fingerprint(wrong);
    let expected = format!("its fingerprint is {fingerprint}, not the trusted {wrong}");
    let error = mnemic::Connection::connect_with(&wrongly).await.unwrap_err();
    assert!(error.to_string().contains(&expected), "{error}");
    let error = mnemic::blocking::Connection::connect_with(&wrongly).unwrap_err();
    assert!(error.to_string().contains(&expected), "{error}");
    // Without a fingerprint, the platform's trust store refuses the server's own certificate.
    assert!(mnemic::Connection::connect_with(&config(&servers.tls_url, "")).await.is_err());
}

/// The SHA-256 of a certificate's whole DER as 64 upper-case hexadecimal digits, which names no key.
fn whole_certificate_hash(certificate: &CertificateDer<'_>) -> String {
    use rustls::crypto::hash::HashAlgorithm;
    let provider = rustls::crypto::aws_lc_rs::default_provider();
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
    sha256.hash(certificate.as_ref()).as_ref().iter().fold(String::new(), |mut text, b| {
        use std::fmt::Write;
        let _ = write!(text, "{b:02X}");
        text
    })
}
