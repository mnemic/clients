// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import static io.mnemic.client.SeveralServersTest.BOTH;
import static io.mnemic.client.SeveralServersTest.READS;
import static io.mnemic.client.SeveralServersTest.URL;
import static io.mnemic.client.SeveralServersTest.WRITES;
import static io.mnemic.client.SeveralServersTest.eventually;
import static io.mnemic.client.SeveralServersTest.object;
import static io.mnemic.client.SeveralServersTest.options;
import static io.mnemic.client.SeveralServersTest.pool;
import static io.mnemic.client.SeveralServersTest.received;
import static io.mnemic.client.SeveralServersTest.servers;
import static io.mnemic.client.SeveralServersTest.two;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
import static org.junit.jupiter.api.Assertions.assertNotEquals;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.internal.groups.GroupTimers;
import io.mnemic.client.testing.FakeServer;
import io.mnemic.client.testing.Relay;
import io.mnemic.client.testing.ScriptedServer;
import java.time.Duration;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.UUID;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicReference;
import java.util.stream.Stream;
import org.jspecify.annotations.Nullable;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.CsvSource;
import org.junit.jupiter.params.provider.ValueSource;

/** What a review found in the pool of another client, which no trace and no scenario of the kit shows. */
class SeveralServersLossTest {
    private static final UUID ASKED = UUID.fromString("0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13");

    private static final RequestOptions ELSEWHERE =
            RequestOptions.builder().reads(Reads.READ_ONLY).build();

    /** A group of one server, which every read goes to. */
    private static ScriptedServer.Scenario alone(String answers) throws Exception {
        return servers("{'a': {'tells': " + WRITES + ", 'answers': " + answers + "}}");
    }

    private static ServerException elsewhere(String how) {
        return switch (how) {
            case "SESSION_ENDED" -> new SessionEndedException("shutdown", "The session of another pool ended.", null);
            case "User" -> new ServerException(ErrorClass.USER, "INVALID_STATEMENT", "Another database refused.", null);
            case "unknown" ->
                TransactionOutcomeUnknownException.unsettled(
                        new ServerException(ErrorClass.TRANSIENT, "BUSY", "Another database is busy.", null), ASKED);
            default -> new ServerException(ErrorClass.TRANSIENT, "BUSY", "Another database is busy.", null);
        };
    }

    /**
     * The attempt is rolled back first, so the class of the function's own failure decides, wherever it came from, as with
     * one server; after a {@code COMMIT} of the function's own nothing runs again.
     */
    @ParameterizedTest
    @CsvSource({
        "BUSY, false, 2",
        "SESSION_ENDED, false, 2",
        "User, false, 1",
        "unknown, false, 1",
        "BUSY, true, 1",
        "SESSION_ENDED, true, 1"
    })
    void aFunctionThatFailsByItselfRunsAgainAsTheClassOfItsFailureSays(String how, boolean commits, int runs)
            throws Exception {
        try (ScriptedServer.Scenario servers = two("{}", "{}");
                ConnectionPool pool = pool(servers, URL, options(10_000, 3_000))) {
            pool.execute("WORK");
            ServerException other = elsewhere(how);
            List<String> expected = new ArrayList<>(List.of("WORK"));
            List<String> ran = new ArrayList<>();
            TransactionWork<Outcome> work = transaction -> {
                Outcome outcome = transaction.execute("WORK");
                if (commits) {
                    transaction.execute("COMMIT");
                }
                ran.add("once");
                if (ran.size() == 1) {
                    throw other;
                }
                return outcome;
            };
            if (runs == 1) {
                assertSame(other, assertThrows(ServerException.class, () -> pool.runTransaction(work)));
            } else {
                pool.runTransaction(work);
                expected.addAll(List.of("BEGIN", "WORK"));
            }
            expected.addAll(List.of("BEGIN", "WORK"));
            if (commits || runs == 2) {
                expected.add("COMMIT");
            }
            assertEquals(runs, ran.size());
            assertEquals(expected, received(servers, "a"));
        }
    }

    @Test
    void everyCallThatWaitsForAPlaceEndsWhenThePoolCloses() throws Exception {
        try (ScriptedServer.Scenario servers = two("{'BUSY': ['Transient/BUSY']}", "{}");
                ExecutorService threads = Executors.newVirtualThreadPerTaskExecutor()) {
            for (int round = 0; round < 100; round++) {
                ConnectionPool pool =
                        pool(servers, URL, options(60_000, 3_000).maxSize(2).acquireTimeout(Duration.ofMinutes(1)));
                Connection first = pool.acquire();
                Connection second = pool.acquire();
                List<CompletableFuture<Outcome>> calls = new ArrayList<>();
                for (int call = 0; call < 100; call++) {
                    calls.add(CompletableFuture.supplyAsync(() -> pool.execute("WORK"), threads));
                }
                if (round % 2 == 0) {
                    eventually("every call waits", () -> pool.statistics().pending() == 100);
                }
                pool.close(Duration.ZERO);
                for (CompletableFuture<Outcome> call : calls) {
                    ExecutionException ended =
                            assertThrows(ExecutionException.class, () -> call.get(10, TimeUnit.SECONDS));
                    assertInstanceOf(IllegalStateException.class, ended.getCause());
                }
                first.close();
                second.close();
            }
            assertEquals(List.of(), received(servers, "a"));
        }
    }

    /** Whether the call asks for its own lost {@code COMMIT} or for the application, and pauses or waits for an answer. */
    @ParameterizedTest
    @CsvSource({"true, true", "true, false", "false, true", "false, false"})
    void aCallThatAsksWhatBecameOfATransactionEndsWithItsIdWhenThePoolCloses(boolean own, boolean pauses)
            throws Exception {
        String answers = "{'COMMIT': ['(close)'], 'SHOW': "
                + (pauses ? own ? "['schema of an outcome', 'running', 'end of rows']" : "['(close)']" : "[]") + "}";
        for (int round = 0; round < 4; round++) {
            try (ScriptedServer.Scenario servers = two(answers, "{}")) {
                // A server is checked again at once, so that the seven questions fit into the settling time.
                ConnectionPool pool = pool(
                        servers,
                        URL,
                        options(10_000, 3_000)
                                .timers(new GroupTimers(
                                        10_000, 5_000, 2_000, 5_000, 30_000, 20, 20, 100, 200, 10_000, 3_000, 15,
                                        2_000)));
                AtomicReference<UUID> transaction = new AtomicReference<>(ASKED);
                CompletableFuture<Object> work = CompletableFuture.supplyAsync(() -> {
                    if (!own) {
                        return pool.transactionOutcome(ASKED, Duration.ofSeconds(3));
                    }
                    return pool.runTransaction(running -> {
                        transaction.set(running.id());
                        return running.execute("WORK");
                    });
                });
                // By the seventh question a pause is up to a second long.
                eventually(
                        "the client asks",
                        () -> received(servers, "a").stream()
                                        .filter(mql -> mql.startsWith("SHOW"))
                                        .count()
                                >= (pauses ? 7 : 1));
                long began = System.nanoTime();
                pool.close();
                ExecutionException ended = assertThrows(ExecutionException.class, () -> work.get(10, TimeUnit.SECONDS));
                long took = Duration.ofNanos(System.nanoTime() - began).toMillis();
                TransactionOutcomeUnknownException unknown =
                        assertInstanceOf(TransactionOutcomeUnknownException.class, ended.getCause());
                assertEquals(transaction.get(), unknown.transactionId());
                assertTrue(unknown.getMessage().contains("The pool closed"), unknown.getMessage());
                assertInstanceOf(IllegalStateException.class, unknown.getCause());
                assertTrue(took < (pauses ? 500 : 2_000), "it ended after " + took + " ms");
                assertThrows(IllegalStateException.class, () -> pool.transactionOutcome(ASKED, null));
            }
        }
    }

    @Test
    void anAddressThatLeadsToAnotherServerKeepsNoCallBusy() throws Exception {
        try (ScriptedServer.Scenario servers = two("{'WORK': [{'waitMs': 300}, 'done']}", "{}");
                Relay relay = new Relay(servers.servers.get("a").port());
                ConnectionPool pool = pool(
                        servers, "tcp://app:s3cr3t-word@127.0.0.1:" + relay.port() + "/shop", options(5_000, 3_000))) {
            pool.execute("WORK");
            eventually(
                    "both servers are up",
                    () -> pool.servers().size() == 2
                            && pool.servers().stream().allMatch(server -> server.state() == PoolServer.State.UP));
            relay.target = servers.servers.get("b").port();
            CompletableFuture<Outcome> beside = CompletableFuture.supplyAsync(() -> pool.execute("WORK"));
            pool.execute("WORK");
            beside.get(20, TimeUnit.SECONDS);

            long began = System.nanoTime();
            for (int read = 0; read < 5; read++) {
                assertEquals(
                        1, pool.query(Statement.of("ROWS"), ELSEWHERE).toList().size());
            }
            assertTrue(Duration.ofNanos(System.nanoTime() - began).toMillis() < 2_000);
            assertEquals(5, received(servers, "b").size());
            assertEquals(3, received(servers, "a").size());
        }
    }

    @ParameterizedTest
    @CsvSource({
        "lease: lost, false",
        "lease: timed out, false",
        "lease: in doubt, false",
        "lease: COMMIT as text lost, false",
        "lease: COMMIT as text without a position, false",
        "lease: rows given up, false",
        "lease: says it is unknown, false",
        "lease: says it is unknown, true",
        "lease: begun and its commit lost, false",
        "lease: lost behind its own COMMIT, false",
        "lease: lost behind its own COMMIT, true",
        "lease: lost while another awaits its answer, false",
        "lease: lost while a COMMIT awaits its answer, false",
        "a function that caught it, false",
        "a function: a write behind its own COMMIT, false",
        "a function: lost behind its own COMMIT, false",
        "a function: its COMMIT lost, false",
        "a batch: its COMMIT lost, false",
        "a batch: its COMMIT lost, true",
        "a batch: lost behind its own COMMIT, false",
        "a batch: refused behind its own COMMIT without a position, false",
        "a batch: lost behind its own ROLLBACK, false",
        "a batch: refused behind a write behind its own ROLLBACK, false",
        "the pool: lost, false",
        "the pool: lost, true",
        "the pool: without a position, false",
        "the pool: without a position, true",
        "the pool: rows lost, false",
        "the pool: rows closed early, false",
        "the pool: rows closed early, true",
        "the pool: rows whose call was cancelled, false",
        "the pool: rows whose call was cancelled, true"
    })
    void aWriteNobodyKnowsThePositionOfMakesTheNextReadCurrent(String how, boolean direct) throws Exception {
        noted(how, direct, "0");
    }

    /** What rolled back wrote nothing, nor does what a batch never sends behind a refused statement, so the bounds stay. */
    @ParameterizedTest
    @CsvSource({
        "lease: rolled back, false",
        "lease: lost inside a transaction, false",
        "a batch: lost inside its transaction, false",
        "a batch: refused ahead of a write behind its own ROLLBACK, false"
    })
    void aWriteThatIsKnownNotToHaveHappenedChangesNoRead(String how, boolean direct) throws Exception {
        noted(how, direct, "30000");
    }

    private static void noted(String how, boolean direct, String staleness) throws Exception {
        String commit = how.endsWith("own COMMIT")
                ? "['position 7, current', 'done, no transaction']"
                : how.endsWith("a COMMIT awaits its answer")
                        ? "[{'waitMs': 300}, 'position 7, current', 'done, no transaction']"
                        : how.endsWith("without a position") ? "['done, no transaction']" : "['(close)']";
        String answers =
                "{'KNOWN': ['position 7, current', 'done'], 'LOST': ['(close)'], 'DELETE': ['(close)'], 'SILENT': [],"
                        + " 'DOUBT': ['Transient/BUSY, in doubt'], 'BUSY': ['Transient/BUSY, nothing in doubt'], 'UNKNOWN': ['Cancellation/COMMIT_OUTCOME_UNKNOWN'], 'WORK': ['done'],"
                        + " 'SLOW': [{'waitMs': 300}, 'position 7, current', 'done'], 'CUT': ['schema', 'row', '(close)'],"
                        + " 'SHOW': ['schema of an outcome', 'unknown', 'end of rows'], 'COMMIT': " + commit
                        + ", 'LONG': ['schema', 'row', {'waitMs': 2000}, 'end of rows']}";
        PoolOptions.Builder options = options(10_000, 3_000)
                .staleness(Duration.ofSeconds(30))
                .reads(Reads.NEAREST)
                .direct(direct);
        RequestOptions writes = RequestOptions.builder().reads(Reads.WRITABLE).build();
        try (ScriptedServer.Scenario servers = alone(answers);
                ConnectionPool pool = pool(servers, URL, options)) {
            pool.execute("KNOWN");
            pool.query("ROWS").toList();
            assertEquals("7", String.valueOf(lastRead(servers).get("minPosition")));

            switch (how) {
                case "the pool: lost" ->
                    // With direct a lost statement fails as on a server alone.
                    assertEquals(
                            direct ? ConnectionException.class : TransactionOutcomeUnknownException.class,
                            assertThrows(MnemicException.class, () -> pool.execute("LOST"))
                                    .getClass());
                case "the pool: without a position" -> pool.execute("WORK");
                case "the pool: rows lost" -> {
                    try (Rows rows = pool.query(Statement.of("CUT"), writes)) {
                        assertThrows(TransactionOutcomeUnknownException.class, rows::toList);
                    }
                }
                case "the pool: rows closed early" -> {
                    Rows rows = pool.query(Statement.of("LONG"), writes);
                    assertTrue(rows.iterator().hasNext());
                    rows.close();
                }
                case "the pool: rows whose call was cancelled" -> {
                    CancelHandle cancel = new CancelHandle();
                    Rows rows = pool.query(
                            Statement.of("LONG"),
                            RequestOptions.builder()
                                    .reads(Reads.WRITABLE)
                                    .cancelHandle(cancel)
                                    .build());
                    assertTrue(rows.iterator().hasNext());
                    cancel.cancel();
                }
                case "a batch: its COMMIT lost" ->
                    assertThrows(MnemicException.class, () -> pool.batch(List.of(Statement.of("WORK"))));
                case "a batch: lost behind its own COMMIT" -> stops(pool, "WORK", "COMMIT", "LOST");
                case "a batch: refused behind its own COMMIT without a position" ->
                    stops(pool, "WORK", "COMMIT", "BUSY");
                case "a batch: lost behind its own ROLLBACK" -> stops(pool, "ROLLBACK", "LOST");
                case "a batch: refused behind a write behind its own ROLLBACK" ->
                    stops(pool, "ROLLBACK", "WORK", "BUSY");
                case "a batch: refused ahead of a write behind its own ROLLBACK" ->
                    stops(pool, "ROLLBACK", "BUSY", "WORK");
                case "a batch: lost inside its transaction" -> stops(pool, "WORK", "DELETE");
                case "a function: its COMMIT lost" ->
                    assertThrows(
                            TransactionOutcomeUnknownException.class,
                            () -> pool.runTransaction(transaction -> transaction.execute("WORK")));
                case "a function: a write behind its own COMMIT" ->
                    pool.runTransaction(transaction -> {
                        transaction.execute("COMMIT");
                        return transaction.execute("WORK");
                    });
                case "a function: lost behind its own COMMIT" ->
                    pool.runTransaction(transaction -> {
                        transaction.execute("COMMIT");
                        return assertThrows(MnemicException.class, () -> transaction.execute("LOST"));
                    });
                case "a function that caught it" -> {
                    try {
                        pool.runTransaction(transaction -> {
                            transaction.execute("WORK");
                            return assertThrows(MnemicException.class, () -> transaction.execute("COMMIT"));
                        });
                    } catch (MnemicException ended) {
                        // What the function gives is not the question here.
                    }
                }
                default -> onALease(pool, servers, how);
            }

            pool.query("ROWS").toList();
            assertEquals(staleness, String.valueOf(lastRead(servers).get("maxStalenessMs")), how);
        }
    }

    /**
     * A batch on the pool or on a lease, what the server answers, and the oldest data and the least position the next read may
     * then have, whose own bounds are 30 s and position 7.
     */
    @ParameterizedTest
    @CsvSource(
            delimiter = '|',
            quoteCharacter = '"',
            value = {
                "INSERT COMMIT INSERT | 'COMMIT': [AT_9], 'INSERT': [['done'], [WRONG]] | 30000 | 9",
                "INSERT COMMIT INSERT | 'COMMIT': [AT_9], 'INSERT': [['done'], [BUSY]] | 30000 | 9",
                "ROLLBACK INSERT INSERT | 'INSERT': [AT_9, [WRONG]] | 30000 | 9",
                "ROLLBACK INSERT INSERT | 'INSERT': [[WRONG], AT_9] | 30000 | 7",
                "INSERT COMMIT INSERT | 'INSERT': [['done'], [WRONG]] | 0 | null",
                "INSERT COMMIT | 'COMMIT': [[DOUBT]] | 0 | null",
                "INSERT COMMIT INSERT | 'COMMIT': [AT_9], 'INSERT': [['done'], [DOUBT]] | 0 | null",
                "ROLLBACK INSERT INSERT | 'INSERT': [AT_9, [DOUBT]] | 0 | null",
                "INSERT COMMIT | 'COMMIT': [['(close)']] | 0 | null",
                "ROLLBACK INSERT INSERT | 'INSERT': [AT_9, ['(close)']] | 0 | null",
                "INSERT INSERT | 'INSERT': [['done'], [WRONG]] | 30000 | 7",
                "INSERT GRANT | 'GRANT': [[DOUBT]] | 0 | null",
                "INSERT GRANT | 'GRANT': [['(close)']] | 0 | null",
                "INSERT GRANT | 'GRANT': [[WRONG]] | 30000 | 7"
            })
    void whatAFailedBatchSavedByItselfIsNotMissedByTheNextRead(
            String batch, String answers, String staleness, String position) throws Exception {
        String script = answers.replace("AT_9", "['position 9, current', 'done, no transaction']")
                .replace("WRONG", "'User/INVALID_STATEMENT, nothing in doubt'")
                .replace("BUSY", "'Transient/BUSY, nothing in doubt'")
                .replace("DOUBT", "'Transient/BUSY, in doubt'");
        List<Statement> statements =
                Stream.of(batch.split(" ", -1)).map(Statement::of).toList();
        for (boolean leased : new boolean[] {false, true}) {
            try (ScriptedServer.Scenario servers = alone("{'KNOWN': ['position 7, current', 'done'], " + script + "}");
                    ConnectionPool pool = pool(
                            servers,
                            URL,
                            options(10_000, 3_000)
                                    .staleness(Duration.ofSeconds(30))
                                    .reads(Reads.NEAREST))) {
                pool.execute("KNOWN");
                if (leased) {
                    try (Connection lease = pool.acquire()) {
                        assertThrows(MnemicException.class, () -> lease.batch(statements));
                    }
                } else {
                    assertThrows(MnemicException.class, () -> pool.batch(statements));
                }
                pool.query("ROWS").toList();
                Map<?, ?> read = lastRead(servers);
                assertEquals(staleness, String.valueOf(read.get("maxStalenessMs")), "leased: " + leased);
                assertEquals(position, String.valueOf(read.get("minPosition")), "leased: " + leased);
            }
        }
    }

    /** The answer to its own COMMIT, or to what commits beside its transaction, is on its way as the caller gives up, and is lost then. */
    @ParameterizedTest
    @CsvSource({
        "COMMIT, false, false",
        "COMMIT, false, true",
        "COMMIT, true, false",
        "COMMIT, true, true",
        "GRANT, false, false",
        "GRANT, true, true"
    })
    void aBatchGivenUpAsWhatItSavesItselfIsLostIsNotMissedByTheNextRead(
            String saves, boolean leased, boolean byInterrupt) throws Exception {
        try (ScriptedServer.Scenario servers = alone("{'" + saves + "': [[{'waitMs': 300}, '(close)']]}");
                ConnectionPool pool = pool(
                        servers,
                        URL,
                        options(10_000, 3_000).staleness(Duration.ofSeconds(30)).reads(Reads.NEAREST))) {
            CancelHandle handle = new CancelHandle();
            Thread caller = Thread.currentThread();
            Thread giver = Thread.startVirtualThread(() -> {
                try {
                    eventually(
                            "its " + saves + " is on its way",
                            () -> received(servers, "a").contains(saves));
                } catch (InterruptedException over) {
                    throw new IllegalStateException(over);
                }
                if (byInterrupt) {
                    caller.interrupt();
                } else {
                    handle.cancel();
                }
            });
            List<Statement> statements = List.of(Statement.of("INSERT"), Statement.of(saves));
            BatchOptions options = BatchOptions.none().cancelHandle(handle);
            assertThrows(MnemicException.class, () -> {
                if (leased) {
                    try (Connection lease = pool.acquire()) {
                        lease.batch(statements, options);
                    }
                } else {
                    pool.batch(statements, options);
                }
            });
            giver.join();
            assertEquals(byInterrupt, Thread.interrupted(), "the interrupt flag is kept");
            pool.query("ROWS").toList();
            assertEquals("0", String.valueOf(lastRead(servers).get("maxStalenessMs")));
        }
    }

    /** The caller stopped the batch, whatever comes of its statement then, so only the caller starts it again. */
    @ParameterizedTest
    @CsvSource(
            delimiter = '|',
            quoteCharacter = '"',
            value = {
                "[]",
                "[{'waitMs': 200}, '(close)']",
                "[{'waitMs': 200}, 'Transient/BUSY, nothing in doubt']",
                "[{'waitMs': 200}, 'SessionTerminated']"
            })
    void aBatchItsCallerStoppedIsNotSentAgain(String end) throws Exception {
        for (boolean byTimeout : new boolean[] {false, true}) {
            try (ScriptedServer.Scenario servers = alone("{'INSERT': [" + end + ", ['done']]}");
                    ConnectionPool pool = pool(
                            servers,
                            URL,
                            options(10_000, 3_000)
                                    .connection(ConnectionOptions.builder()
                                            .cancellationGrace(Duration.ofMillis(500))
                                            .build()))) {
                CancelHandle handle = new CancelHandle();
                BatchOptions options = byTimeout
                        ? BatchOptions.none().timeout(Duration.ofMillis(100))
                        : BatchOptions.none().cancelHandle(handle);
                if (!byTimeout) {
                    Thread.startVirtualThread(() -> {
                        try {
                            Thread.sleep(100);
                        } catch (InterruptedException over) {
                            throw new IllegalStateException(over);
                        }
                        handle.cancel();
                    });
                }
                assertThrows(MnemicException.class, () -> pool.batch(List.of(Statement.of("INSERT")), options));
                assertEquals(List.of("BEGIN", "INSERT"), received(servers, "a"), "by timeout: " + byTimeout);
            }
        }
    }

    /** A read whose connection is there already leaves within the same millisecond as the client learned of the loss. */
    @Test
    void aCurrentAnswerRightAfterALostWriteEndsTheDoubt() throws Exception {
        String reader = "{'ROWS': ['schema', 'position 9, current', 'end of rows']}";
        PoolOptions.Builder options =
                options(10_000, 3_000).staleness(Duration.ofSeconds(30)).reads(Reads.READ_ONLY);
        try (ScriptedServer.Scenario servers = two("{'WORK': ['(close)']}", reader);
                ConnectionPool pool = pool(servers, URL, options)) {
            pool.query("ROWS").toList();
            for (int round = 0; round < 10; round++) {
                assertThrows(MnemicException.class, () -> pool.execute("WORK"));
                pool.query("ROWS").toList();
                assertEquals("0", String.valueOf(lastRead(servers, "b").get("maxStalenessMs")));
                pool.query("ROWS").toList();
                assertEquals("30000", String.valueOf(lastRead(servers, "b").get("maxStalenessMs")), "round " + round);
            }
        }
    }

    private static void stops(ConnectionPool pool, String... batch) {
        assertThrows(
                BatchException.class,
                () -> pool.batch(Stream.of(batch).map(Statement::of).toList()));
    }

    private static void onALease(ConnectionPool pool, ScriptedServer.Scenario servers, String how) throws Exception {
        try (Connection lease = pool.acquire()) {
            switch (how) {
                case "lease: lost" ->
                    assertThrows(TransactionOutcomeUnknownException.class, () -> lease.execute("LOST"));
                case "lease: timed out" ->
                    assertThrows(
                            MnemicException.class,
                            () -> lease.execute(
                                    Statement.of("SILENT"),
                                    RequestOptions.builder()
                                            .timeout(Duration.ofMillis(100))
                                            .build()));
                case "lease: in doubt" -> assertThrows(ServerException.class, () -> lease.execute("DOUBT"));
                case "lease: says it is unknown" -> assertThrows(ServerException.class, () -> lease.execute("UNKNOWN"));
                case "lease: begun and its commit lost" -> {
                    Transaction transaction = lease.begin();
                    transaction.execute("WORK");
                    TransactionOutcomeUnknownException unknown =
                            assertThrows(TransactionOutcomeUnknownException.class, transaction::commit);
                    assertEquals(transaction.id(), unknown.transactionId());
                }
                case "lease: lost while another awaits its answer" -> behind(lease, servers, "SLOW");
                case "lease: lost while a COMMIT awaits its answer" -> {
                    lease.execute("BEGIN TRANSACTION");
                    behind(lease, servers, "COMMIT");
                }
                case "lease: lost behind its own COMMIT" -> {
                    lease.execute("BEGIN TRANSACTION");
                    lease.execute("COMMIT");
                    assertThrows(MnemicException.class, () -> lease.execute("LOST"));
                }
                case "lease: rolled back" -> {
                    lease.execute("BEGIN TRANSACTION");
                    lease.execute("WORK");
                    lease.execute("ROLLBACK");
                }
                case "lease: lost inside a transaction" -> {
                    lease.execute("BEGIN TRANSACTION");
                    assertThrows(MnemicException.class, () -> lease.execute("DELETE"));
                }
                case "lease: rows given up" -> {
                    Rows rows = lease.query("LONG");
                    assertTrue(rows.iterator().hasNext());
                    rows.close();
                    // The lease is still out, and the answer has not ended.
                    pool.query("ROWS").toList();
                    assertEquals(
                            "0", String.valueOf(lastRead(servers).get("maxStalenessMs")), "while the lease is out");
                }
                default -> {
                    lease.execute("BEGIN TRANSACTION");
                    lease.execute("WORK");
                    if (how.endsWith("lost")) {
                        assertThrows(MnemicException.class, () -> lease.execute("COMMIT"));
                    } else {
                        lease.execute("COMMIT");
                    }
                }
            }
        }
    }

    /** A write that is lost, sent while a statement whose position will be known awaits its answer. */
    private static void behind(Connection lease, ScriptedServer.Scenario servers, String first) throws Exception {
        CompletableFuture<Outcome> before = CompletableFuture.supplyAsync(() -> lease.execute(first));
        eventually("the first is on its way", () -> received(servers, "a").contains(first));
        assertThrows(MnemicException.class, () -> lease.execute("LOST"));
        before.get(10, TimeUnit.SECONDS);
    }

    private static Map<?, ?> lastRead(ScriptedServer.Scenario servers) {
        return lastRead(servers, "a");
    }

    private static Map<?, ?> lastRead(ScriptedServer.Scenario servers, String letter) {
        return assertInstanceOf(
                Map.class, servers.servers.get(letter).declaredReads().getLast());
    }

    /** The caller gave up, so work that would go on ends as cancelled, and not with what ended its last attempt. */
    @Test
    void anInterruptAsAServerRefusesIsACancellation() throws Exception {
        try (ScriptedServer.Scenario servers = two("{'WORK': ['Transient/BUSY, nothing in doubt']}", "{}");
                ConnectionPool pool = pool(servers, URL, options(10_000, 3_000))) {
            CancelledException cancelled = assertThrows(
                    CancelledException.class,
                    () -> pool.runTransaction(transaction -> {
                        try {
                            return transaction.execute("WORK");
                        } catch (ServerException refused) {
                            Thread.currentThread().interrupt();
                            throw refused;
                        }
                    }));
            assertTrue(Thread.interrupted(), "the interrupt flag is kept");
            assertEquals("BUSY", ((ServerException) cancelled.getSuppressed()[0]).code());
            assertEquals(List.of("BEGIN", "WORK"), received(servers, "a"));
        }
    }

    /** The caller gives up in the instant between two attempts: as it hears that the first one failed. */
    @ParameterizedTest
    @CsvSource({"statement, false", "statement, true", "batch, false", "batch, true", "function, false"})
    void aCallerThatGivesUpBetweenTwoAttemptsGetsItsCancellation(String work, boolean byHandle) throws Exception {
        CancelHandle handle = new CancelHandle();
        Runnable givesUp = byHandle ? handle::cancel : Thread.currentThread()::interrupt;
        String busy =
                work.equals("statement") ? "Transient/BUSY, nothing in doubt" : "Transient/BUSY, in the transaction";
        try (ScriptedServer.Scenario servers = two("{'INSERT': [['" + busy + "'], ['done']]}", "{}");
                ConnectionPool pool = pool(servers, URL, options(10_000, 3_000).connection(whenItFails(givesUp)))) {
            CancelledException cancelled = assertThrows(CancelledException.class, () -> {
                switch (work) {
                    case "statement" ->
                        pool.execute(
                                Statement.of("INSERT"),
                                RequestOptions.builder().cancelHandle(handle).build());
                    case "batch" ->
                        pool.batch(
                                List.of(Statement.of("INSERT")),
                                BatchOptions.none().cancelHandle(handle));
                    default -> pool.runTransaction(transaction -> transaction.execute("INSERT"));
                }
            });
            assertEquals(!byHandle, Thread.interrupted(), "the interrupt flag is kept");
            Throwable before = cancelled.getSuppressed()[0];
            assertEquals(
                    "BUSY",
                    ((ServerException) (before instanceof BatchException stopped ? stopped.failure() : before)).code());
            assertEquals(1, Collections.frequency(received(servers, "a"), "INSERT"));
        }
    }

    /** The pause before another attempt is drawn, from nothing on: one call in twenty has none. */
    @Test
    void aCallCancelledAsItsAttemptFailsNamesThatFailureHoweverShortThePauseIs() throws Exception {
        AtomicReference<CancelHandle> handle = new AtomicReference<>(new CancelHandle());
        try (ScriptedServer.Scenario servers = two("{'WORK': ['Transient/BUSY, nothing in doubt']}", "{}");
                ConnectionPool pool = pool(
                        servers,
                        URL,
                        options(10_000, 3_000)
                                .connection(whenItFails(() -> handle.get().cancel())))) {
            for (int call = 1; call <= 100; call++) {
                handle.set(new CancelHandle());
                RequestOptions options =
                        RequestOptions.builder().cancelHandle(handle.get()).build();
                CancelledException cancelled =
                        assertThrows(CancelledException.class, () -> pool.execute(Statement.of("WORK"), options));
                assertEquals(1, cancelled.getSuppressed().length, "call " + call + ": " + cancelled);
                assertEquals("BUSY", ((ServerException) cancelled.getSuppressed()[0]).code());
                assertEquals(call, received(servers, "a").size());
            }
        }
    }

    /** Giving up before the question about a lost COMMIT is asked says nothing of the COMMIT. */
    @Test
    void aCommitInDoubtStaysInDoubtWhenItsCallerGivesUpBeforeItIsAskedAbout() throws Exception {
        try (ScriptedServer.Scenario servers = two("{'COMMIT': ['(close)']}", "{}");
                ConnectionPool pool = pool(
                        servers,
                        URL,
                        options(10_000, 10_000).connection(whenItFails(Thread.currentThread()::interrupt)))) {
            TransactionOutcomeUnknownException unknown = assertThrows(
                    TransactionOutcomeUnknownException.class,
                    () -> pool.runTransaction(transaction -> transaction.execute("WORK")));
            assertTrue(Thread.interrupted(), "the interrupt flag is kept");
            assertNotEquals(new UUID(0, 0), unknown.transactionId());
            assertEquals(List.of("BEGIN", "WORK", "COMMIT"), received(servers, "a"));
        }
    }

    private static ConnectionOptions whenItFails(Runnable then) {
        return ConnectionOptions.builder()
                .instrumentation(new SeveralServersTest.Quiet() {
                    @Override
                    public Operation startOperation(OperationInfo operation) {
                        return failure -> {
                            if (failure != null) {
                                then.run();
                            }
                        };
                    }
                })
                .build();
    }

    /**
     * Another server takes over while a long statement is on its way to the one before, which says something once. Its short
     * time for a Pong begins when the Ping behind the statement has left, so the write goes through.
     */
    @Test
    void aLongWriteReachesTheServerAnotherTookOverFromAlsoWhenThatOneSpoke() throws Exception {
        try (ScriptedServer.Scenario servers = two("{}", "{}");
                Relay relay = new Relay(servers.servers.get("a").port());
                ConnectionPool pool =
                        pool(servers, "tcp://app:s3cr3t-word@127.0.0.1:" + relay.port() + "/shop", impatient());
                Connection lease = pool.acquire()) {
            relay.upBytesPerSecond = 5 * 1024 * 1024;
            eventually("the pool follows", () -> pool.servers().size() == 2);
            CompletableFuture<Outcome> work = CompletableFuture.supplyAsync(
                    () -> lease.execute("WORK", Map.of("big", new byte[14 * 1024 * 1024])));
            Thread.sleep(200);
            servers.change(object("{'b': {'epoch': 8, 'flags': ['writes', 'reads']}}"));
            eventually(
                    "the pool sees the change",
                    () -> pool.servers().stream()
                            .anyMatch(server -> server.takesWrites()
                                    && server.address()
                                            .endsWith(":"
                                                    + servers.servers.get("b").port())));
            assertFalse(work.isDone(), "the statement is still on its way");
            // One word, and then nothing before the Pong, which comes long after the short time.
            servers.change(object("{'a': " + WRITES + "}"));
            work.get(30, TimeUnit.SECONDS);
            assertTrue(lease.isOpen(), "the connection is kept");
        }
    }

    /** What waits unread because the application takes its rows slowly is neither silence nor, step by step, a sign of life. */
    @Test
    void rowsNobodyTakesYetOutliveTheServersShortTimeAfterAnotherTookOver() throws Exception {
        try (ScriptedServer.Scenario servers = two(
                        "{'ROWS': ['schema', 'row', {'waitMs': 200}, 'row', 'row', 'row', 'row', 'row', 'end of rows']}",
                        "{}");
                ConnectionPool pool = pool(
                        servers,
                        BOTH,
                        impatient()
                                .connection(ConnectionOptions.builder()
                                        .rowBuffer(1, 1)
                                        .build()));
                Connection lease = pool.acquire()) {
            eventually("the pool follows", () -> pool.servers().size() == 2);
            Rows rows = lease.query("ROWS");
            servers.change(object("{'b': {'epoch': 8, 'flags': ['writes', 'reads']}}"));
            for (int push = 0; push < 30; push++) {
                servers.change(object("{'a': " + WRITES + "}"));
                Thread.sleep(50);
            }
            assertTrue(lease.isOpen(), "the connection is kept while nobody reads");
            assertEquals(6, rows.toList().size());
            lease.execute("WORK");
        }
    }

    @Test
    void aCallThatFindsNoServerAfterAChangeHoldsWhatEndedItsLastAttempt() throws Exception {
        try (ScriptedServer.Scenario servers = two(
                        "{'WORK': [{'push': {'epoch': 8, 'flags': ['reads']}}, 'Transient/BUSY, nothing in doubt']}",
                        "{}");
                ConnectionPool pool = pool(servers, URL, options(700, 3_000))) {
            NoServerException none = assertThrows(NoServerException.class, () -> pool.execute("WORK"));
            assertEquals(NoServerException.NO_WRITABLE_SERVER, none.code());
            assertEquals("BUSY", ((ServerException) Objects.requireNonNull(none.getCause())).code());
        }
    }

    @Test
    void aServerThatRefusesUntilTheTimeIsOverEndsTheCallWithItsLastRefusal() throws Exception {
        try (ScriptedServer.Scenario servers = two("{'WORK': ['Transient/BUSY, nothing in doubt']}", "{}");
                ConnectionPool pool = pool(servers, URL, options(700, 3_000))) {
            long began = System.nanoTime();
            assertEquals(
                    "BUSY",
                    assertThrows(ServerException.class, () -> pool.execute("WORK"))
                            .code());
            long took = Duration.ofNanos(System.nanoTime() - began).toMillis();
            assertTrue(took >= 690, "the change had its time: " + took + " ms");
            assertTrue(received(servers, "a").size() > 5, () -> received(servers, "a") + " is more than five attempts");
        }
    }

    /** An application that allows one attempt has a function that never runs twice, whatever ended it. */
    @ParameterizedTest
    @ValueSource(strings = {"Transient/BUSY, nothing in doubt", "Conflict/WRITE_CONFLICT, nothing in doubt", "(close)"})
    void aFunctionWithOneAttemptRunsOnce(String ends) throws Exception {
        try (ScriptedServer.Scenario servers = two("{'WORK': ['" + ends + "']}", "{}");
                ConnectionPool pool = pool(servers, URL, options(10_000, 3_000))) {
            assertThrows(
                    MnemicException.class,
                    () -> pool.runTransaction(
                            TransactionOptions.defaults().retry(RetryPolicy.NONE),
                            transaction -> transaction.execute("WORK")));
            assertEquals(List.of("BEGIN", "WORK"), received(servers, "a"));
        }
    }

    @Test
    void aBatchWhoseOwnCommitIsLostMayHaveCommittedAndNamesNoTransaction() throws Exception {
        try (ScriptedServer.Scenario servers = two("{'COMMIT': [['(close)'], ['done, no transaction']]}", "{}");
                ConnectionPool pool = pool(servers, URL, options(10_000, 3_000))) {
            List<Statement> batch = List.of(
                    Statement.of("INSERT"),
                    Statement.of("COMMIT"),
                    Statement.of("BEGIN TRANSACTION"),
                    Statement.of("MORE"));
            MnemicException lost = assertThrows(MnemicException.class, () -> pool.batch(batch));
            assertInstanceOf(ConnectionException.class, lost);
            assertTrue(
                    String.valueOf(lost.getMessage()).contains("outcome of the commit is unknown"), lost.getMessage());
            assertEquals(1, Collections.frequency(received(servers, "a"), "INSERT"));
        }
    }

    /** Its connection ended before its BEGIN was written, so nothing of it can be saved. */
    @Test
    void aBatchThatEndsItsTransactionItselfIsSentAgainWhenNothingOfItWasWritten() throws Exception {
        AtomicReference<@Nullable Runnable> first = new AtomicReference<>();
        ConnectionOptions connection = ConnectionOptions.builder()
                .instrumentation(new SeveralServersTest.Quiet() {
                    @Override
                    public Operation startOperation(OperationInfo operation) {
                        Runnable then = first.getAndSet(null);
                        if (then != null) {
                            then.run();
                        }
                        return super.startOperation(operation);
                    }
                })
                .build();
        try (ScriptedServer.Scenario servers = two("{}", "{}");
                ConnectionPool pool = pool(servers, URL, options(10_000, 3_000).connection(connection))) {
            ScriptedServer a = servers.servers.get("a");
            pool.execute("WORK");
            first.set(() -> {
                int watches = a.signedIn(false);
                a.end(false, FakeServer.sessionEnded("RESTART"));
                try {
                    // The client saw the end, since it checks the server again.
                    eventually("the server is checked", () -> a.signedIn(false) > watches);
                } catch (InterruptedException over) {
                    Thread.currentThread().interrupt();
                }
            });
            pool.batch(List.of(Statement.of("WORK"), Statement.of("COMMIT"), Statement.of("BEGIN TRANSACTION")));
            assertNull(first.get());
            assertEquals(List.of("WORK", "BEGIN", "WORK", "COMMIT", "BEGIN", "COMMIT"), received(servers, "a"));
        }
    }

    /** Those behind the one that failed are refused or cancelled, which says nothing of why the batch ended. */
    @Test
    void theStatementABatchFailedAtDecidesWhetherItIsSentAgain() throws Exception {
        String behind = "User/INVALID_STATEMENT, nothing in doubt";
        try (ScriptedServer.Scenario servers = two(
                        "{'INSERT': [['done'], ['Transient/BUSY, in the transaction'], ['" + behind + "'], ['" + behind
                                + "'], ['done']]}",
                        "{}");
                ConnectionPool pool = pool(servers, URL, options(10_000, 3_000))) {
            Statement insert = Statement.of("INSERT");
            assertEquals(4, pool.batch(List.of(insert, insert, insert, insert)).size());
            assertEquals(2, Collections.frequency(received(servers, "a"), "BEGIN"));
            assertEquals(1, Collections.frequency(received(servers, "a"), "COMMIT"));
        }
    }

    /** An application may use its list again once a call has it. */
    @Test
    void aBatchSentAgainHasTheStatementsItWasGiven() throws Exception {
        List<Statement> given = new ArrayList<>(List.of(Statement.of("INSERT"), Statement.of("INSERT")));
        try (ScriptedServer.Scenario servers = two("{'INSERT': [['(close)'], ['done']]}", "{}");
                ConnectionPool pool =
                        pool(servers, URL, options(10_000, 3_000).connection(whenItFails(given::clear)))) {
            assertEquals(2, pool.batch(given).size());
            assertEquals(List.of("BEGIN", "INSERT", "BEGIN", "INSERT", "INSERT", "COMMIT"), received(servers, "a"));
        }
    }

    /** A batch whose ROLLBACK is lost left nothing behind; after one that was refused the session may hold it still. */
    @ParameterizedTest
    @ValueSource(booleans = {false, true})
    void aBatchIsSentAgainWhenItsRollbackWasLostAndNotWhenItWasRefused(boolean refused) throws Exception {
        String rollback = refused ? "User/INVALID_STATEMENT, nothing in doubt" : "(close)";
        try (ScriptedServer.Scenario servers = two(
                        "{'INSERT': [['Transient/BUSY, in the transaction'], ['done']], 'ROLLBACK': ['" + rollback
                                + "']}",
                        "{}");
                ConnectionPool pool = pool(servers, URL, options(10_000, 3_000))) {
            if (refused) {
                BatchException stopped =
                        assertThrows(BatchException.class, () -> pool.batch(List.of(Statement.of("INSERT"))));
                assertEquals("BUSY", ((ServerException) stopped.failure()).code());
                assertEquals("INVALID_STATEMENT", ((ServerException) stopped.getSuppressed()[0]).code());
                assertEquals(List.of("BEGIN", "INSERT"), received(servers, "a"));
            } else {
                pool.batch(List.of(Statement.of("INSERT")));
                assertEquals(List.of("BEGIN", "INSERT", "BEGIN", "INSERT", "COMMIT"), received(servers, "a"));
            }
        }
    }

    @ParameterizedTest
    @CsvSource({"true, true", "true, false", "false, true", "false, false"})
    void aServerThatEndsASessionNobodyUsesIsChecked(boolean watches, boolean terminated) throws Exception {
        try (ScriptedServer.Scenario servers = two("{}", "{}");
                ConnectionPool pool = pool(servers, BOTH, options(10_000, 3_000))) {
            pool.execute("WORK");
            ScriptedServer a = servers.servers.get("a");
            assertNull(pool.servers().getFirst().lastFailure());
            a.end(watches, terminated ? FakeServer.sessionTerminated() : FakeServer.sessionEnded("RESTART"));
            eventually(
                    "the end is held against the server",
                    () -> pool.servers().getFirst().lastFailure() != null);
            pool.execute("WORK");
        }
    }

    /**
     * The pool ends the openings at a server that went away for a moment, whose answers would never come. When it is back
     * they hold up no other, no call fails, and the server is held to have failed no more than once.
     */
    @ParameterizedTest
    @CsvSource({"1, 1", "2, 10"})
    void anOpeningThatHangsOnAServerThatCameBackHoldsUpNoCall(int calls, int size) throws Exception {
        String hanging = "'(never)', ".repeat(calls);
        List<List<PoolServer>> told = new CopyOnWriteArrayList<>();
        try (ScriptedServer.Scenario servers = servers("{'a': {'tells': " + WRITES + ", 'refuses': {'session': ["
                        + hanging + "null]}}, 'b': {'tells': " + READS + "}}");
                ConnectionPool pool =
                        pool(servers, BOTH, options(10_000, 3_000).maxSize(size).onServersChanged(told::add))) {
            ScriptedServer a = servers.servers.get("a");
            List<CompletableFuture<Outcome>> working = new ArrayList<>();
            for (int call = 0; call < calls; call++) {
                working.add(CompletableFuture.supplyAsync(() -> pool.execute("WORK")));
            }
            eventually("the openings hang", () -> a.signedIn(true) == calls);
            a.end(true, FakeServer.sessionEnded("RESTART"));
            for (CompletableFuture<Outcome> call : working) {
                call.get(3, TimeUnit.SECONDS);
            }
            assertEquals(Collections.nCopies(calls, "WORK"), received(servers, "a"));
            eventually("the openings that hung are closed", () -> a.open() == 1 + calls);
            int then = told.size();
            Thread.sleep(300);
            assertEquals(then, told.size(), "nothing is held against the server afterwards");
        }
    }

    @Test
    void aStatementThatTakesLongToSendIsNotCutOff() throws Exception {
        try (ScriptedServer.Scenario servers = two("{}", "{}");
                Relay relay = new Relay(servers.servers.get("a").port())) {
            relay.upBytesPerSecond = 5 * 1024 * 1024;
            ConnectionPool pool =
                    pool(servers, "tcp://app:s3cr3t-word@127.0.0.1:" + relay.port() + "/shop", impatient());
            try (pool) {
                // The statement takes more than 2 s to pass and a Pong has half a second. Linux would take the last
                // megabytes at once, with the Ping behind them, so the client lets it hold little.
                try (Connection lease = pool.acquire()) {
                    eventually("the pool follows", () -> pool.servers().size() == 2);
                    long began = System.nanoTime();
                    lease.execute("WORK", Map.of("big", new byte[14 * 1024 * 1024]));
                    assertTrue(Duration.ofNanos(System.nanoTime() - began).toMillis() > 1_800, "it was sent slowly");
                }
            }
        }
    }

    /** A server may accept a session and end it at once. The calls that wait for one that lives do not storm it. */
    @ParameterizedTest
    @CsvSource({"sessions, 1", "sessions, 4", "each, 1", "each, 4"})
    void aServerThatEndsEachSessionAsItBeginsIsNotStormed(String ends, int calls) throws Exception {
        try (ScriptedServer.Scenario servers = servers("{'a': {'tells': " + WRITES + ", 'ends': '" + ends + "'}}");
                ConnectionPool pool = pool(servers, URL, options(1_000, 1_000))) {
            long began = System.nanoTime();
            List<CompletableFuture<Outcome>> working = new ArrayList<>();
            for (int call = 0; call < calls; call++) {
                working.add(CompletableFuture.supplyAsync(() -> pool.execute("WORK")));
            }
            for (CompletableFuture<Outcome> call : working) {
                ExecutionException ended = assertThrows(ExecutionException.class, () -> call.get(20, TimeUnit.SECONDS));
                assertInstanceOf(MnemicException.class, ended.getCause());
            }
            long took = Duration.ofNanos(System.nanoTime() - began).toMillis();
            int signedIn = servers.servers.get("a").signedIn(true);
            int watched = servers.servers.get("a").signedIn(false);
            String what = signedIn + " sessions and " + watched + " watches in " + took + " ms";
            assertTrue(signedIn <= 20 * calls && took < 20_000, what);
            assertEquals(List.of(), received(servers, "a"));
        }
    }

    /** With a Pong due after half a second. */
    private static PoolOptions.Builder impatient() {
        return options(10_000, 3_000)
                .timers(new GroupTimers(200, 500, 300, 2_000, 3_000, 20, 20, 100, 200, 10_000, 3_000, 15, 2_000));
    }

    @Test
    void aServerThatTakesNoByteAnyMoreIsFoundOutWhileAStatementIsBeingSent() throws Exception {
        try (ScriptedServer.Scenario servers = two("{}", "{}");
                Relay relay = new Relay(servers.servers.get("a").port());
                ConnectionPool pool =
                        pool(servers, "tcp://app:s3cr3t-word@127.0.0.1:" + relay.port() + "/shop", impatient());
                Connection lease = pool.acquire()) {
            eventually("the pool follows", () -> pool.servers().size() == 2);
            lease.execute("WORK");
            relay.upBytesPerSecond = 1;
            long began = System.nanoTime();
            assertThrows(
                    TransactionOutcomeUnknownException.class,
                    () -> lease.execute("WORK", Map.of("big", new byte[14 * 1024 * 1024])));
            long took = Duration.ofNanos(System.nanoTime() - began).toMillis();
            // Nothing else ends the call. A busy machine counts late, since a step that took too long counts for
            // nothing.
            assertTrue(took < 30_000, "it was found out after " + took + " ms");
        }
    }

    /** Only what waits in front of the Ping shows that the connection lives. */
    @Test
    void whatIsSentToASilentServerDoesNotKeepItsConnectionAlive() throws Exception {
        try (ScriptedServer.Scenario servers = two("{'WORK': ['(deaf)'], 'MORE': []}", "{}");
                ConnectionPool pool = pool(servers, URL, impatient());
                ExecutorService threads = Executors.newVirtualThreadPerTaskExecutor();
                Connection lease = pool.acquire()) {
            eventually("the pool follows", () -> pool.servers().size() == 2);
            long began = System.nanoTime();
            CompletableFuture<Outcome> work = CompletableFuture.supplyAsync(() -> lease.execute("WORK"), threads);
            List<CompletableFuture<Outcome>> more = new ArrayList<>();
            while (!work.isDone() && Duration.ofNanos(System.nanoTime() - began).toMillis() < 30_000) {
                Thread.sleep(30);
                more.add(CompletableFuture.supplyAsync(() -> lease.execute("MORE"), threads));
            }
            ExecutionException ended = assertThrows(ExecutionException.class, () -> work.get(10, TimeUnit.SECONDS));
            assertInstanceOf(TransactionOutcomeUnknownException.class, ended.getCause());
            long took = Duration.ofNanos(System.nanoTime() - began).toMillis();
            assertTrue(took < 30_000 && more.size() > 5, "it was found out after " + took + " ms");
            for (CompletableFuture<Outcome> each : more) {
                assertThrows(ExecutionException.class, () -> each.get(10, TimeUnit.SECONDS));
            }
        }
    }

    @Test
    void theRowsOfAWriteThatWereCutLeaveItsOutcomeUnknownHoweverLateTheyAreRead() throws Exception {
        try (ScriptedServer.Scenario servers = two("{'CUT': ['schema', 'row', '(close)']}", "{}");
                ConnectionPool pool = pool(servers, URL, options(10_000, 3_000));
                Connection lease = pool.acquire()) {
            Rows late = lease.query("CUT");
            eventually("the connection ended", () -> !lease.isOpen());
            TransactionOutcomeUnknownException unknown =
                    assertThrows(TransactionOutcomeUnknownException.class, late::toList);
            assertNotEquals(new UUID(0, 0), unknown.transactionId());
        }
    }

    @Test
    void aLeaseGivenBackWhileItsCommitIsOnItsWayLeavesTheOutcomeUnknown() throws Exception {
        try (ScriptedServer.Scenario servers = two("{'COMMIT': []}", "{}");
                ConnectionPool pool = pool(servers, URL, options(10_000, 3_000))) {
            Connection lease = pool.acquire();
            Transaction transaction = lease.begin();
            CompletableFuture<Void> commit = CompletableFuture.runAsync(transaction::commit);
            eventually("the COMMIT is on its way", () -> received(servers, "a").contains("COMMIT"));
            lease.close();
            ExecutionException ended = assertThrows(ExecutionException.class, () -> commit.get(20, TimeUnit.SECONDS));
            TransactionOutcomeUnknownException unknown =
                    assertInstanceOf(TransactionOutcomeUnknownException.class, ended.getCause());
            assertEquals(transaction.id(), unknown.transactionId());
        }
    }

    @Test
    void aQuestionWhoseAnswerIsLostIsAskedAgainAndMarksNoWriteAsLost() throws Exception {
        String answers = "{'KNOWN': ['position 7, current', 'done'],"
                + " 'SHOW': [['(close)'], ['(close)'], ['schema of an outcome', 'committed', 'end of rows']]}";
        PoolOptions.Builder options =
                options(10_000, 3_000).staleness(Duration.ofSeconds(30)).reads(Reads.NEAREST);
        try (ScriptedServer.Scenario servers = alone(answers);
                ConnectionPool pool = pool(servers, URL, options)) {
            pool.execute("KNOWN");
            PoolTransactionOutcome outcome = pool.transactionOutcome(ASKED, Duration.ofSeconds(3));
            assertEquals(PoolTransactionOutcome.State.COMMITTED, outcome.state());
            pool.query("ROWS").toList();
            assertEquals("30000", String.valueOf(lastRead(servers).get("maxStalenessMs")));
        }
    }

    @Test
    void aQuestionThatIsNeverAnsweredFailsWithTheTransactionAskedAbout() throws Exception {
        try (ScriptedServer.Scenario servers = two("{'SHOW': ['(close)']}", "{}");
                ConnectionPool pool = pool(servers, URL, options(10_000, 1_000))) {
            long began = System.nanoTime();
            TransactionOutcomeUnknownException unknown = assertThrows(
                    TransactionOutcomeUnknownException.class,
                    () -> pool.transactionOutcome(ASKED, Duration.ofSeconds(3)));
            assertEquals(ASKED, unknown.transactionId());
            long took = Duration.ofNanos(System.nanoTime() - began).toMillis();
            assertTrue(took >= 900 && took < 10_000, "it asked for " + took + " ms");
        }
    }

    @Test
    void aStreamedWriteWhoseAnswerIsLostHasAnUnknownOutcome() throws Exception {
        try (ScriptedServer.Scenario servers = two("{'WORK': ['schema', 'row', '(close)']}", "{}");
                ConnectionPool pool = pool(servers, URL, options(10_000, 3_000))) {
            try (Rows rows = pool.query("WORK")) {
                TransactionOutcomeUnknownException unknown =
                        assertThrows(TransactionOutcomeUnknownException.class, rows::toList);
                assertTrue(!Objects.equals(unknown.transactionId(), new UUID(0, 0)));
            }
            assertEquals(List.of("WORK"), received(servers, "a"));
        }
    }

    @Test
    void aConnectionGivenBackServesACallThatWaitsItsTurnToOpenOne() throws Exception {
        try (ScriptedServer.Scenario servers = two("{}", "{}");
                Relay relay = new Relay(servers.servers.get("a").port())) {
            ConnectionPool pool = pool(
                    servers,
                    "tcp://app:s3cr3t-word@127.0.0.1:" + relay.port() + "/shop",
                    options(10_000, 3_000).maxSize(10));
            try (pool) {
                List<Connection> leases = new ArrayList<>();
                for (int lease = 0; lease < 3; lease++) {
                    leases.add(pool.acquire());
                }
                eventually("the pool follows", () -> pool.servers().size() == 2);
                // From now on a new connection is accepted and hardly gets a byte through.
                relay.upBytesPerSecond = 1;
                List<CompletableFuture<@Nullable Outcome>> calls = new ArrayList<>();
                for (int call = 0; call < 5; call++) {
                    calls.add(CompletableFuture.supplyAsync(() -> pool.execute("WORK")));
                }
                eventually("the calls wait", () -> pool.statistics().pending() == 5);
                relay.upBytesPerSecond = 0;
                for (Connection lease : leases) {
                    lease.close();
                }
                for (CompletableFuture<@Nullable Outcome> call : calls) {
                    call.get(5, TimeUnit.SECONDS);
                }
            }
        }
    }
}
