// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.testing.Servers;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import org.junit.jupiter.api.AfterAll;
import org.junit.jupiter.api.BeforeAll;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.TestInstance;

/**
 * Subscriptions against a live server: another connection's writes arrive in order, closing unsubscribes, and a
 * committed drop ends the subscription with the server's error after the notifications before it.
 */
@TestInstance(TestInstance.Lifecycle.PER_CLASS)
class SubscriptionsOnlineTest {
    private static final Duration LIMIT = Duration.ofSeconds(20);

    private final String database = Servers.unique("java_sub");

    @BeforeAll
    void createTheCollections() {
        Servers.createDatabase(database);
        try (Connection connection = Servers.database(database)) {
            connection.execute("BEGIN MIGRATION 0");
            connection.execute("CREATE COLLECTION [Java].[Orders] WITH SCHEMA ([Id] INT32 PRIMARY KEY, [Total] INT32)");
            connection.execute("CREATE COLLECTION [Java].[Dropped] WITH SCHEMA ([Id] INT32 PRIMARY KEY)");
            connection.execute("COMMIT MIGRATION");
        }
    }

    @AfterAll
    void dropTheDatabase() {
        Servers.dropDatabase(database);
    }

    private String url() {
        return Servers.withDatabase(Servers.plain(), database);
    }

    @Test
    void anotherConnectionsWritesArriveInOrderAndClosingUnsubscribes() {
        try (ConnectionPool pool = Mnemic.pool(url());
                Connection writer = Mnemic.connect(url())) {
            Subscription subscription = pool.subscribe("SUBSCRIBE TO [Java].[Orders]");
            assertEquals(SubscriptionKind.CHANGE, subscription.kind());
            assertEquals(1, pool.statistics().used(), "the subscription holds its lease");
            writer.execute("INSERT INTO [Java].[Orders] ([Id]: 7, [Total]: 70)");
            writer.execute("UPDATE [Java].[Orders] SET ([Total]: 71) WHERE [Id] = 7");
            writer.execute("DELETE FROM [Java].[Orders] WHERE [Id] = 7");
            List<ChangeType> changes = new ArrayList<>();
            for (int index = 0; index < 3; index++) {
                ChangeNotification change =
                        (ChangeNotification) subscription.poll(LIMIT).orElseThrow();
                assertEquals(subscription.id(), change.subscriptionId());
                assertEquals(7, change.key());
                assertEquals(MqlType.INT32, change.keyType());
                assertTrue(change.collection().contains("Orders"), change.collection());
                changes.add(change.changeType());
            }
            assertEquals(List.of(ChangeType.INSERT, ChangeType.UPDATE, ChangeType.DELETE), changes);
            subscription.close();
            assertFalse(subscription.isOpen());
            assertEquals(new PoolStatistics(1, 0, 0, 16), pool.statistics(), "the lease came back, reset");
            writer.execute("INSERT INTO [Java].[Orders] ([Id]: 8, [Total]: 80)");
            assertTrue(subscription.poll(Duration.ofMillis(200)).isEmpty(), "nothing arrives after the close");
        }
    }

    @Test
    void aCommittedDropEndsTheSubscriptionAfterTheChangesBeforeIt() {
        try (Connection connection = Mnemic.connect(url());
                Connection writer = Mnemic.connect(url())) {
            Subscription subscription = connection.subscribe("SUBSCRIBE TO [Java].[Dropped]");
            writer.execute("INSERT INTO [Java].[Dropped] ([Id]: 1)");
            writer.execute("BEGIN MIGRATION " + writer.schemaLevel());
            writer.execute("DROP COLLECTION [Java].[Dropped]");
            writer.execute("COMMIT MIGRATION");
            List<Object> keys = new ArrayList<>();
            ServerException ended = assertThrows(ServerException.class, () -> {
                for (Notification notification : subscription) {
                    keys.add(((ChangeNotification) notification).key());
                }
            });
            assertEquals(List.of(1), keys);
            assertEquals("COLLECTION_NOT_FOUND", ended.code());
            assertFalse(subscription.isOpen());
            subscription.close();
            assertTrue(connection.isOpen());
        }
    }
}
