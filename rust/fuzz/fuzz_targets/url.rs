// SPDX-License-Identifier: Apache-2.0

//! The URL grammar takes any text: it reads or refuses, never panics, and a URL it reads names a host and a port, and
//! a certificate fingerprint only on `tcps://`, whose canonical text reads back as the same bytes.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|text: &str| {
    if let Ok(config) = mnemic::Config::parse(text) {
        assert!(!config.host().is_empty() && config.port() >= 1);
        if let Some(fingerprint) = config.certificate_fingerprint() {
            assert!(config.is_tls());
            assert_eq!(
                fingerprint.to_string().parse::<mnemic::CertificateFingerprint>().ok().as_ref(),
                Some(fingerprint)
            );
        }
    }
});
