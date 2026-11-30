// SPDX-License-Identifier: Apache-2.0

//! Every certificate of `fingerprints.json`: its fingerprint taken from the DER of its PEM, as the client takes the
//! fingerprint of the certificate a server presents, the SHA-256 of the `subjectPublicKeyInfo` bytes the certificate
//! holds, never of a key re-encoded (`conformance.md#fingerprintsjson`); and DER that is no certificate, which has none.

use mnemic::tls::{CertificateDer, PemObject};
use mnemic::{CertificateFingerprint, Error};
use mnemic_kit::{read, str_of};

/// Each certificate of the kit, by its name, as DER, with its fingerprint's text and its note.
fn certificates() -> Vec<(String, CertificateDer<'static>, String, String)> {
    let kit = read("fingerprints.json");
    let certificates = kit["certificates"].as_array().expect("certificates");
    assert_ne!(certificates.len(), 0);
    certificates
        .iter()
        .map(|c| {
            let name = str_of(&c["name"]).to_owned();
            let der = CertificateDer::from_pem_slice(str_of(&c["pem"]).as_bytes())
                .unwrap_or_else(|e| panic!("{name}: the PEM: {e}"));
            (name, der, str_of(&c["fingerprint"]).to_owned(), str_of(&c["note"]).to_owned())
        })
        .collect()
}

#[test]
fn every_certificate_has_the_kits_fingerprint() {
    for (name, der, fingerprint, note) in certificates() {
        let computed = CertificateFingerprint::of_certificate(&der).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(computed.to_string(), fingerprint, "{name}: {note}");
        assert_eq!(computed, fingerprint.parse().unwrap(), "{name}: the fingerprint's text names its bytes");
    }
}

#[test]
fn a_renewal_over_the_same_key_keeps_the_fingerprint() {
    let certificates = certificates();
    let of = |name: &str| {
        let (_, der, _, _) = certificates.iter().find(|(n, ..)| n == name).unwrap_or_else(|| panic!("{name}"));
        (der.clone(), CertificateFingerprint::of_certificate(der).unwrap())
    };
    let (first, first_fingerprint) = of("renewed-first");
    let (second, second_fingerprint) = of("renewed-second");
    assert_ne!(first, second, "two certificates");
    assert_eq!(first_fingerprint, second_fingerprint, "one key");
    // A key written without its AlgorithmIdentifier's NULL is other bytes, so another fingerprint.
    assert_ne!(of("rsa-2048").1, of("rsa-2048-without-null").1);
}

#[test]
fn der_that_is_no_certificate_has_no_fingerprint() {
    let (name, der, _, _) = certificates().into_iter().next().unwrap();
    let whole = der.as_ref();
    let mut trailing = whole.to_vec();
    trailing.push(0);
    // The certificate's length written in a longer form than DER's shortest, with a leading zero byte.
    assert_eq!(whole[1], 0x82, "{name} is longer than 255 bytes");
    let mut long_length = vec![0x30, 0x83, 0x00];
    long_length.extend_from_slice(&whole[2..]);
    let mut fingerprinted = Vec::new();
    for (case, bytes) in [
        ("no bytes", Vec::new()),
        ("no DER", vec![0u8, 1, 2, 3, 4, 5, 6, 7, 8, 9]),
        ("a truncated certificate", whole[..whole.len() / 2].to_vec()),
        ("a certificate with a byte after it", trailing),
        ("a certificate whose length is not in its shortest form", long_length),
        ("an empty sequence", vec![0x30, 0x00]),
        ("a sequence holding an empty sequence", vec![0x30, 0x02, 0x30, 0x00]),
    ] {
        match CertificateFingerprint::of_certificate(&CertificateDer::from(bytes)) {
            Err(Error::Refused(refusal)) => {
                assert!(refusal.message().contains("subjectPublicKeyInfo"), "{case}: {}", refusal.message());
            }
            other => fingerprinted.push(format!("{case}: {other:?}")),
        }
    }
    assert!(fingerprinted.is_empty(), "DER made from {name} that is no certificate: {fingerprinted:#?}");
}
