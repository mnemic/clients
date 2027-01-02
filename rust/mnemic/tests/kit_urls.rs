// SPDX-License-Identifier: Apache-2.0

//! Every URL of `urls.json`: each accepted URL read as the parts beside it, its certificate fingerprint among them,
//! and each refused URL refused before any connection, naming the rule it breaks (`conformance.md#urlsjson`).

use std::net::Ipv6Addr;
use std::time::Duration;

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
        let several: Vec<_> = config.certificate_fingerprints().iter().map(ToString::to_string).collect();
        match v.get("fingerprints").and_then(Json::as_array) {
            Some(want) => assert_eq!(several, want.iter().map(str_of).collect::<Vec<_>>(), "{name}: the fingerprints"),
            None => assert_eq!(several.first(), fingerprint.as_ref(), "{name}: the fingerprints"),
        }
        let addresses: Vec<_> = config.addresses().iter().map(|a| (a.host(), i64::from(a.port()))).collect();
        let want = v.get("addresses").and_then(Json::as_array);
        let want = want.map_or_else(
            || vec![(config.host(), int_of(&v["port"]))],
            |list| list.iter().map(|a| (str_of(&a["host"]), int_of(&a["port"]))).collect(),
        );
        assert_eq!(addresses, want, "{name}: the addresses");
        let reads = v.get("reads").map_or("writable", str_of);
        assert_eq!(config.reads().as_str(), reads, "{name}: the reads");
        let staleness = v.get("stalenessMs").map(|ms| Duration::from_millis(int_of(ms).try_into().unwrap()));
        assert_eq!(config.staleness(), staleness, "{name}: the staleness");
        assert_eq!(config.is_direct(), v.get("direct") == Some(&Json::Bool(true)), "{name}: direct");
        assert_eq!(config.group().map(|g| g.to_string()).as_deref(), v.get("group").map(str_of), "{name}: the group");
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
