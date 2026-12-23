// SPDX-License-Identifier: Apache-2.0

//! What a connection asks its server for and gives it, against the scripted server: session parameters from the URL and
//! the configuration, the features whose answers it reads, and what it makes of those answers. The session decides each,
//! which both APIs share; what an API adds of its own is tested through both.

mod support;

use std::time::Duration;

use mnemic::blocking::{Connection, Pool};
use mnemic::protocol::{Connect, Features, connect_body};
use mnemic::{Config, Error, PoolConfig, SessionParameter};
use support::{CONNECT_WITH_SESSION_PARAMETERS, serve};

fn config(url: &str) -> Config {
    Config::parse(url).unwrap().with_connect_timeout(Duration::from_secs(10))
}

// Session parameters at connect

#[test]
fn session_parameters_of_the_url_and_the_configuration_go_together_in_the_order_of_their_names() {
    let (url, server) = serve(|peer| {
        let expected = Connect {
            parameters: vec![
                SessionParameter::new("a", "1"),
                SessionParameter::optional("kit.p", "x"),
                SessionParameter::new("Slow_Query_Threshold", "250ms"),
            ],
            features: Features::NONE,
            ..Connect::new("shop", "sa", "pw")
        };
        let (opcode, body) = peer.read().unwrap();
        assert_eq!((opcode, body), (CONNECT_WITH_SESSION_PARAMETERS, connect_body(1, &expected).unwrap()));
        peer.connect_ok(1);
        peer.drain();
    });
    // The configuration replaces the URL's value of a name, as it replaces the URL's database.
    let config = config(&format!("{url}?set.slow_query_threshold=1s&set.a=1"))
        .with_optional_session_parameter("kit.p", "x")
        .with_session_parameter("Slow_Query_Threshold", "250ms");
    Connection::connect_with(&config).unwrap().close().unwrap();
    server.join().unwrap();
}

#[test]
fn session_parameters_no_server_takes_are_refused_before_a_socket_opens() {
    // Nothing listens on the port, so an attempt to connect would fail with the connection's failure.
    let config = config("tcp://app:secret@127.0.0.1:1/shop");
    let long = ["b", "c", "d", "e"]
        .into_iter()
        .fold(config.clone(), |c, name| c.with_session_parameter(name, "v".repeat(4096)));
    let many = (0..65).fold(config.clone(), |c, i| c.with_session_parameter(format!("p{i}"), "x"));
    for refused in [config.with_session_parameter("a-b", "x"), long, many] {
        let failure = Connection::connect_with(&refused).unwrap_err();
        assert!(matches!(failure, Error::Refused(_)), "{failure}");
        let failure = Pool::with_config(PoolConfig::new(refused)).unwrap_err();
        assert!(matches!(failure, Error::Refused(_)), "{failure}");
    }
}
