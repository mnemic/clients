// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTimeoutPreemptively;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.internal.protocol.Frames;
import io.mnemic.client.testing.FakeEngine;
import io.mnemic.client.testing.FakeServer;
import java.time.Duration;
import java.util.ArrayList;
import java.util.Iterator;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.function.Function;
import org.junit.jupiter.api.Test;

/** Subscriptions over the routed pushes, against the scripted engine, with the conventions page's end rules. */
class SubscriptionTest {
    private static final Duration LIMIT = Duration.ofSeconds(20);

    private static int key(Notification notification) {
        return (Integer) ((ChangeNotification) notification).key();
    }

    @Test
    void theFirstPushRightBehindTheAnswerIsDeliveredInOrder() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine());
                Connection connection = Mnemic.connect(server.url("shop"));
                Subscription subscription = connection.subscribe("SUBSCRIBE TO [Shop].[Orders] PUSH 3")) {
            assertEquals(SubscriptionKind.CHANGE, subscription.kind());
            List<Integer> keys = new ArrayList<>();
            Iterator<Notification> notifications = subscription.iterator();
            for (int index = 0; index < 3; index++) {
                keys.add(key(notifications.next()));
            }
            assertEquals(List.of(1, 2, 3), keys);
            ChangeNotification first = (ChangeNotification) connection
                    .subscribe("SUBSCRIBE TO [S].[T] PUSH 1")
                    .poll(LIMIT)
                    .orElseThrow();
            assertEquals(ChangeType.INSERT, first.changeType());
            assertEquals("[Shop].[Orders]", first.collection());
            assertEquals(MqlType.INT32, first.keyType());
            assertEquals(java.time.OffsetDateTime.parse("2024-06-15T08:30:00Z"), first.committedAt());
            assertFalse(first.isDependency());
        }
    }

    @Test
    void closingUnsubscribesAndDropsWhatWasNotRead() throws Exception {
        FakeEngine engine = new FakeEngine();
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            Subscription subscription = connection.subscribe("SUBSCRIBE TO [Shop].[Orders] PUSH 5");
            assertEquals(1, key(subscription.poll(LIMIT).orElseThrow()));
            subscription.close();
            assertTrue(engine.statements.contains("UNSUBSCRIBE @id"));
            assertFalse(subscription.isOpen());
            assertTrue(subscription.poll(Duration.ZERO).isEmpty(), "unread notifications are dropped");
            subscription.close();
            assertTrue(connection.sessionState().isEmpty());
        }
    }

    @Test
    void theServersEndIsReadAfterTheNotificationsBeforeIt() throws Exception {
        FakeEngine engine = new FakeEngine();
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(server.url("shop"))) {
            Subscription subscription = connection.subscribe("SUBSCRIBE TO [Shop].[Orders] PUSH 2");
            connection.execute("END " + subscription.id());
            List<Integer> keys = new ArrayList<>();
            ServerException ended = assertThrows(ServerException.class, () -> {
                for (Notification notification : subscription) {
                    keys.add(key(notification));
                }
            });
            assertEquals(List.of(1, 2), keys);
            assertEquals("COLLECTION_NOT_FOUND", ended.code());
            assertFalse(subscription.isOpen());
            subscription.close();
            assertFalse(engine.statements.contains("UNSUBSCRIBE @id"), "an ended subscription is not unsubscribed");
        }
    }

    @Test
    void aFailureOfTheConnectionIsReadAfterTheNotificationsBeforeIt() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine());
                Connection connection = Mnemic.connect(server.url("shop"))) {
            Subscription subscription = connection.subscribe("SUBSCRIBE TO [Shop].[Orders] PUSH 2");
            assertThrows(ConnectionException.class, () -> connection.execute("DROP"));
            assertEquals(1, key(subscription.poll(LIMIT).orElseThrow()));
            assertEquals(2, key(subscription.poll(LIMIT).orElseThrow()));
            assertThrows(ConnectionException.class, () -> subscription.poll(LIMIT));
        }
    }

    @Test
    void theSessionsEndIsReadAfterTheNotificationsBeforeIt() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine());
                Connection connection = Mnemic.connect(server.url("shop"))) {
            Subscription subscription = connection.subscribe("SUBSCRIBE TO [Shop].[Orders] PUSH 2");
            assertThrows(SessionTerminatedException.class, () -> connection.execute("TERMINATE"));
            assertEquals(1, key(subscription.poll(LIMIT).orElseThrow()));
            assertEquals(2, key(subscription.poll(LIMIT).orElseThrow()));
            SessionTerminatedException ended =
                    assertThrows(SessionTerminatedException.class, () -> subscription.poll(LIMIT));
            assertEquals("SESSION_TERMINATED", ended.code());
            assertFalse(subscription.isOpen());
        }
    }

    @Test
    void closingTheConnectionEndsTheSubscriptionQuietly() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine())) {
            Connection connection = Mnemic.connect(server.url("shop"));
            Subscription subscription = connection.subscribe("SUBSCRIBE TO [Shop].[Orders] PUSH 3");
            connection.close();
            assertTimeoutPreemptively(
                    LIMIT, () -> assertFalse(subscription.iterator().hasNext()));
            assertTrue(subscription.poll(Duration.ZERO).isEmpty(), "unread notifications are dropped");
            assertFalse(subscription.isOpen());
        }
    }

    @Test
    void aResetEndsTheSubscriptionQuietly() throws Exception {
        try (FakeServer server = new FakeServer(new FakeEngine());
                Connection connection = Mnemic.connect(server.url("shop"))) {
            Subscription subscription = connection.subscribe("SUBSCRIBE TO [Shop].[Orders] PUSH 3");
            connection.reset();
            assertTimeoutPreemptively(
                    LIMIT, () -> assertFalse(subscription.iterator().hasNext()));
            assertFalse(subscription.isOpen());
        }
    }

    @Test
    void aFullSubscriptionStopsTheConnectionReadingUntilItIsRead() throws Exception {
        FakeEngine engine = new FakeEngine();
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(
                        server.url("shop"),
                        ConnectionOptions.builder().notificationBuffer(5).build())) {
            Subscription subscription = connection.subscribe("SUBSCRIBE TO [Shop].[Orders]");
            engine.push(server.sessions().get(0), subscription.id(), 1, 50);
            Thread.sleep(200);
            WireConnection wire = (WireConnection) connection;
            assertFalse(wire.healthy(Duration.ofMillis(300)), "the connection reads nothing while the buffer is full");
            int read = 0;
            while (read < 50) {
                assertEquals(read + 1, key(subscription.poll(LIMIT).orElseThrow()));
                read++;
            }
            assertTrue(wire.healthy(Duration.ofSeconds(5)));
        }
    }

    @Test
    void aRequestAwaitingItsAnswerKeepsTheConnectionReadingPastTheBound() throws Exception {
        FakeEngine engine = new FakeEngine();
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(
                        server.url("shop"),
                        ConnectionOptions.builder().notificationBuffer(5).build())) {
            Subscription subscription = connection.subscribe("SUBSCRIBE TO [Shop].[Orders]");
            engine.push(server.sessions().get(0), subscription.id(), 1, 50);
            Thread.sleep(200);
            Outcome inserted =
                    assertTimeoutPreemptively(LIMIT, () -> connection.execute("INSERT INTO [S].[T] ([Id]: 1)"));
            assertEquals(1, inserted.affectedCount());
            for (int read = 1; read <= 50; read++) {
                assertEquals(read, key(subscription.poll(LIMIT).orElseThrow()));
            }
        }
    }

    @Test
    void aPoolsSubscriptionHoldsItsLeaseUntilItEnds() throws Exception {
        FakeEngine engine = new FakeEngine();
        try (FakeServer server = new FakeServer(engine);
                ConnectionPool pool = Mnemic.pool(server.url("shop"))) {
            Subscription subscription = pool.subscribe("SUBSCRIBE TO [Shop].[Orders] PUSH 1");
            assertEquals(1, pool.statistics().used());
            assertEquals(1, key(subscription.poll(LIMIT).orElseThrow()));
            subscription.close();
            assertEquals(new PoolStatistics(1, 0, 0, 16), pool.statistics());
            assertTrue(
                    server.readSoFar(Frames.RESET_SESSION).isEmpty() || engine.statements.contains("UNSUBSCRIBE @id"));
        }
    }

    /** Text whose leading word, as MQL reads it, is not {@code SUBSCRIBE}. */
    private static final List<String> NO_SUBSCRIBE = List.of(
            "FROM [Shop].[Orders]",
            "-- SUBSCRIBE TO [Shop].[Orders]",
            "/* SUBSCRIBE */ FROM [Shop].[Orders]",
            "/* a /* nested */ SUBSCRIBE TO [Shop].[Orders]",
            "-- a note\rFROM [Shop].[Orders]",
            "SUBSCRIBED TO [Shop].[Orders]",
            "SUBSCRIBE1 TO [Shop].[Orders]",
            "SUBSCRIBE_ TO [Shop].[Orders]",
            "UNSUBSCRIBE sub_1",
            "[SUBSCRIBE] TO [Shop].[Orders]",
            "\u00a0SUBSCRIBE TO [Shop].[Orders]",
            "\u3000SUBSCRIBE TO [Shop].[Orders]",
            "");

    /** {@code SUBSCRIBE} in any case, past the white space and comments MQL skips, a CR, an LF or both ending one. */
    private static final List<String> SUBSCRIBES = List.of(
            "subscribe to [Shop].[Orders]",
            "Subscribe TO [Shop].[Orders]",
            "-- a note\rSUBSCRIBE TO [Shop].[Orders]",
            "-- a note\r\nsubscribe TO [Shop].[Orders]",
            "-- a note\n  subscribe to [Shop].[Orders]",
            " /* a /* nested */ note */\tSUBSCRIBE TO [Shop].[Orders]",
            "\u000b\fsUbScRiBe TO [Shop].[Orders]");

    @Test
    void aSubscribeInAnyCaseIsTakenAndOtherTextRefusedBeforeItIsSentOnAConnectionALeaseAndAPool() throws Exception {
        FakeEngine engine = new FakeEngine();
        try (FakeServer server = new FakeServer(engine);
                Connection connection = Mnemic.connect(server.url("shop"));
                ConnectionPool pool = Mnemic.pool(server.url("shop"));
                Connection lease = pool.acquire()) {
            Map<String, Function<String, Subscription>> subscribers = new LinkedHashMap<>();
            subscribers.put("a connection", connection::subscribe);
            subscribers.put("a lease", lease::subscribe);
            subscribers.put("a pool", pool::subscribe);
            for (Map.Entry<String, Function<String, Subscription>> subscriber : subscribers.entrySet()) {
                for (String text : NO_SUBSCRIBE) {
                    IllegalArgumentException refused = assertThrows(
                            IllegalArgumentException.class,
                            () -> subscriber.getValue().apply(text),
                            subscriber.getKey() + " took '" + text + "'");
                    assertTrue(refused.getMessage().startsWith("A subscription runs a SUBSCRIBE statement"));
                }
                assertEquals(List.of(), engine.statements, subscriber.getKey() + " sent what it refused");
                for (String text : SUBSCRIBES) {
                    try (Subscription subscription = subscriber.getValue().apply(text)) {
                        assertTrue(subscription.isOpen(), subscriber.getKey() + " on '" + text + "'");
                    }
                }
                engine.statements.clear();
            }
        }
    }

    @Test
    void aPoolRefusesTextThatIsNoSubscribeBeforeItLeasesAConnection() throws Exception {
        FakeEngine engine = new FakeEngine();
        try (FakeServer server = new FakeServer(engine);
                ConnectionPool pool = Mnemic.pool(
                        server.url("shop"),
                        PoolOptions.builder()
                                .maxSize(1)
                                .acquireTimeout(Duration.ofMinutes(1))
                                .build());
                Connection held = pool.acquire()) {
            assertTimeoutPreemptively(LIMIT, () -> {
                for (String text : NO_SUBSCRIBE) {
                    assertThrows(IllegalArgumentException.class, () -> pool.subscribe(text), text);
                }
            });
            assertEquals(new PoolStatistics(0, 1, 0, 1), pool.statistics());
            assertTrue(held.isOpen());
            assertEquals(List.of(), engine.statements);
        }
    }
}
