// SPDX-License-Identifier: Apache-2.0

//! Subscriptions against the scripted server, through both APIs (`conventions.md#subscriptions`): notifications in
//! the order they arrived; an end by the application drops what was not read and reports no error; an end by the
//! server or the connection delivers what arrived first and then the failure; a full buffer stops the connection
//! reading; a dropped subscription ends itself on the server; and only a statement whose first word, past white space
//! and comments, is `SUBSCRIBE` in any case makes one, every other refused before it is sent, a statement carrying its
//! own refusal by that.

mod support;

use std::time::Duration;

use mnemic::{Config, Error, Key, Notification, SubscriptionKind};
use support::{NOT_SUBSCRIBES, Peer, SUBSCRIBES, serve};

fn config(url: &str) -> Config {
    Config::parse(url).unwrap().with_connect_timeout(Duration::from_secs(10))
}

fn key(notification: &Notification) -> i32 {
    match notification {
        Notification::Change(change) => match change.key() {
            Key::Int32(k) => *k,
            other => panic!("an INT32 key, not {other:?}"),
        },
        other => panic!("a change, not {other:?}"),
    }
}

/// Subscribes, pushes three changes, and expects the `UNSUBSCRIBE` of the subscription.
fn three_changes(peer: &mut Peer) {
    peer.accept_connect();
    let (id, text) = peer.statement();
    assert_eq!(text, "SUBSCRIBE TO [Shop].[Orders]");
    peer.subscribed(id, "sub_1", 1);
    for k in 1..=3 {
        peer.change("sub_1", k, "Update");
    }
    let (id, text) = peer.statement();
    assert_eq!(text, "UNSUBSCRIBE @subscription");
    peer.mql_ok(id, None);
    peer.change("sub_1", 4, "Update");
    peer.drain();
}

#[tokio::test(flavor = "multi_thread")]
async fn async_notifications_arrive_in_order_and_unsubscribing_ends_quietly() {
    let (url, server) = serve(three_changes);
    let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
    let mut changes = conn.subscribe("SUBSCRIBE TO [Shop].[Orders]").await.unwrap();
    assert_eq!((changes.id(), changes.kind()), ("sub_1", SubscriptionKind::Change));
    let mut keys = Vec::new();
    for _ in 0..3 {
        keys.push(key(&changes.next().await.unwrap().unwrap()));
    }
    assert_eq!(keys, [1, 2, 3]);
    changes.unsubscribe().await.unwrap();
    assert!(changes.next().await.is_none(), "an unsubscribed subscription ends without an error");
    changes.unsubscribe().await.unwrap();
    conn.close().await.unwrap();
    server.join().unwrap();
}

#[test]
fn blocking_notifications_arrive_in_order_and_unsubscribing_ends_quietly() {
    let (url, server) = serve(three_changes);
    let conn = mnemic::blocking::Connection::connect_with(&config(&url)).unwrap();
    let mut changes = conn.subscribe("SUBSCRIBE TO [Shop].[Orders]").unwrap();
    let keys: Vec<i32> = changes.by_ref().take(3).map(|n| key(&n.unwrap())).collect();
    assert_eq!(keys, [1, 2, 3]);
    assert!(matches!(changes.next_within(Duration::from_millis(50)), Some(Ok(None))), "nothing more arrived yet");
    changes.unsubscribe().unwrap();
    assert!(changes.next().is_none());
    conn.close().unwrap();
    server.join().unwrap();
}

/// Pushes a change and then ends the subscription.
fn ended_by_the_server(peer: &mut Peer) {
    peer.accept_connect();
    let (id, _) = peer.statement();
    peer.subscribed(id, "sub_1", 1);
    peer.change("sub_1", 7, "Delete");
    peer.subscription_ended("sub_1");
    peer.drain();
}

#[tokio::test(flavor = "multi_thread")]
async fn async_an_end_by_the_server_delivers_what_came_first_then_its_error() {
    let (url, server) = serve(ended_by_the_server);
    let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
    let mut changes = conn.subscribe("SUBSCRIBE TO [Shop].[Orders]").await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(key(&changes.next().await.unwrap().unwrap()), 7);
    let error = changes.next().await.unwrap().unwrap_err();
    assert_eq!(error.code(), Some("COLLECTION_NOT_FOUND"));
    assert!(changes.next().await.is_none());
    // A subscription the server ended sends nothing when it is ended again.
    changes.unsubscribe().await.unwrap();
    conn.close().await.unwrap();
    server.join().unwrap();
}

#[test]
fn blocking_an_end_by_the_server_delivers_what_came_first_then_its_error() {
    let (url, server) = serve(ended_by_the_server);
    let conn = mnemic::blocking::Connection::connect_with(&config(&url)).unwrap();
    let changes = conn.subscribe("SUBSCRIBE TO [Shop].[Orders]").unwrap();
    let items: Vec<_> = changes.collect();
    assert_eq!(items.len(), 2);
    assert_eq!(key(items[0].as_ref().unwrap()), 7);
    assert_eq!(items[1].as_ref().unwrap_err().code(), Some("COLLECTION_NOT_FOUND"));
    conn.close().unwrap();
    server.join().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_connection_delivers_what_came_first_then_the_failure() {
    let (url, server) = serve(|peer| {
        peer.accept_connect();
        let (id, _) = peer.statement();
        peer.subscribed(id, "sub_1", 1);
        peer.change("sub_1", 1, "Insert");
        peer.change("sub_1", 2, "Insert");
    });
    let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
    let mut changes = conn.subscribe("SUBSCRIBE TO [Shop].[Orders]").await.unwrap();
    server.join().unwrap();
    assert_eq!(key(&changes.next().await.unwrap().unwrap()), 1);
    assert_eq!(key(&changes.next().await.unwrap().unwrap()), 2);
    let failure = changes.next().await.unwrap().unwrap_err();
    assert!(matches!(failure, Error::Connection(_)), "{failure:?}");
    assert!(changes.next().await.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn closing_the_connection_ends_its_subscriptions_quietly() {
    let (url, server) = serve(|peer| {
        peer.accept_connect();
        let (id, _) = peer.statement();
        peer.subscribed(id, "sub_1", 1);
        peer.change("sub_1", 1, "Insert");
        peer.drain();
    });
    let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
    let mut changes = conn.subscribe("SUBSCRIBE TO [Shop].[Orders]").await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    conn.close().await.unwrap();
    assert!(changes.next().await.is_none(), "an end by the application drops what was not read");
    server.join().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_subscription_stops_reading_only_while_nothing_awaits_its_answer() {
    let (url, server) = serve(|peer| {
        peer.accept_connect();
        let (id, _) = peer.statement();
        peer.subscribed(id, "sub_1", 1);
        for k in 1..=3 {
            peer.change("sub_1", k, "Insert");
        }
        let (id, _) = peer.statement();
        peer.mql_ok(id, Some(1));
        for k in 4..=6 {
            peer.change("sub_1", k, "Insert");
        }
    });
    let conn = mnemic::Connection::connect_with(&config(&url).with_subscription_buffer(2)).await.unwrap();
    let mut changes = conn.subscribe("SUBSCRIBE TO [Shop].[Orders]").await.unwrap();
    // Two unread notifications stop the reading, and the answer of a request sent then is read past them.
    let outcome = tokio::time::timeout(Duration::from_secs(30), conn.execute("INSERT INTO [Shop].[Orders] ([Id]: 9)"))
        .await
        .expect("an answer awaited is read past a full subscription")
        .unwrap();
    assert_eq!(outcome.affected_count(), Some(1));
    server.join().unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(conn.is_open(), "with nothing awaited, a full subscription holds the reading, the stream's end included");
    let mut keys = Vec::new();
    for _ in 0..6 {
        keys.push(key(&changes.next().await.unwrap().unwrap()));
    }
    assert_eq!(keys, [1, 2, 3, 4, 5, 6]);
    let failure = changes.next().await.unwrap().unwrap_err();
    assert!(matches!(failure, Error::Connection(_)), "{failure:?}");
    assert!(!conn.is_open());
}

/// Reads each of [`SUBSCRIBES`] as sent, answers it with a subscription and expects the `UNSUBSCRIBE` its drop sends,
/// and then the `FROM` that shows nothing else was sent.
fn only_subscribes_arrive(peer: &mut Peer) {
    peer.accept_connect();
    for (i, subscribe) in SUBSCRIBES.iter().enumerate() {
        let (id, text) = peer.statement();
        assert_eq!(text, *subscribe);
        peer.subscribed(id, &format!("sub_{i}"), 1);
        let (id, text) = peer.statement();
        assert_eq!(text, "UNSUBSCRIBE @subscription");
        peer.mql_ok(id, None);
    }
    let (id, text) = peer.statement();
    assert_eq!(text, "FROM [Shop].[Orders]");
    peer.rows(id, &[]);
    peer.drain();
}

/// A statement that places a value inside a string literal, which `subscribe` refuses for that, not for its text.
fn a_value_in_a_string() -> mnemic::Statement {
    mnemic::Statement::builder().text("SUBSCRIBE TO [Shop].[Orders] WHERE [Item] = '").value(&1).text("'").finish()
}

fn assert_refused(refused: &Error, text: &str) {
    assert!(matches!(refused, Error::Refused(_)), "{text:?}: {refused:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn async_a_dropped_subscription_unsubscribes_and_only_subscribe_makes_one() {
    let (url, server) = serve(only_subscribes_arrive);
    let conn = mnemic::Connection::connect_with(&config(&url)).await.unwrap();
    for text in NOT_SUBSCRIBES {
        assert_refused(&conn.subscribe(text).await.unwrap_err(), text);
    }
    let placed = conn.subscribe(a_value_in_a_string()).await.unwrap_err();
    assert!(placed.to_string().contains("inside a string literal"), "{placed}");
    for text in SUBSCRIBES {
        drop(conn.subscribe(text).await.unwrap());
    }
    assert_eq!(conn.execute("FROM [Shop].[Orders]").await.unwrap().rows().len(), 0);
    conn.close().await.unwrap();
    server.join().unwrap();
}

#[test]
fn blocking_a_dropped_subscription_unsubscribes_and_only_subscribe_makes_one() {
    let (url, server) = serve(only_subscribes_arrive);
    let conn = mnemic::blocking::Connection::connect_with(&config(&url)).unwrap();
    for text in NOT_SUBSCRIBES {
        assert_refused(&conn.subscribe(text).unwrap_err(), text);
    }
    let placed = conn.subscribe(a_value_in_a_string()).unwrap_err();
    assert!(placed.to_string().contains("inside a string literal"), "{placed}");
    for text in SUBSCRIBES {
        drop(conn.subscribe(text).unwrap());
    }
    assert_eq!(conn.execute("FROM [Shop].[Orders]").unwrap().rows().len(), 0);
    conn.close().unwrap();
    server.join().unwrap();
}
