// SPDX-License-Identifier: Apache-2.0

//! What a configuration says of several servers that hold the same data: the URL and the options, which must agree where
//! both speak, what no client can do, refused before a socket opens, and a password that shows nowhere.

use std::time::Duration;

use mnemic::{CertificateFingerprint, Config, Error, PoolConfig, Reads, ServerAddress, Uuid};

const GROUP: &str = "00000000-0000-4000-8000-000000000001";

fn parse(url: &str) -> Config {
    Config::parse(url).unwrap()
}

/// Makes a pool, which opens nothing before its first call.
fn pool(config: Config) -> Result<mnemic::Pool, Error> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let _inside = runtime.enter();
    mnemic::Pool::with_config(PoolConfig::new(config))
}

/// The refusal a pool gives before it opens anything.
fn refusal(config: Config) -> String {
    match pool(config) {
        Err(Error::Refused(refused)) => refused.message().to_owned(),
        other => panic!("not refused: {other:?}"),
    }
}

#[test]
fn an_option_speaks_where_the_url_says_nothing() {
    let group: Uuid = GROUP.parse().unwrap();
    let config = parse("tcp://app:secret@a/shop")
        .with_addresses([("a", 5150), ("b", 5151)])
        .with_reads(Reads::PreferReadOnly)
        .with_staleness(Duration::from_secs(5))
        .with_group(group);
    assert_eq!(config.addresses(), [ServerAddress::new("a", 5150), ServerAddress::new("b", 5151)]);
    assert_eq!((config.host(), config.port()), ("a", 5150));
    assert_eq!((config.reads(), config.staleness()), (Reads::PreferReadOnly, Some(Duration::from_secs(5))));
    assert_eq!((config.is_direct(), config.group()), (false, Some(group)));
    let plain = parse("tcp://app:secret@a/shop");
    assert_eq!((plain.reads(), plain.staleness(), plain.group()), (Reads::Writable, None, None));
}

#[test]
fn a_url_and_an_option_that_differ_are_refused() {
    let other: Uuid = "00000000-0000-4000-8000-000000000002".parse().unwrap();
    let url = format!("tcp://app:secret@a,b/shop?reads=nearest&staleness=5s&direct=false&group={GROUP}");
    for config in [
        parse(&url).with_reads(Reads::ReadOnly),
        parse(&url).with_staleness(Duration::from_secs(4)),
        parse(&url).with_direct(true),
        parse(&url).with_group(other),
    ] {
        assert!(refusal(config).contains("different values"));
    }
    assert!(refusal(parse(&url).with_addresses([("a", 5150), ("c", 5150)])).contains("different addresses"));
    assert!(refusal(parse("tcp://a/shop").with_addresses([("c", 5150)])).contains("different addresses"));
    // The same in both, in another order and another case, is no disagreement.
    let same = parse(&url).with_reads(Reads::Nearest).with_addresses([("B", 5150), ("A", 5150)]);
    assert!(pool(same).is_ok());
}

#[test]
fn what_no_client_can_do_is_refused() {
    let one = || parse("tcp://app:secret@a/shop");
    assert!(refusal(one().with_addresses([("a", 5150), ("A", 5150)])).contains("twice"));
    assert!(refusal(one().with_addresses((0..65).map(|i| ("a", 5150 + i)))).contains("at most 64"));
    assert!(refusal(one().with_addresses([("a", 5150), ("[::1]", 5150)])).contains("no host"));
    assert!(refusal(one().with_addresses([("a", 5150), ("b", 0)])).contains("port"));
    assert!(refusal(one().with_addresses([("a", 0)])).contains("port"));
    assert!(refusal(one().with_addresses([("", 5150)])).contains("host"));
    assert!(refusal(one().with_addresses([("a", 5150), ("b", 5150)]).with_direct(true)).contains("several"));
    assert!(refusal(one().with_staleness(Duration::ZERO)).contains("staleness"));
    assert!(refusal(one().with_staleness(Duration::from_secs(3601))).contains("staleness"));
    assert!(refusal(one().with_group(Uuid::NIL)).contains("all-zero"));
    assert!(refusal(one().with_select_timeout(Duration::ZERO)).contains("time to choose"));
    let two = [CertificateFingerprint::from_bytes([1; 32]), CertificateFingerprint::from_bytes([2; 32])];
    assert!(refusal(parse("tcps://a/shop").with_certificate_fingerprints(two)).contains("one address"));
}

/// A `/` or a `?` in a password that was not percent-encoded puts the rest of the password where the host, the port or
/// the query is read, so no refusal of a URL quotes any of it.
#[test]
fn no_refusal_of_a_url_quotes_a_part_of_it() {
    for url in [
        "tcp://app:hunter2/x@h/db",
        "tcp://app:hunter2?x@h/db",
        "tcp://app:12?set.hunter2 =x@h/db",
        "tcp://app:12?hunter2=x@h/db",
        "tcp://[hunter2/x@h/db",
        "tcp://[hunter2]/db",
        "tcp://hun[ter2/db",
    ] {
        let refused = Config::parse(url).unwrap_err();
        assert!(!format!("{refused} {refused:?}").contains("ter2"), "{url}: {refused}");
    }
}

#[test]
fn a_password_shows_in_no_configuration_and_no_pool() {
    let url =
        "tcps://app:hunter2@a.test/shop?fingerprint=5C8FF8EBC0FDA8176E71306CCD79810780031F5D787BCEA74C5B4549AB9BC3B6";
    let config = parse(url).with_credentials("app", "hunter2");
    assert!(!format!("{config:?} {config:#?}").contains("hunter2"));
    let pool = PoolConfig::new(config);
    assert!(!format!("{pool:?} {pool:#?} {}", pool.name()).contains("hunter2"));
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let _inside = runtime.enter();
    let pool = mnemic::Pool::with_config(pool).unwrap();
    assert!(!format!("{pool:?} {pool:#?} {:?}", pool.config()).contains("hunter2"));
}
