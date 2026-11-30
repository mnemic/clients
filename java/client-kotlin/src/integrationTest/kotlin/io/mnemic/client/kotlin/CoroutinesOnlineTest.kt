// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.kotlin

import io.mnemic.client.ChangeNotification
import io.mnemic.client.ChangeType
import io.mnemic.client.ConnectionPool
import io.mnemic.client.Mnemic
import io.mnemic.client.ServerException
import io.mnemic.client.Statement
import io.mnemic.client.TransactionOptions
import io.mnemic.client.testing.Servers
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertTrue
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.take
import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.jupiter.api.AfterAll
import org.junit.jupiter.api.BeforeAll
import org.junit.jupiter.api.Test
import org.junit.jupiter.api.TestInstance

/** The coroutine layer against a live server: statements, flows, the transaction builder, subscriptions and TLS. */
@TestInstance(TestInstance.Lifecycle.PER_CLASS)
class CoroutinesOnlineTest {
    private val database = Servers.unique("kotlin_live")

    private fun url(): String = Servers.withDatabase(Servers.plain(), database)

    @BeforeAll
    fun createTheCollections(): Unit = runBlocking {
        Servers.createDatabase(database)
        connect(url()).use { connection ->
            connection.awaitExecute("BEGIN MIGRATION 0")
            connection.awaitExecute(
                "CREATE COLLECTION [Kotlin].[Counters] WITH SCHEMA ([Id] INT32 PRIMARY KEY, [N] INT32 NOT NULL)"
            )
            connection.awaitExecute(
                "CREATE COLLECTION [Kotlin].[Events] WITH SCHEMA ([Id] INT32 PRIMARY KEY, [Name] STRING NOT NULL)"
            )
            connection.awaitExecute("COMMIT MIGRATION")
        }
    }

    @AfterAll
    fun dropTheDatabase() {
        Servers.dropDatabase(database)
    }

    @Test
    fun `statements and flows run without blocking the caller`(): Unit = runBlocking {
        connect(url()).use { connection ->
            val inserted =
                (1..20)
                    .map { id ->
                        async {
                            connection.awaitExecute(
                                "INSERT INTO [Kotlin].[Events] ([Id]: @id, [Name]: @name)",
                                mapOf("id" to id, "name" to "event $id"),
                            )
                        }
                    }
                    .awaitAll()
            assertTrue(inserted.all { it.affectedCount() == 1L })
            val ids =
                connection.queryFlow("FROM [Kotlin].[Events] ORDER BY [Id] SELECT [Id]").map { it.get("Id") }.toList()
            assertEquals((1..20).toList(), ids)
            assertEquals(3, connection.queryFlow("FROM [Kotlin].[Events] ORDER BY [Id]").take(3).toList().size)
            assertEquals(
                1L,
                connection.awaitExecute("FROM [Kotlin].[Events] WHERE [Id] = 1 SELECT [Id]").rows().size.toLong(),
            )
            assertFailsWith<ServerException> {
                connection.awaitExecute("INSERT INTO [Kotlin].[Events] ([Id]: 1, [Name]: 'again')")
            }
            assertTrue(connection.awaitPing().toNanos() >= 0)
        }
    }

    @Test
    fun `a transaction builder runs its block again after a real conflict at COMMIT`(): Unit = runBlocking {
        connect(url()).use { connection ->
            connect(url()).use { other ->
                connection.awaitExecute("INSERT INTO [Kotlin].[Counters] (([Id]: 1, [N]: 0), ([Id]: 2, [N]: 0))")
                var attempts = 0
                val seen =
                    connection.transaction(
                        TransactionOptions.defaults().isolation(TransactionOptions.Isolation.SERIALIZABLE)
                    ) {
                        attempts++
                        val n =
                            awaitExecute("FROM [Kotlin].[Counters] WHERE [Id] = 1 SELECT [N]").rows()[0].get("N") as Int
                        if (attempts == 1) {
                            // A write to the collection the transaction read fails its COMMIT with Conflict.
                            other.awaitExecute("UPDATE [Kotlin].[Counters] SET ([N]: 7) WHERE [Id] = 2")
                        }
                        awaitExecute(
                            Statement.builder()
                                .text("UPDATE [Kotlin].[Counters] SET ([N]: ")
                                .value(n + 1)
                                .text(") WHERE [Id] = 1")
                                .build()
                        )
                        n
                    }
                assertEquals(0, seen)
                assertEquals(2, attempts)
                assertEquals(
                    1,
                    connection.awaitExecute("FROM [Kotlin].[Counters] WHERE [Id] = 1 SELECT [N]").rows()[0].get("N"),
                )
            }
        }
    }

    @Test
    fun `a pooled subscription's flow receives another connection's writes and a cancelled one unsubscribes`(): Unit =
        runBlocking {
            Mnemic.pool(url()).use { pool: ConnectionPool ->
                connect(url()).use { writer ->
                    // The subscription exists once its SUBSCRIBE is answered, so the writes below reach it.
                    val subscription = pool.awaitSubscribe("SUBSCRIBE TO [Kotlin].[Events]")
                    assertEquals(1, pool.statistics().used(), "the subscription holds its lease")
                    val received = async { subscription.asFlow().take(2).toList() }
                    writer.awaitExecute("INSERT INTO [Kotlin].[Events] ([Id]: 100, [Name]: 'hundred')")
                    writer.awaitExecute("DELETE FROM [Kotlin].[Events] WHERE [Id] = 100")
                    val changes = withTimeout(20_000) { received.await() }.map { it as ChangeNotification }
                    assertEquals(listOf(ChangeType.INSERT, ChangeType.DELETE), changes.map { it.changeType() })
                    assertEquals(listOf<Any>(100, 100), changes.map { it.key() })
                    assertEquals(0, pool.statistics().used(), "the flow gave its lease back")
                    val waiting = launch { pool.subscriptionFlow("SUBSCRIBE TO [Kotlin].[Events]").toList() }
                    withTimeout(20_000) {
                        while (pool.statistics().used() == 0) {
                            delay(5)
                        }
                    }
                    waiting.cancelAndJoin()
                    assertEquals(0, pool.statistics().used(), "a cancelled collector gives its lease back")
                }
            }
        }

    @Test
    fun `a TLS connection trusted by its fingerprint works from a coroutine`(): Unit = runBlocking {
        connect(Servers.tls(), Servers.byFingerprint()).use { server ->
            assertTrue(server.serverVersion().isNotEmpty())
            assertTrue(server.awaitPing().toNanos() >= 0)
        }
    }
}
