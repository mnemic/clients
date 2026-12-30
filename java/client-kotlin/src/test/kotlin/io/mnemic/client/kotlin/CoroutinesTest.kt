// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.kotlin

import io.mnemic.client.CancelledException
import io.mnemic.client.ChangeNotification
import io.mnemic.client.Connection
import io.mnemic.client.ConnectionOptions
import io.mnemic.client.ConnectionPool
import io.mnemic.client.Mnemic
import io.mnemic.client.Outcome
import io.mnemic.client.PoolOptions
import io.mnemic.client.PoolStatistics
import io.mnemic.client.PoolTransactionOutcome
import io.mnemic.client.Reads
import io.mnemic.client.RequestOptions
import io.mnemic.client.ServerException
import io.mnemic.client.Statement
import io.mnemic.client.TransactionOutcomeUnknownException
import io.mnemic.client.internal.protocol.Frames
import io.mnemic.client.testing.FakeEngine
import io.mnemic.client.testing.FakeServer
import io.mnemic.client.testing.Json
import io.mnemic.client.testing.Kit
import io.mnemic.client.testing.ScriptedServer
import java.io.IOException
import java.time.Duration
import java.util.UUID
import java.util.concurrent.Executors
import java.util.stream.Stream
import kotlin.test.assertContains
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNotNull
import kotlin.test.assertTrue
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineName
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.asCoroutineDispatcher
import kotlinx.coroutines.async
import kotlinx.coroutines.cancel
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.catch
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.take
import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.junit.jupiter.api.Test

/** The coroutine layer against the scripted engine: suspension, flows, the transaction builder and cancellation. */
class CoroutinesTest {
    private fun key(notification: Any): Int = (notification as ChangeNotification).key() as Int

    private suspend fun waitFor(condition: () -> Boolean) {
        withTimeout(20_000) {
            while (!condition()) {
                delay(5)
            }
        }
    }

    @Test
    fun `a call waits on a virtual thread, never on the dispatcher's one thread`(): Unit = runBlocking {
        FakeServer(FakeEngine()).use { server ->
            val single = Executors.newSingleThreadExecutor().asCoroutineDispatcher()
            single.use {
                val hanging = connect(server.url("shop"))
                val other = connect(server.url("shop"))
                withContext(single) {
                    val stuck = launch { hanging.awaitExecute("HANG") }
                    waitFor { server.readSoFar(Frames.EXECUTE_MQL).isNotEmpty() }
                    assertEquals(1L, other.awaitExecute("INSERT INTO [S].[T] ([Id]: 1)").affectedCount())
                    stuck.cancelAndJoin()
                }
                hanging.close()
                other.close()
            }
        }
    }

    @Test
    fun `cancelling the coroutine cancels its request, which the server answers`(): Unit = runBlocking {
        val engine = FakeEngine()
        FakeServer(engine).use { server ->
            connect(server.url("shop")).use { connection ->
                var thrown: Throwable? = null
                val job = launch {
                    try {
                        connection.awaitExecute("HANG")
                    } catch (failure: Throwable) {
                        thrown = failure
                        throw failure
                    }
                }
                waitFor { engine.statements.contains("HANG") }
                job.cancelAndJoin()
                server.next(Frames.CANCEL_REQUEST)
                val cancelled = assertIs<CancellationException>(thrown)
                assertTrue(cancelled.suppressed.any { it is CancelledException }, "the client's cancellation is kept")
                assertEquals(1L, connection.awaitExecute("INSERT INTO [S].[T] ([Id]: 1)").affectedCount())
            }
        }
    }

    @Test
    fun `a write that completed before the cancellation reached it returns its outcome`(): Unit = runBlocking {
        val engine = FakeEngine()
        FakeServer(engine).use { server ->
            connect(server.url("shop")).use { connection ->
                var outcome: Outcome? = null
                var reachedNextSuspension = false
                val job = launch {
                    outcome = connection.awaitExecute("LATE 300")
                    reachedNextSuspension = true
                    delay(1)
                    error("the cancellation surfaces at the next suspension")
                }
                waitFor { engine.statements.contains("LATE 300") }
                job.cancelAndJoin()
                assertEquals(1L, assertNotNull(outcome).affectedCount())
                assertTrue(reachedNextSuspension)
            }
        }
    }

    @Test
    fun `a connection opened for a cancelled coroutine is closed`(): Unit = runBlocking {
        FakeServer(FakeEngine()).use { server ->
            server.answerConnect = false
            val job = launch { connect(server.url("shop")) }
            waitFor { server.sessionsAccepted() == 1 }
            job.cancelAndJoin()
            assertTrue(job.isCancelled)
        }
    }

    @Test
    fun `a query flow streams rows and cancels the rest when the collector takes no more`(): Unit = runBlocking {
        FakeServer(FakeEngine()).use { server ->
            connect(server.url("shop")).use { connection ->
                assertEquals(listOf(0, 1, 2), connection.queryFlow("ROWS 3").map { it.get("Id") }.toList())
                val first = connection.queryFlow("ROWS 20000").take(5).toList()
                assertEquals(5, first.size)
                assertEquals(1L, connection.awaitExecute("INSERT INTO [S].[T] ([Id]: 1)").affectedCount())
                assertFailsWith<ServerException> { connection.queryFlow("FAIL User UNIQUE_VIOLATION").toList() }
            }
        }
    }

    @Test
    fun `cancelling the collector of a query flow cancels its request`(): Unit = runBlocking {
        val engine = FakeEngine()
        FakeServer(engine).use { server ->
            connect(server.url("shop")).use { connection ->
                val job = launch { connection.queryFlow("HANG").toList() }
                waitFor { engine.statements.contains("HANG") }
                job.cancelAndJoin()
                server.next(Frames.CANCEL_REQUEST)
                assertEquals(1L, connection.awaitExecute("INSERT INTO [S].[T] ([Id]: 1)").affectedCount())
            }
        }
    }

    @Test
    fun `a transaction runs its block in the caller's context and commits`(): Unit = runBlocking {
        val engine = FakeEngine()
        FakeServer(engine).use { server ->
            connect(server.url("shop")).use { connection ->
                val result =
                    withContext(CoroutineName("caller")) {
                        connection.transaction {
                            assertEquals("caller", currentCoroutineContext()[CoroutineName]?.name)
                            awaitExecute("INSERT INTO [S].[T] ([Id]: 1)")
                            assertEquals(listOf(0, 1), queryFlow("ROWS 2").map { it.get("Id") }.toList())
                            42
                        }
                    }
                assertEquals(42, result)
                assertEquals(
                    listOf("BEGIN TRANSACTION", "INSERT INTO [S].[T] ([Id]: 1)", "ROWS 2", "COMMIT"),
                    engine.statements.toList(),
                )
            }
        }
    }

    @Test
    fun `a transaction runs again after a conflict`(): Unit = runBlocking {
        val engine = FakeEngine()
        engine.commitConflicts.set(1)
        FakeServer(engine).use { server ->
            connect(server.url("shop")).use { connection ->
                var attempts = 0
                val result = connection.transaction {
                    attempts++
                    awaitExecute("INSERT INTO [S].[T] ([Id]: 1)")
                    "done"
                }
                assertEquals("done", result)
                assertEquals(2, attempts)
            }
        }
    }

    @Test
    fun `what the block throws rolls back and reaches the caller as itself`(): Unit = runBlocking {
        val engine = FakeEngine()
        FakeServer(engine).use { server ->
            connect(server.url("shop")).use { connection ->
                var attempts = 0
                val thrown =
                    assertFailsWith<IOException> {
                        connection.transaction {
                            attempts++
                            awaitExecute("INSERT INTO [S].[T] ([Id]: 1)")
                            throw IOException("the file is gone")
                        }
                    }
                assertEquals("the file is gone", thrown.message)
                assertEquals(1, attempts)
                assertEquals("ROLLBACK", engine.statements.last())
                assertFalse(engine.statements.contains("COMMIT"))
                assertTrue(connection.sessionState().isEmpty)
            }
        }
    }

    @Test
    fun `cancelling a transaction cancels its statement and rolls it back`(): Unit = runBlocking {
        val engine = FakeEngine()
        FakeServer(engine).use { server ->
            connect(server.url("shop")).use { connection ->
                val job = launch { connection.transaction { awaitExecute("HANG") } }
                waitFor { engine.statements.contains("HANG") }
                job.cancelAndJoin()
                assertTrue(job.isCancelled)
                assertEquals("ROLLBACK", engine.statements.last())
                assertFalse(engine.statements.contains("COMMIT"))
                assertTrue(connection.isOpen)
                assertTrue(connection.sessionState().isEmpty)
            }
        }
    }

    @Test
    fun `cancelling a batch whose last statement still succeeds is the coroutine's cancellation`(): Unit = runBlocking {
        val engine = FakeEngine()
        FakeServer(engine).use { server ->
            connect(server.url("shop")).use { connection ->
                var thrown: Throwable? = null
                val job = launch {
                    thrown = runCatching { connection.awaitBatch(listOf(Statement.of("LATE 300"))) }.exceptionOrNull()
                }
                waitFor { engine.statements.contains("LATE 300") }
                job.cancelAndJoin()
                assertIs<CancellationException>(thrown)
                assertFalse(engine.statements.contains("COMMIT"))
            }
        }
    }

    @Test
    fun `cancelling a batch before anything of it was sent is the coroutine's cancellation`(): Unit = runBlocking {
        val engine = FakeEngine()
        FakeServer(engine).use { server ->
            connect(server.url("shop")).use { connection ->
                var thrown: Throwable? = null
                val job =
                    launch(start = CoroutineStart.LAZY) {
                        val own = currentCoroutineContext()
                        val statements =
                            object : java.util.AbstractList<Statement>() {
                                override val size = 1

                                override fun get(index: Int): Statement = Statement.of("INSERT")

                                override fun stream(): Stream<Statement> {
                                    // The batch was checked by now, and nothing of it is sent yet.
                                    own.cancel()
                                    while (!Thread.currentThread().isInterrupted) {
                                        Thread.onSpinWait()
                                    }
                                    return Stream.of(get(0))
                                }
                            }
                        thrown = runCatching { connection.awaitBatch(statements) }.exceptionOrNull()
                    }
                job.join()
                assertIs<CancellationException>(thrown)
                assertFalse(engine.statements.contains("BEGIN TRANSACTION"))
            }
        }
    }

    @Test
    fun `a cancelled coroutine's statement of unknown outcome is thrown as it is, not as the cancellation`(): Unit =
        runBlocking {
            val engine = FakeEngine()
            engine.script = FakeEngine.Script { _, _, _ -> true }
            val options =
                ConnectionOptions.builder()
                    .reportUnknownCommitOutcomes(true)
                    .cancellationGrace(Duration.ofMillis(20))
                    .build()
            FakeServer(engine).use { server ->
                connect(server.url("shop"), options).use { connection ->
                    var thrown: Throwable? = null
                    val job = launch { thrown = runCatching { connection.awaitExecute("INSERT") }.exceptionOrNull() }
                    waitFor { engine.statements.contains("INSERT") }
                    job.cancelAndJoin()
                    assertTrue(thrown is TransactionOutcomeUnknownException, "$thrown")
                }
            }
        }

    @Test
    fun `a pool's transaction runs again on a new connection when its connection ended before the COMMIT`(): Unit =
        runBlocking {
            FakeServer(FakeEngine()).use { server ->
                Mnemic.pool(server.url("shop")).use { pool ->
                    var attempts = 0
                    val result = pool.transaction {
                        attempts++
                        if (attempts == 1) {
                            awaitExecute("DROP")
                        }
                        awaitExecute("INSERT INTO [S].[T] ([Id]: 1)").affectedCount()
                    }
                    assertEquals(1L, result)
                    assertEquals(2, attempts)
                    assertEquals(2, server.sessionsAccepted())
                }
            }
        }

    @Test
    fun `a subscription flow emits in order and unsubscribes when the collector stops`(): Unit = runBlocking {
        val engine = FakeEngine()
        FakeServer(engine).use { server ->
            connect(server.url("shop")).use { connection ->
                val keys =
                    connection.subscriptionFlow("SUBSCRIBE TO [Shop].[Orders] PUSH 5").take(3).map(::key).toList()
                assertEquals(listOf(1, 2, 3), keys)
                assertContains(engine.statements, "UNSUBSCRIBE @id")
                assertTrue(connection.sessionState().isEmpty)
                val job = launch { connection.subscriptionFlow("SUBSCRIBE TO [Shop].[Orders]").toList() }
                waitFor { engine.statements.count { it == "SUBSCRIBE TO [Shop].[Orders]" } == 1 }
                job.cancelAndJoin()
                assertEquals(
                    2,
                    engine.statements.count { it == "UNSUBSCRIBE @id" },
                    "a cancelled collector unsubscribes",
                )
                assertTrue(connection.sessionState().isEmpty)
            }
        }
    }

    @Test
    fun `a subscription flow fails with the server's end after the notifications before it`(): Unit = runBlocking {
        FakeServer(FakeEngine()).use { server ->
            connect(server.url("shop")).use { connection ->
                val subscription = connection.awaitSubscribe("SUBSCRIBE TO [Shop].[Orders] PUSH 2")
                connection.awaitExecute("END ${subscription.id()}")
                val keys = mutableListOf<Int>()
                var ended: Throwable? = null
                subscription.asFlow().catch { ended = it }.collect { keys += key(it) }
                assertEquals(listOf(1, 2), keys)
                assertEquals("COLLECTION_NOT_FOUND", assertIs<ServerException>(ended).code())
            }
        }
    }

    /** Two scripted servers of one group: `a` takes writes and has these answers, and `b` only reads. */
    @Suppress("UNCHECKED_CAST")
    private fun twoServers(answers: String): ScriptedServer.Scenario {
        val scenario =
            """{"servers": {
                "a": {"tells": {"epoch": 7, "flags": ["writes", "reads", "outcomes"]}, "answers": $answers},
                "b": {"tells": {"epoch": 7, "flags": ["reads"], "writable": "a"}}}}"""
        return ScriptedServer.Scenario(Kit.load("groups.json"), Json.parse(scenario) as Map<String, Any>)
    }

    @Test
    fun `a coroutine cancelled while its COMMIT runs on one of several servers has an unknown outcome`(): Unit =
        runBlocking {
            val options =
                PoolOptions.builder()
                    .connection(ConnectionOptions.builder().cancellationGrace(Duration.ofMillis(20)).build())
                    .build()
            twoServers("""{"COMMIT": [{"waitMs": 30000}]}""").use { servers ->
                Mnemic.pool(servers.url("tcp://app:secret@{a}/shop"), options).use { pool ->
                    var thrown: Throwable? = null
                    val job = launch {
                        thrown = runCatching { pool.transaction { awaitExecute("WORK") } }.exceptionOrNull()
                    }
                    waitFor { servers.servers.getValue("a").received.contains("COMMIT") }
                    job.cancelAndJoin()
                    assertTrue(thrown is TransactionOutcomeUnknownException, "$thrown")
                    assertFalse(servers.servers.getValue("a").received.contains("SHOW"))
                }
            }
        }

    @Test
    fun `a coroutine cancelled between two attempts gets its cancellation and not the failure before it`(): Unit =
        runBlocking {
            twoServers("""{"WORK": [["Transient/BUSY, in the transaction"], ["done"]]}""").use { servers ->
                Mnemic.pool(servers.url("tcp://app:secret@{a}/shop")).use { pool ->
                    var thrown: Throwable? = null
                    val job = launch {
                        thrown =
                            runCatching {
                                pool.transaction {
                                    try {
                                        awaitExecute("WORK")
                                    } catch (refused: ServerException) {
                                        currentCoroutineContext().cancel()
                                        throw refused
                                    }
                                }
                            }
                                .exceptionOrNull()
                    }
                    job.join()
                    assertTrue(thrown is CancellationException, "$thrown")
                    assertEquals(1, servers.servers.getValue("a").received.count { it == "WORK" })
                }
            }
        }

    @Test
    fun `a batch of a coroutine is sent again exactly when the kit says so`(): Unit = runBlocking {
        val kit = Kit.load("groups.json")
        val batches = Kit.objects(kit, "scenarios").filter { Kit.objects(it, "run").first().containsKey("batch") }
        assertTrue(batches.isNotEmpty())
        for (scenario in batches) {
            val name = Kit.string(scenario, "name")
            val step = Kit.objects(scenario, "run").single()
            val statements = (step.getValue("batch") as List<*>).map { Statement.of(it as String) }
            ScriptedServer.Scenario(kit, scenario).use { servers ->
                val done =
                    Mnemic.pool(servers.url(Kit.string(scenario, "url"))).use { pool ->
                        runCatching { pool.awaitBatch(statements) }
                    }
                val wanted = Kit.string(Kit.`object`(step, "then"), "outcome")
                assertEquals(wanted, if (done.isSuccess) "success" else "failed", "$name: $done")
                Kit.`object`(Kit.`object`(scenario, "then"), "received").forEach { (letter, received) ->
                    assertEquals(received, servers.servers.getValue(letter).received.toList(), name)
                }
            }
        }
    }

    @Test
    fun `a pool of several servers leases for reads and tells what became of a transaction`(): Unit = runBlocking {
        val committed = """{"SHOW": ["schema of an outcome", "committed", "end of rows"]}"""
        twoServers(committed).use { servers ->
            val options = PoolOptions.builder().settleTimeout(Duration.ofSeconds(3)).build()
            Mnemic.pool(servers.url("tcp://app:secret@{a}/shop"), options).use { pool ->
                val lease = pool.awaitAcquireRead(RequestOptions.builder().reads(Reads.READ_ONLY).build())
                assertEquals(1, lease.queryFlow("ROWS").toList().size)
                lease.close()
                assertEquals(listOf("ROWS"), servers.servers.getValue("b").received)
                val transaction = UUID.fromString("0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13")
                val outcome = pool.awaitTransactionOutcome(transaction, Duration.ofMinutes(1))
                assertEquals(PoolTransactionOutcome.State.COMMITTED, outcome.state())
            }
        }
    }

    @Test
    fun `a pool leases for each call and gives a lease back after its block, also when cancelled`(): Unit =
        runBlocking {
            FakeServer(FakeEngine()).use { server ->
                Mnemic.pool(server.url("shop")).use { pool: ConnectionPool ->
                    assertEquals(1L, pool.awaitExecute("INSERT INTO [S].[T] ([Id]: 1)").affectedCount())
                    assertEquals(2, pool.queryFlow("ROWS 2").toList().size)
                    assertEquals(
                        2,
                        pool
                            .awaitBatch(
                                listOf(Statement.of("INSERT INTO [S].[T] ([Id]: 1)"), Statement.of("DELETE [S].[T]"))
                            )
                            .size,
                    )
                    val used = pool.withConnection { lease: Connection ->
                        lease.awaitPing()
                        pool.statistics().used()
                    }
                    assertEquals(1, used)
                    val job =
                        async(start = CoroutineStart.UNDISPATCHED) { pool.withConnection { it.awaitExecute("HANG") } }
                    waitFor { pool.statistics().used() == 1 }
                    job.cancelAndJoin()
                    assertEquals(PoolStatistics(1, 0, 0, 16), pool.statistics())
                    pool.awaitClose()
                }
            }
        }
}
