// SPDX-License-Identifier: Apache-2.0

//! Every URL of `urls.json`: each accepted URL read as the parts beside it, its certificate fingerprint among them,
//! and each refused URL refused before any connection, naming the rule it breaks (`conformance.md#urlsjson`).

use std::net::Ipv6Addr;

use mnemic::{Config, Error, SessionParameter};
use mnemic_kit::{Json, int_of, read, str_of};

fn optional(v: &Json) -> Option<&str> {
    v.as_str()
}

#[test]
fn every_accepted_url_reads_as_its_parts() {
    let kit = read("urls.json");
    let accepted = kit["accepted"].as_array().expect("accepted");
    assert_ne!(accepted.len(), 0);
    for v in accepted {
        let name = str_of(&v["name"]);
        let config = Config::parse(str_of(&v["url"])).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(config.scheme(), str_of(&v["scheme"]), "{name}: the scheme");
        assert_eq!(config.user(), optional(&v["user"]), "{name}: the user");
        assert_eq!(config.password(), optional(&v["password"]), "{name}: the password");
        let host = str_of(&v["host"]);
        match (host.parse::<Ipv6Addr>(), config.host().parse::<Ipv6Addr>()) {
            (Ok(want), Ok(got)) => assert_eq!(got, want, "{name}: the host as an address"),
            _ => assert_eq!(config.host(), host, "{name}: the host"),
        }
        assert_eq!(i64::from(config.port()), int_of(&v["port"]), "{name}: the port");
        assert_eq!(config.database(), str_of(&v["database"]), "{name}: the database");
        assert_eq!(Json::Bool(config.is_server_level()), v["serverLevel"], "{name}: server-level");
        // The canonical text, 64 upper-case digits, is the 32 bytes the fingerprint names.
        let fingerprint = config.certificate_fingerprint().map(ToString::to_string);
        assert_eq!(fingerprint.as_deref(), optional(&v["fingerprint"]), "{name}: the fingerprint");
        let given = v.get("sessionParameters").and_then(Json::as_array).into_iter().flatten();
        let parameters: Vec<_> =
            given.map(|p| SessionParameter::new(str_of(&p["name"]), str_of(&p["value"]))).collect();
        assert_eq!(config.session_parameters(), parameters, "{name}: the session parameters");
    }
}

#[test]
fn every_refused_url_is_refused_by_its_rule() {
    let kit = read("urls.json");
    let refused = kit["refused"].as_array().expect("refused");
    assert_ne!(refused.len(), 0);
    for v in refused {
        let name = str_of(&v["name"]);
        match Config::parse(str_of(&v["url"])) {
            Err(Error::Refused(r)) => assert_eq!(r.rule(), Some(str_of(&v["rule"])), "{name}: {}", r.message()),
            other => panic!("{name}: {} was not refused: {other:?}", v["url"]),
        }
    }
}
