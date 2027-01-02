// SPDX-License-Identifier: Apache-2.0

//! TLS for `tcps://`: TLS 1.2 or 1.3 through rustls, the operating system's trust store through
//! `rustls-platform-verifier`, authorities the application names, or a certificate fingerprint that replaces the chain
//! and host-name checks and still refuses a certificate outside its validity period; a client certificate for mutual
//! TLS (`connection.md#transport`).

use std::fmt;
use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::crypto::hash::HashAlgorithm;
use rustls::pki_types::{ServerName, UnixTime};
use rustls::{CertificateError, ClientConfig, DigitallySignedStruct, OtherError, SignatureScheme};

/// Reads certificates and keys from PEM, such as `CertificateDer::pem_file_iter("authority.pem")` for
/// [`Config::with_root_certificates`].
pub use rustls::pki_types::pem::PemObject;
pub use rustls::pki_types::{CertificateDer, PrivateKeyDer};

use crate::config::{CertificateFingerprint, Config, Trust};
use crate::error::{Error, Result};

/// The crypto provider the client's TLS runs on: aws-lc-rs when its feature is on. It is a `Result` because a build
/// without either provider has none.
#[cfg(feature = "aws-lc-rs")]
#[allow(clippy::unnecessary_wraps)]
fn provider() -> Result<Arc<CryptoProvider>> {
    Ok(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
}

/// The crypto provider the client's TLS runs on: ring, as aws-lc-rs's feature is off.
#[cfg(all(feature = "ring", not(feature = "aws-lc-rs")))]
#[allow(clippy::unnecessary_wraps)]
fn provider() -> Result<Arc<CryptoProvider>> {
    Ok(Arc::new(rustls::crypto::ring::default_provider()))
}

/// A build with neither provider's feature, such as a library's that leaves the choice to the application, opens
/// no `tcps://` connection.
#[cfg(not(any(feature = "aws-lc-rs", feature = "ring")))]
fn provider() -> Result<Arc<CryptoProvider>> {
    Err(Error::refused(
        "this build of the mnemic crate has no TLS crypto provider, so it opens no tcps:// connection: enable its          aws-lc-rs or ring feature",
    ))
}

/// A certificate a fingerprint refused: its fingerprint is none the connection trusts.
#[derive(Debug)]
pub struct FingerprintMismatch {
    presented: CertificateFingerprint,
    trusted: Vec<CertificateFingerprint>,
}

impl fmt::Display for FingerprintMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let trusted: Vec<String> = self.trusted.iter().map(ToString::to_string).collect();
        write!(f, "its fingerprint is {}, not the trusted {}", self.presented, trusted.join(" or "))
    }
}

impl std::error::Error for FingerprintMismatch {}

/// Whether a connection failed since its server's certificate is not trusted.
pub(crate) fn refused_certificate(error: &Error) -> bool {
    let mut source = std::error::Error::source(error);
    while let Some(error) = source {
        let tls = error.downcast_ref::<std::io::Error>().and_then(|io| io.get_ref()?.downcast_ref::<rustls::Error>());
        if matches!(tls, Some(rustls::Error::InvalidCertificate(_))) {
            return true;
        }
        source = error.source();
    }
    false
}

/// The error of a TLS handshake that failed, naming a refused certificate's reason.
pub(crate) fn handshake_error(host: &str, port: u16, error: std::io::Error) -> Error {
    let refused =
        |reason: &str| format!("the TLS handshake with {host}:{port} refused the server's certificate: {reason}");
    let message = match error.get_ref().and_then(|e| e.downcast_ref::<rustls::Error>()) {
        Some(rustls::Error::InvalidCertificate(certificate)) => match certificate {
            CertificateError::Other(OtherError(inner)) => match inner.downcast_ref::<FingerprintMismatch>() {
                Some(mismatch) => refused(&mismatch.to_string()),
                None => refused(&inner.to_string()),
            },
            CertificateError::Expired | CertificateError::ExpiredContext { .. } => refused("it has expired"),
            CertificateError::NotValidYet | CertificateError::NotValidYetContext { .. } => {
                refused("it is not valid yet")
            }
            other => refused(&format!("{other:?}")),
        },
        Some(other) => format!("the TLS handshake with {host}:{port} failed: {other}"),
        None => format!("the TLS handshake with {host}:{port} failed"),
    };
    Error::Connection(
        crate::error::ConnectionError::new(message, crate::error::RequestOutcome::NotSent).with_source(error),
    )
}

/// Refuses the first of `roots` no verifier can read as a certificate authority, such as DER that is no X.509
/// certificate, naming it by its position, counted from 1. A connection whose [`Config::with_root_certificates`] or
/// [`Config::with_extra_root_certificates`] holds one refuses it so before a socket opens, on every platform; a
/// program that reads authorities from a file, as `mnemic-codegen --ca-file` does, can check them before it connects.
///
/// # Errors
///
/// [`Error::Refused`], whose message names the certificate and why it cannot be read.
pub fn check_root_certificates(roots: &[CertificateDer<'_>]) -> Result<()> {
    for (i, root) in roots.iter().enumerate() {
        if let Err(e) = rustls::RootCertStore::empty().add(root.clone()) {
            let reason = match e {
                rustls::Error::InvalidCertificate(certificate) => format!("{certificate:?}"),
                other => other.to_string(),
            };
            return Err(Error::refused(format!(
                "root certificate {} is no certificate a verifier can read: {reason}",
                i + 1
            )));
        }
    }
    Ok(())
}

/// The platform's verifier, trusting `roots` besides its own.
#[cfg(not(target_os = "android"))]
fn platform_and(
    roots: &[CertificateDer<'static>],
    provider: &Arc<CryptoProvider>,
) -> Result<Arc<dyn ServerCertVerifier>> {
    let verifier = rustls_platform_verifier::Verifier::new_with_extra_roots(roots.to_vec(), Arc::clone(provider))
        .map_err(|e| Error::refused(format!("the platform's certificate verifier refused the added roots: {e}")))?;
    Ok(Arc::new(verifier))
}

/// Android's verifier takes no authorities besides its own.
#[cfg(target_os = "android")]
fn platform_and(
    _roots: &[CertificateDer<'static>],
    _provider: &Arc<CryptoProvider>,
) -> Result<Arc<dyn ServerCertVerifier>> {
    Err(Error::refused(
        "Android's certificate verifier takes no authorities besides its own; use with_root_certificates",
    ))
}

/// The `ClientConfig` of a `tcps://` connection, refusing what it cannot set up before any socket opens.
pub(crate) fn client_config(config: &Config) -> Result<Arc<ClientConfig>> {
    let provider = provider()?;
    let builder = ClientConfig::builder_with_provider(Arc::clone(&provider))
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .map_err(|e| Error::refused(format!("the TLS setup is refused: {e}")))?;
    // A fingerprint replaces every authority; `Config::check` refused it beside authorities the application named.
    let verifier: Arc<dyn ServerCertVerifier> = match (config.trusted_fingerprints().as_slice(), &config.trust) {
        (trusted @ [_, ..], _) => Arc::new(FingerprintVerifier::new(trusted.to_vec(), Arc::clone(&provider))?),
        ([], Trust::Roots(roots)) => {
            check_root_certificates(roots)?;
            let mut store = rustls::RootCertStore::empty();
            for root in roots.iter() {
                store.add(root.clone()).map_err(|e| Error::refused(format!("a root certificate is refused: {e}")))?;
            }
            rustls::client::WebPkiServerVerifier::builder_with_provider(Arc::new(store), Arc::clone(&provider))
                .build()
                .map_err(|e| Error::refused(format!("the root certificates are refused: {e}")))?
        }
        ([], Trust::Platform) => Arc::new(
            rustls_platform_verifier::Verifier::new(Arc::clone(&provider))
                .map_err(|e| Error::refused(format!("the platform's certificate verifier is unavailable: {e}")))?,
        ),
        ([], Trust::PlatformAnd(roots)) => {
            check_root_certificates(roots)?;
            platform_and(roots, &provider)?
        }
    };
    let builder = builder.dangerous().with_custom_certificate_verifier(verifier);
    let tls = match &config.client_certificate {
        Some(certificate) => builder
            .with_client_auth_cert(certificate.chain.clone(), certificate.key.clone_key())
            .map_err(|e| Error::refused(format!("the client certificate is refused: {e}")))?,
        None => builder.with_no_client_auth(),
    };
    Ok(Arc::new(tls))
}

/// The server name a `tcps://` connection sends and, without a fingerprint, checks: the URL's host.
pub(crate) fn server_name(host: &str) -> Result<ServerName<'static>> {
    ServerName::try_from(host.to_owned())
        .map_err(|_| Error::refused(format!("the host {host:?} is no DNS name or IP address TLS can name")))
}

/// The crypto provider's SHA-256, which a fingerprint is taken with.
fn sha256(provider: &CryptoProvider) -> Result<&'static dyn rustls::crypto::hash::Hash> {
    provider
        .cipher_suites
        .iter()
        .map(|suite| match suite {
            rustls::SupportedCipherSuite::Tls12(suite) => suite.common.hash_provider,
            rustls::SupportedCipherSuite::Tls13(suite) => suite.common.hash_provider,
        })
        .find(|hash| hash.algorithm() == HashAlgorithm::SHA256)
        .ok_or_else(|| Error::refused("the TLS crypto provider offers no SHA-256 to take a fingerprint with"))
}

/// The fingerprint of a certificate's DER, taken with `sha256` over its `subjectPublicKeyInfo` as the DER holds it
/// (RFC 7469, section 2.4), never over a key parsed and written anew; `None` for DER that is no certificate whose
/// `subjectPublicKeyInfo` can be found.
fn fingerprint_with(sha256: &dyn rustls::crypto::hash::Hash, der: &[u8]) -> Option<CertificateFingerprint> {
    let digest = sha256.hash(tbs(der)?.subject_public_key_info);
    let mut bytes = [0u8; 32];
    bytes.copy_from_slice(digest.as_ref());
    Some(CertificateFingerprint::from_bytes(bytes))
}

/// The fingerprint of a certificate's DER ([`CertificateFingerprint::of_certificate`]).
pub(crate) fn fingerprint_of(der: &[u8]) -> Result<CertificateFingerprint> {
    let provider = provider()?;
    fingerprint_with(sha256(&provider)?, der).ok_or_else(|| {
        Error::refused(
            "the certificate is no DER X.509 certificate whose subjectPublicKeyInfo can be found, so it has no \
             fingerprint",
        )
    })
}

/// Replaces the chain and host-name checks with the fingerprint's two: the fingerprint of the leaf equals one
/// the connection trusts, and the time lies within the leaf's validity period. The handshake's signatures are still
/// verified with the leaf's key, so the server proves it holds the private key the fingerprint names.
struct FingerprintVerifier {
    /// The fingerprints the leaf may have, one at least.
    trusted: Vec<CertificateFingerprint>,
    provider: Arc<CryptoProvider>,
    sha256: &'static dyn rustls::crypto::hash::Hash,
}

impl FingerprintVerifier {
    fn new(trusted: Vec<CertificateFingerprint>, provider: Arc<CryptoProvider>) -> Result<Self> {
        let sha256 = sha256(&provider)?;
        Ok(Self { trusted, provider, sha256 })
    }
}

impl fmt::Debug for FingerprintVerifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FingerprintVerifier").field("trusted", &self.trusted).finish_non_exhaustive()
    }
}

impl ServerCertVerifier for FingerprintVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let Some(presented) = fingerprint_with(self.sha256, end_entity.as_ref()) else {
            return Err(rustls::Error::InvalidCertificate(CertificateError::BadEncoding));
        };
        // Constant time, though the fingerprint is no secret: the comparison never depends on where the hashes differ.
        let differs = |trusted: &CertificateFingerprint| {
            presented.as_bytes().iter().zip(trusted.as_bytes()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) != 0
        };
        if self.trusted.iter().filter(|trusted| !differs(trusted)).count() == 0 {
            return Err(rustls::Error::InvalidCertificate(CertificateError::Other(OtherError(Arc::new(
                FingerprintMismatch { presented, trusted: self.trusted.clone() },
            )))));
        }
        let Some((not_before, not_after)) = validity(end_entity.as_ref()) else {
            return Err(rustls::Error::InvalidCertificate(CertificateError::BadEncoding));
        };
        let now = i64::try_from(now.as_secs()).unwrap_or(i64::MAX);
        if now < not_before {
            return Err(rustls::Error::InvalidCertificate(CertificateError::NotValidYet));
        }
        if now > not_after {
            return Err(rustls::Error::InvalidCertificate(CertificateError::Expired));
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

/// The DER tag of a `SEQUENCE`.
const SEQUENCE: u8 = 0x30;
/// The DER tag of an `INTEGER`.
const INTEGER: u8 = 0x02;
/// The tag of a `tbsCertificate`'s explicit `[0]` version.
const VERSION: u8 = 0xA0;

/// One DER element: its tag, its contents, the whole element, its tag and length included, and what follows it.
struct Element<'a> {
    tag: u8,
    contents: &'a [u8],
    encoded: &'a [u8],
    rest: &'a [u8],
}

/// The DER element `der` begins with (ITU-T X.690, sections 8.1 and 10.1): a one-byte tag, which every element the
/// certificate walk reads has, and a definite length in its shortest form, at most four bytes long; `None` for a
/// length written otherwise or contents the bytes do not hold.
fn element(der: &[u8]) -> Option<Element<'_>> {
    let (&tag, after_tag) = der.split_first()?;
    let (&first, rest) = after_tag.split_first()?;
    let (length, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let count = usize::from(first & 0x7F);
        if count == 0 || count > 4 || rest.len() < count || rest[0] == 0 {
            return None;
        }
        let length = rest[..count].iter().fold(0usize, |n, b| n << 8 | usize::from(*b));
        if length < 0x80 {
            return None;
        }
        (length, &rest[count..])
    };
    if rest.len() < length {
        return None;
    }
    let header = der.len() - rest.len();
    Some(Element { tag, contents: &rest[..length], encoded: &der[..header + length], rest: &rest[length..] })
}

/// What the client reads of an X.509 certificate's `tbsCertificate` (RFC 5280, section 4.1): its validity's contents,
/// and its `subjectPublicKeyInfo` as the certificate encodes it, tag and length included.
struct Tbs<'a> {
    validity: &'a [u8],
    subject_public_key_info: &'a [u8],
}

/// The [`Tbs`] of `der`, which holds one certificate and nothing after it: the `tbsCertificate` opens with an
/// explicit `[0]` version, absent from a version 1 certificate, followed by its serial number, its signature
/// algorithm, its issuer, its validity, its subject and its `subjectPublicKeyInfo`. `None` for DER of another shape.
fn tbs(der: &[u8]) -> Option<Tbs<'_>> {
    let certificate = element(der).filter(|c| c.tag == SEQUENCE && c.rest.is_empty())?;
    let body = element(certificate.contents).filter(|b| b.tag == SEQUENCE)?;
    let mut rest = body.contents;
    if rest.first() == Some(&VERSION) {
        rest = element(rest)?.rest;
    }
    let mut read = |expected: u8| {
        let field = element(rest).filter(|field| field.tag == expected)?;
        rest = field.rest;
        Some(field)
    };
    let _serial_number = read(INTEGER)?;
    let _signature = read(SEQUENCE)?;
    let _issuer = read(SEQUENCE)?;
    let validity = read(SEQUENCE)?.contents;
    let _subject = read(SEQUENCE)?;
    let subject_public_key_info = read(SEQUENCE)?.encoded;
    Some(Tbs { validity, subject_public_key_info })
}

/// The validity period of an X.509 certificate's DER encoding, as Unix seconds (RFC 5280, section 4.1.2.5): the
/// `notBefore` and `notAfter` of its `tbsCertificate`, each a `UTCTime` or a `GeneralizedTime`.
pub(crate) fn validity(der: &[u8]) -> Option<(i64, i64)> {
    let not_before = element(tbs(der)?.validity)?;
    let not_after = element(not_before.rest)?;
    Some((time(not_before.tag, not_before.contents)?, time(not_after.tag, not_after.contents)?))
}

/// A `UTCTime` (`YYMMDDHHMMSSZ`, years 1950 to 2049) or a `GeneralizedTime` (`YYYYMMDDHHMMSSZ`) as Unix seconds.
fn time(tag: u8, text: &[u8]) -> Option<i64> {
    let digits = |s: &[u8]| -> Option<i64> {
        s.iter().try_fold(0i64, |n, c| c.is_ascii_digit().then(|| n * 10 + i64::from(c - b'0')))
    };
    let (year, rest) = match (tag, text.len()) {
        (0x17, 13) => {
            let yy = digits(&text[..2])?;
            (if yy >= 50 { 1900 + yy } else { 2000 + yy }, &text[2..])
        }
        (0x18, 15) => (digits(&text[..4])?, &text[4..]),
        _ => return None,
    };
    if rest[10] != b'Z' {
        return None;
    }
    let (month, day) = (digits(&rest[..2])?, digits(&rest[2..4])?);
    let (hour, minute, second) = (digits(&rest[4..6])?, digits(&rest[6..8])?, digits(&rest[8..10])?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    // Days since 1970-01-01 of the civil date (Hinnant, days_from_civil).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + day_of_year - 719_468;
    Some(days * 86_400 + hour * 3600 + minute * 60 + second)
}

#[cfg(test)]
mod tests {
    use super::{element, time, validity};

    #[test]
    fn times_read_as_unix_seconds() {
        assert_eq!(time(0x17, b"700101000000Z"), Some(0));
        assert_eq!(time(0x17, b"491231235959Z"), Some(2_524_607_999));
        assert_eq!(time(0x18, b"20240615083000Z"), Some(1_718_440_200));
        assert_eq!(time(0x18, b"99991231235959Z"), Some(253_402_300_799));
        assert_eq!(time(0x17, b"700101000000+"), None);
        assert_eq!(time(0x18, b"2024061508300Z"), None);
        assert_eq!(time(0x18, b"20241315083000Z"), None);
    }

    #[test]
    fn a_truncated_certificate_has_no_validity() {
        assert_eq!(validity(&[]), None);
        assert_eq!(validity(&[0x30, 0x03, 0x30, 0x01, 0x02]), None);
        assert_eq!(validity(&[0x30, 0x84, 0xFF, 0xFF, 0xFF, 0xFF]), None);
    }

    #[test]
    fn an_element_is_read_only_with_its_length_in_its_shortest_form() {
        let short = element(&[0x04, 0x02, 0xAA, 0xBB, 0xCC]).unwrap();
        assert_eq!(
            (short.tag, short.contents, short.encoded, short.rest),
            (0x04, &[0xAA, 0xBB][..], &[0x04, 0x02, 0xAA, 0xBB][..], &[0xCC][..])
        );
        let mut long = vec![0x04, 0x81, 0x80];
        long.extend([0u8; 0x80]);
        let read = element(&long).unwrap();
        assert_eq!((read.contents.len(), read.encoded.len(), read.rest.len()), (0x80, 0x83, 0));
        // A long form that the short one could write, a length with a leading zero, an indefinite length, one of
        // five bytes and one the bytes do not hold.
        for der in [
            &[0x04, 0x81, 0x01, 0xAA][..],
            &[0x04, 0x82, 0x00, 0x80],
            &[0x04, 0x80],
            &[0x04, 0x85, 1, 0, 0, 0, 0],
            &[0x04, 0x02, 0xAA],
        ] {
            assert!(element(der).is_none(), "{der:02X?}");
        }
    }

    /// How a test writes an element's length.
    #[derive(Clone, Copy)]
    enum Length {
        /// DER's shortest form: one byte, for the short contents these tests write.
        Shortest,
        /// The long form with one length byte, which DER keeps for lengths of 128 and more.
        Long,
        /// The long form with two length bytes, the first of them zero.
        LeadingZero,
    }

    /// The element of `tag` holding `contents`, fewer than 128 bytes, its length written as `length` says.
    fn tlv(tag: u8, length: Length, contents: &[u8]) -> Vec<u8> {
        let count = u8::try_from(contents.len()).ok().filter(|count| *count < 0x80).unwrap();
        let length = match length {
            Length::Shortest => vec![count],
            Length::Long => vec![0x81, count],
            Length::LeadingZero => vec![0x82, 0, count],
        };
        [&[tag][..], &length, contents].concat()
    }

    /// A version 3 certificate valid from 2000 to 2100, its own length and its validity's written as `certificate`
    /// and `validity` say, and every other length in its shortest form.
    fn certificate(certificate: Length, validity: Length) -> Vec<u8> {
        use Length::Shortest;
        let period = [tlv(0x17, Shortest, b"000101000000Z"), tlv(0x18, Shortest, b"21000101000000Z")].concat();
        let tbs = [
            tlv(0xA0, Shortest, &tlv(0x02, Shortest, &[2])),
            tlv(0x02, Shortest, &[1]),
            tlv(0x30, Shortest, &[]),
            tlv(0x30, Shortest, &[]),
            tlv(0x30, validity, &period),
            tlv(0x30, Shortest, &[]),
            tlv(0x30, Shortest, &[]),
        ]
        .concat();
        let body = [tlv(0x30, Shortest, &tbs), tlv(0x30, Shortest, &[]), tlv(0x03, Shortest, &[0])].concat();
        tlv(0x30, certificate, &body)
    }

    #[test]
    fn a_certificate_is_read_only_with_every_length_in_its_shortest_form_and_nothing_after_it() {
        use Length::{LeadingZero, Long, Shortest};
        assert_eq!(validity(&certificate(Shortest, Shortest)), Some((946_684_800, 4_102_444_800)));
        let mut trailing = certificate(Shortest, Shortest);
        trailing.push(0);
        let refused = [
            ("a byte after the certificate", trailing),
            ("the certificate's length in the long form", certificate(Long, Shortest)),
            ("the certificate's length with a leading zero", certificate(LeadingZero, Shortest)),
            ("the validity's length in the long form", certificate(Shortest, Long)),
            ("the validity's length with a leading zero", certificate(Shortest, LeadingZero)),
        ];
        let read: Vec<_> = refused.iter().filter(|(_, der)| validity(der).is_some()).map(|(case, _)| *case).collect();
        assert!(read.is_empty(), "read as a certificate: {read:?}");
    }
}
