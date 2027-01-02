// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.internal.groups.GroupTimers;
import io.mnemic.client.testing.FakeEngine;
import io.mnemic.client.testing.FakeServer;
import io.mnemic.client.testing.Json;
import io.mnemic.client.testing.Kit;
import io.mnemic.client.testing.ScriptedServer;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.UUID;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.function.BooleanSupplier;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.Timeout;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.ValueSource;

/** A pool, a lease and a single connection with several servers, where the kit's scenarios do not look. */
@Timeout(60)
class SeveralServersTest {
    private static final Map<String, Object> FILE = Kit.load("groups.json");

    static final String WRITES = "{'epoch': 7, 'flags': ['writes', 'reads', 'staleReads', 'outcomes']}";
    static final String READS = "{'epoch': 7, 'flags': ['reads', 'staleReads'], 'writable': 'a'}";

    /** Servers {@code a}, which takes writes, and {@code b}, which only reads, each with answers of its own. */
    static ScriptedServer.Scenario two(String answersOfA, String answersOfB) throws Exception {
        return servers("{'a': {'tells': " + WRITES + ", 'answers': " + answersOfA + "}, 'b': {'tells': " + READS
                + ", 'answers': " + answersOfB + "}}");
    }

    static ScriptedServer.Scenario servers(String servers) throws Exception {
        return new ScriptedServer.Scenario(FILE, object("{'servers': " + servers + "}"));
    }

    @SuppressWarnings("unchecked")
    static Map<String, Object> object(String json) {
        return (Map<String, Object>) Json.parse(json.replace('\'', '"'));
    }

    static PoolOptions.Builder options(long selectMs, long settleMs) {
        return PoolOptions.builder().timers(GroupTimers.STANDARD.with(selectMs, settleMs));
    }

    static ConnectionPool pool(ScriptedServer.Scenario servers, String url, PoolOptions.Builder options) {
        PoolOptions built = options.build();
        servers.settleMs = built.settleTimeout().toMillis();
        return Mnemic.pool(servers.url(url), built);
    }

    static void eventually(String what, BooleanSupplier holds) throws InterruptedException {
        long until = System.nanoTime() + Duration.ofSeconds(10).toNanos();
        while (!holds.getAsBoolean()) {
            assertTrue(System.nanoTime() < until, what);
            Thread.sleep(5);
        }
    }

    static List<String> received(ScriptedServer.Scenario servers, String letter) {
        return servers.servers.get(letter).received;
    }

    static final String URL = "tcp://app:s3cr3t-word@{a}/shop";
    static final String BOTH = "tcp://app:s3cr3t-word@{a},{b}/shop";

    // Choosing

    @Test
    void aFullPoolFailsAsExhaustedWhenTheTimeToChooseAServerEndsInItsLine() throws Exception {
        try (ScriptedServer.Scenario servers = two("{}", "{}");
                ConnectionPool pool =
                        pool(servers, URL, options(300, 3_000).maxSize(1).acquireTimeout(Duration.ofSeconds(30)));
                Connection lease = pool.acquire()) {
            long started = System.nanoTime();
            PoolExhaustedException full = assertThrows(PoolExhaustedException.class, pool::acquire);
            long took = Duration.ofNanos(System.nanoTime() - started).toMillis();
            assertTrue(took >= 250 && took < 20_000, "it took " + took + " ms");
            assertTrue(full.getMessage().contains("127.0.0.1:"), full.getMessage());
            assertEquals("done", outcome(() -> lease.execute("WORK")));
        }
    }

    @Test
    void aFullPoolFailsAsExhaustedWhenItsOwnTimeoutEndsFirst() throws Exception {
        try (ScriptedServer.Scenario servers = two("{}", "{}");
                ConnectionPool pool =
                        pool(servers, URL, options(20_000, 3_000).maxSize(1).acquireTimeout(Duration.ofMillis(200)));
                Connection lease = pool.acquire()) {
            long started = System.nanoTime();
            assertThrows(PoolExhaustedException.class, pool::acquire);
            assertTrue(Duration.ofNanos(System.nanoTime() - started).toMillis() < 15_000);
            assertTrue(lease.isOpen());
        }
    }

    @Test
    void aCallInTheLineOfAFullPoolGetsTheConnectionGivenBack() throws Exception {
        try (ScriptedServer.Scenario servers = two("{}", "{}");
                ConnectionPool pool = pool(servers, URL, options(10_000, 3_000).maxSize(1))) {
            Connection lease = pool.acquire();
            CompletableFuture<Outcome> waiting = CompletableFuture.supplyAsync(() -> pool.execute("WORK"));
            eventually("the call waits", () -> pool.statistics().pending() == 1);
            lease.close();
            assertEquals(Outcome.Kind.DONE, waiting.get(20, TimeUnit.SECONDS).kind());
            assertEquals(List.of("WORK"), received(servers, "a"));
        }
    }

    @Test
    void aLeaseForReadsHoldsAServerThatOnlyReadsAndDeclaresItsQueries() throws Exception {
        try (ScriptedServer.Scenario servers = two("{}", "{}");
                ConnectionPool pool = pool(servers, URL, options(10_000, 3_000))) {
            RequestOptions stale = RequestOptions.builder()
                    .reads(Reads.READ_ONLY)
                    .staleness(Duration.ofSeconds(5))
                    .build();
            try (Connection lease = pool.acquireRead(stale)) {
                assertEquals(1, lease.query("ROWS").toList().size());
            }
            try (Connection lease = pool.acquire()) {
                lease.execute("WORK");
                assertEquals(1, lease.query("ROWS").toList().size());
            }
            assertEquals(List.of("ROWS"), received(servers, "b"));
            assertEquals(List.of("WORK", "ROWS"), received(servers, "a"));
            Map<?, ?> bounds = assertInstanceOf(
                    Map.class, servers.servers.get("b").declaredReads().getFirst());
            assertEquals("5000", String.valueOf(bounds.get("maxStalenessMs")));
            assertNull(servers.servers.get("a").declaredReads().getLast());
        }
    }

    @Test
    void whatRunsOnALeaseIsNeverSentAgain() throws Exception {
        try (ScriptedServer.Scenario servers = two("{'ROWS': ['(close)']}", "{}");
                ConnectionPool pool = pool(servers, URL, options(10_000, 3_000));
                Connection lease = pool.acquire()) {
            assertThrows(TransactionOutcomeUnknownException.class, () -> lease.query("ROWS"));
            assertEquals(List.of("ROWS"), received(servers, "a"));
            assertEquals(List.of(), received(servers, "b"));
        }
    }

    @Test
    void theOptionsAndTheUrlMayNotContradictEachOther() {
        assertThrows(
                IllegalArgumentException.class,
                () -> Mnemic.pool(
                        "tcp://h1/shop?reads=nearest",
                        options(1, 1).reads(Reads.READ_ONLY).build()));
        assertThrows(
                IllegalArgumentException.class,
                () -> Mnemic.pool(
                        "tcp://h1,h2/shop",
                        options(1, 1).addresses(List.of("h1", "h3")).build()));
        assertThrows(
                IllegalArgumentException.class,
                () -> Mnemic.pool("tcp://h1,h2/shop", options(1, 1).direct(true).build()));
        ConnectionPool pool = Mnemic.pool(
                "tcp://h1/shop?reads=nearest",
                options(1, 1)
                        .reads(Reads.NEAREST)
                        .addresses(List.of("h1", "h2:5151"))
                        .build());
        try (pool) {
            assertEquals(
                    List.of("h1:5150", "h2:5151"),
                    pool.servers().stream().map(PoolServer::address).toList());
        }
    }

    // Sent again

    @Test
    void aBatchThatFailedBeforeItsCommitIsSentAgain() throws Exception {
        String change = "[{'change': {'b': {'epoch': 8, 'flags': ['writes']}}}, '(close)']";
        try (ScriptedServer.Scenario servers = two("{'INSERT': " + change + "}", "{}");
                ConnectionPool pool = pool(servers, URL, options(10_000, 3_000))) {
            assertEquals(1, pool.batch(List.of(Statement.of("INSERT"))).size());
            assertEquals(List.of("BEGIN", "INSERT"), received(servers, "a"));
            assertEquals(List.of("BEGIN", "INSERT", "COMMIT"), received(servers, "b"));
        }
    }

    @Test
    void aBatchWhoseCommitWasNotAnsweredHasAnUnknownOutcomeAndIsNotSentAgain() throws Exception {
        String change = "[{'change': {'b': {'epoch': 8, 'flags': ['writes']}}}, '(close)']";
        try (ScriptedServer.Scenario servers = two("{'COMMIT': " + change + "}", "{}");
                ConnectionPool pool = pool(servers, URL, options(10_000, 3_000))) {
            TransactionOutcomeUnknownException unknown = assertThrows(
                    TransactionOutcomeUnknownException.class, () -> pool.batch(List.of(Statement.of("WORK"))));
            assertEquals(
                    "0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13",
                    unknown.transactionId().toString());
            assertEquals(List.of(), received(servers, "b"));
        }
    }

    @Test
    void anInterruptWhileACommitRunsLeavesItsOutcomeInDoubtAndKeepsTheFlag() throws Exception {
        try (ScriptedServer.Scenario servers = two("{'COMMIT': [{'waitMs': 30000}]}", "{}");
                ConnectionPool pool = pool(
                        servers,
                        URL,
                        options(10_000, 10_000)
                                .connection(ConnectionOptions.builder()
                                        .cancellationGrace(Duration.ofMillis(100))
                                        .build()))) {
            Thread caller = Thread.currentThread();
            Thread giver = Thread.startVirtualThread(() -> {
                try {
                    eventually(
                            "the COMMIT arrived", () -> received(servers, "a").contains("COMMIT"));
                    caller.interrupt();
                } catch (InterruptedException over) {
                    Thread.currentThread().interrupt();
                }
            });
            long started = System.nanoTime();
            assertThrows(
                    TransactionOutcomeUnknownException.class,
                    () -> pool.runTransaction(transaction -> transaction.execute("WORK")));
            assertTrue(Thread.interrupted(), "the interrupt flag is kept");
            assertTrue(Duration.ofNanos(System.nanoTime() - started).toMillis() < 9_000, "it settled no longer");
            giver.join();
            assertFalse(received(servers, "a").contains("SHOW"));
        }
    }

    // Asking

    @Test
    void theApplicationAsksWhatBecameOfATransaction() throws Exception {
        String committed = "{'SHOW': ['schema of an outcome', 'committed', 'end of rows']}";
        UUID transaction = UUID.fromString("0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13");
        try (ScriptedServer.Scenario servers = two(committed, "{}");
                ConnectionPool pool = pool(servers, URL, options(10_000, 3_000))) {
            PoolTransactionOutcome outcome = pool.transactionOutcome(transaction, Duration.ofSeconds(90));
            assertEquals(PoolTransactionOutcome.State.COMMITTED, outcome.state());
            assertEquals("00000000-0000-4000-8000-000000000001:42:shop", outcome.position());
        }
        String unknown = "{'SHOW': ['schema of an outcome', 'unknown', 'end of rows']}";
        try (ScriptedServer.Scenario servers = two(unknown, "{}");
                ConnectionPool pool = pool(servers, URL, options(10_000, 3_000))) {
            PoolTransactionOutcome outcome = pool.transactionOutcome(transaction, Duration.ofSeconds(90));
            assertEquals(PoolTransactionOutcome.State.UNKNOWN, outcome.state());
            assertNull(outcome.position());
        }
        try (ScriptedServer.Scenario servers = two(committed, "{}");
                ConnectionPool pool = pool(servers, URL, options(10_000, 3_000))) {
            // Without an age, or with one past a day, the question gives none, which the scripted server refuses.
            assertThrows(ServerException.class, () -> pool.transactionOutcome(transaction, null));
            assertThrows(ServerException.class, () -> pool.transactionOutcome(transaction, Duration.ofDays(1)));
            assertThrows(
                    IllegalArgumentException.class, () -> pool.transactionOutcome(transaction, Duration.ofSeconds(-1)));
        }
    }

    @Test
    void anAnswerNamesItsPositionAndThePoolTheHighest() throws Exception {
        String rows = "{'ROWS': ['schema', 'row', 'position 9, current', 'end of rows']}";
        try (ScriptedServer.Scenario servers = two(rows, "{}");
                ConnectionPool pool = pool(servers, URL, options(10_000, 3_000))) {
            String position = "00000000-0000-4000-8000-000000000001:9:shop";
            assertEquals(position, pool.execute("ROWS").position().orElseThrow());
            Rows streamed = pool.query("ROWS");
            assertEquals(1, streamed.toList().size());
            assertEquals(position, streamed.position().orElseThrow());
            assertEquals(position, pool.position().orElseThrow());
        }
    }

    // What the application sees

    /** What a listener throws is its own matter: the next view comes all the same. */
    @ParameterizedTest
    @ValueSource(booleans = {false, true})
    void theApplicationIsToldOfTheServersOneViewAfterAnother(boolean error) throws Exception {
        List<List<PoolServer>> views = new CopyOnWriteArrayList<>();
        List<Thread> threads = new CopyOnWriteArrayList<>();
        try (ScriptedServer.Scenario servers = two("{}", "{}");
                ConnectionPool pool = pool(servers, URL, options(10_000, 3_000).onServersChanged(view -> {
                    views.add(view);
                    threads.add(Thread.currentThread());
                    if (error) {
                        throw new AssertionError("a listener that fails");
                    }
                    throw new IllegalStateException("a listener that fails");
                }))) {
            pool.execute("WORK");
            eventually(
                    "both servers are up",
                    () -> !views.isEmpty()
                            && views.getLast().stream()
                                            .filter(server -> server.state() == PoolServer.State.UP)
                                            .count()
                                    == 2);
            servers.change(object("{'b': {'epoch': 8, 'flags': ['writes', 'reads']}}"));
            eventually(
                    "b takes writes",
                    () -> views.getLast().stream()
                            .anyMatch(server -> "b".equals(server.id())
                                    && server.takesWrites()
                                    && Long.valueOf(8).equals(server.epoch())));
            pool.execute("WORK");
            assertEquals(List.of("WORK"), received(servers, "b"));
            assertFalse(threads.contains(Thread.currentThread()));
            eventually(
                    "each server's round trip is measured",
                    () -> pool.servers().stream().allMatch(server -> server.roundTrip() != null));
        }
    }

    @Test
    void aCallThatFindsNoServerSaysWhichThereAreAndWhy() throws Exception {
        try (ScriptedServer.Scenario servers =
                        servers("{'a': {'tells': {'epoch': 7, 'flags': ['reads']}}, 'b': {'dead': true}}");
                ConnectionPool pool = pool(servers, URL, options(300, 3_000))) {
            NoServerException none = assertThrows(NoServerException.class, () -> pool.execute("WORK"));
            assertEquals(NoServerException.NO_WRITABLE_SERVER, none.code());
            assertTrue(none.isRetryable());
            assertTrue(none.waited().toMillis() >= 250, none.waited().toString());
            assertEquals(2, none.servers().size());
            assertTrue(none.getMessage().contains("Nothing was sent."), none.getMessage());
            assertTrue(
                    none.servers().stream().anyMatch(server -> server.lastFailure() != null),
                    none.servers().toString());
        }
    }

    @Test
    void noPasswordShowsAnywhere() throws Exception {
        List<Object> shown = new ArrayList<>();
        try (ScriptedServer.Scenario servers = servers("{'a': {'tells': {'epoch': 7, 'flags': ['reads']}},"
                + " 'b': {'refuses': {'watch': 'User/AUTHENTICATION_FAILED'}}}")) {
            PoolOptions options = options(300, 3_000)
                    .connection(ConnectionOptions.builder()
                            .credentials("app", "s3cr3t-word")
                            .build())
                    .build();
            shown.add(options);
            try (ConnectionPool pool = Mnemic.pool(servers.url("tcp://app:s3cr3t-word@{a},{b}/shop"), options)) {
                NoServerException none = assertThrows(NoServerException.class, () -> pool.execute("WORK"));
                for (Throwable each = none; each != null; each = each.getCause()) {
                    shown.add(each);
                }
                shown.add(pool);
                shown.add(pool.servers());
                shown.add(pool.connections().settings());
                try (Connection lease = pool.acquireRead(
                        RequestOptions.builder().reads(Reads.NEAREST).build())) {
                    shown.add(lease);
                }
            }
        }
        for (Object each : shown) {
            assertFalse(String.valueOf(each).contains("s3cr3t"), () -> String.valueOf(each));
        }
    }

    // Closing

    @Test
    void closingEndsWhoWaitsAndLeavesNothingBehind() throws Exception {
        try (ScriptedServer.Scenario servers =
                servers("{'a': {'silent': true}, 'b': {'tells': {'epoch': 7, 'flags': ['reads']}},"
                        + " 'c': {'silent': true}}")) {
            ConnectionPool pool = pool(servers, "tcp://app:secret@{a},{b},{c}/shop", options(30_000, 3_000));
            CompletableFuture<Outcome> waiting = CompletableFuture.supplyAsync(() -> pool.execute("WORK"));
            eventually(
                    "b answered",
                    () -> pool.servers().stream().anyMatch(server -> server.state() == PoolServer.State.UP));
            long started = System.nanoTime();
            pool.close();
            assertTrue(Duration.ofNanos(System.nanoTime() - started).toMillis() < 4_000, "closing waits for nobody");
            ExecutionException failed = assertThrows(ExecutionException.class, () -> waiting.get(10, TimeUnit.SECONDS));
            assertInstanceOf(IllegalStateException.class, failed.getCause());
            assertEquals(0, pool.connections().running());
            eventually(
                    "every connection closed",
                    () -> servers.servers.values().stream().allMatch(server -> server.open() == 0));
            assertThrows(IllegalStateException.class, () -> pool.execute("WORK"));
        }
    }

    @Test
    void closingThePoolLeavesALeaseItsTimeAlsoWhileItsServerIsProbed() throws Exception {
        try (ScriptedServer.Scenario servers =
                two("{'ROWS': [{'waitMs': 1500}, 'schema', 'row', 'end of rows']}", "{}")) {
            // A heartbeat of 200 ms probes the connection that awaits its answer, whose Pong comes before its rows.
            ConnectionPool pool = pool(servers, URL, options(10_000, 3_000));
            CompletableFuture<Integer> rows = CompletableFuture.supplyAsync(
                    () -> pool.execute("ROWS").rows().size());
            eventually("the statement arrived", () -> received(servers, "a").contains("ROWS"));
            pool.close(Duration.ofSeconds(20));
            assertEquals(1, rows.get(20, TimeUnit.SECONDS));
        }
    }

    @Test
    void theConnectionsToEachServerAreObservedByThemselves() throws Exception {
        Map<Integer, Instrumentation.PoolInfo> pools = new ConcurrentHashMap<>();
        Map<Integer, AtomicInteger> used = new ConcurrentHashMap<>();
        AtomicInteger closed = new AtomicInteger();
        Instrumentation observer = new Instrumentation() {
            @Override
            public Operation startOperation(OperationInfo operation) {
                return failure -> {};
            }

            @Override
            public PoolInstruments startPool(PoolInfo pool) {
                pools.put(pool.serverPort(), pool);
                return new PoolInstruments() {
                    @Override
                    public void connectionCreated(Duration took) {}

                    @Override
                    public void acquireWaited(Duration waited) {}

                    @Override
                    public void connectionUsed(Duration held) {
                        used.computeIfAbsent(pool.serverPort(), port -> new AtomicInteger())
                                .incrementAndGet();
                    }

                    @Override
                    public void acquireTimedOut() {}

                    @Override
                    public void close() {
                        closed.incrementAndGet();
                    }
                };
            }
        };
        try (ScriptedServer.Scenario servers = two("{}", "{}")) {
            int a = servers.servers.get("a").port();
            int b = servers.servers.get("b").port();
            PoolOptions.Builder options = options(10_000, 3_000)
                    .connection(ConnectionOptions.builder()
                            .instrumentation(observer)
                            .build());
            try (ConnectionPool pool = pool(servers, URL, options)) {
                assertEquals(Set.of(a), pools.keySet());
                pool.execute("WORK");
                RequestOptions elsewhere =
                        RequestOptions.builder().reads(Reads.READ_ONLY).build();
                pool.query(Statement.of("ROWS"), elsewhere).toList();
                assertEquals(Set.of(a, b), pools.keySet());
                assertEquals("127.0.0.1:" + b + "/shop", pools.get(b).name());
                assertEquals(1, used.get(a).get());
                assertEquals(1, used.get(b).get());
                assertEquals(1, pools.get(a).counts().get().idle());
                assertEquals(1, pools.get(b).counts().get().idle());
            }
            assertEquals(2, closed.get());
        }
    }

    @Test
    void whatAPoolTellsOfItsChoicesNamesNoServer() throws Exception {
        List<String> told = new CopyOnWriteArrayList<>();
        Instrumentation observer = new Quiet() {
            @Override
            public ServerGroupInstruments startServerGroup() {
                return new ServerGroupInstruments() {
                    @Override
                    public void serverWaited(Duration time, boolean read, boolean found) {
                        assertFalse(time.isNegative());
                        assertTrue(found || time.toMillis() >= 300, () -> "it waited " + time);
                        told.add((read ? "read" : "write") + (found ? "" : " NoServer"));
                    }

                    @Override
                    public void callMoved() {
                        told.add("moved");
                    }

                    @Override
                    public void writableServerChanged() {
                        told.add("changed");
                    }

                    @Override
                    public void outcomeUnknown() {
                        told.add("unknown");
                    }
                };
            }
        };
        ConnectionOptions connection =
                ConnectionOptions.builder().instrumentation(observer).build();
        String taken = "[{'change': {'b': {'epoch': 8, 'flags': ['writes', 'reads']}}},"
                + " {'push': {'epoch': 8, 'flags': ['reads'], 'writable': 'b'}}, 'Transient/BUSY, nothing in doubt']";
        try (ScriptedServer.Scenario servers =
                two("{'WORK': " + taken + "}", "{'MORE': ['(close)'], 'ROWS': ['schema', 'row', '(close)']}")) {
            try (ConnectionPool pool =
                    pool(servers, BOTH, options(10_000, 3_000).connection(connection))) {
                pool.execute("WORK");
                eventually("the change was told", () -> told.contains("changed"));
                assertEquals(List.of("changed", "moved", "write", "write"), sorted(told));
                told.clear();

                assertThrows(TransactionOutcomeUnknownException.class, () -> pool.execute("MORE"));
                assertEquals(List.of("unknown", "write"), sorted(told));
                told.clear();

                try (Rows rows = pool.query(Statement.of("ROWS"))) {
                    assertThrows(TransactionOutcomeUnknownException.class, rows::toList);
                }
                assertEquals(List.of("unknown", "write"), sorted(told));
                told.clear();

                pool.query(
                                Statement.of("ROWS"),
                                RequestOptions.builder().reads(Reads.READ_ONLY).build())
                        .close();
                assertEquals(List.of("read"), sorted(told));
                told.clear();
            }
            String readers =
                    "{'b': {'tells': {'epoch': 7, 'flags': ['reads']}}, 'a': {'tells': {'epoch': 7, 'flags': []}}}";
            try (ScriptedServer.Scenario none = servers(readers);
                    ConnectionPool pool = pool(none, BOTH, options(300, 3_000).connection(connection))) {
                assertThrows(NoServerException.class, () -> pool.execute("WORK"));
                assertEquals(List.of("write NoServer"), told);
                told.clear();
            }
            // One server that belongs to no group.
            try (FakeServer one = new FakeServer(new FakeEngine());
                    ConnectionPool pool = Mnemic.pool(
                            one.url("shop"),
                            PoolOptions.builder().connection(connection).build())) {
                pool.execute("INSERT INTO [S].[T] ([Id]: 1)");
                assertEquals(List.of(), told);
            }
        }
    }

    private static List<String> sorted(List<String> told) {
        return told.stream().sorted().toList();
    }

    /** An instrumentation that observes nothing. */
    static class Quiet implements Instrumentation {
        @Override
        public Operation startOperation(OperationInfo operation) {
            return failure -> {};
        }

        @Override
        public PoolInstruments startPool(PoolInfo pool) {
            return new PoolInstruments() {
                @Override
                public void connectionCreated(Duration took) {}

                @Override
                public void acquireWaited(Duration waited) {}

                @Override
                public void connectionUsed(Duration held) {}

                @Override
                public void acquireTimedOut() {}

                @Override
                public void close() {}
            };
        }
    }

    // A single connection

    @Test
    void aSingleConnectionChoosesTheServerThatFitsAndStaysOnIt() throws Exception {
        try (ScriptedServer.Scenario servers = two("{}", "{}")) {
            try (Connection writable = Mnemic.connect(servers.url("tcp://app:secret@{b}/shop"))) {
                writable.execute("WORK");
                writable.query("ROWS").toList();
                assertEquals(List.of("WORK", "ROWS"), received(servers, "a"));
                eventually(
                        "only the connection chosen is left",
                        () -> servers.servers.values().stream()
                                        .mapToLong(ScriptedServer::open)
                                        .sum()
                                == 1);
                servers.change(object("{'b': {'epoch': 8, 'flags': ['writes', 'reads']}}"));
                servers.change(object("{'a': {'epoch': 8, 'flags': ['reads', 'staleReads'], 'writable': 'b'}}"));
                writable.execute("WORK");
                assertEquals(3, received(servers, "a").size());
            }
            try (Connection reader =
                    Mnemic.connect(servers.url("tcp://app:secret@{a},{b}/shop?reads=read-only&staleness=5s"))) {
                reader.query("ROWS").toList();
                assertEquals(4, received(servers, "a").size());
                Map<?, ?> bounds = assertInstanceOf(
                        Map.class, servers.servers.get("a").declaredReads().getLast());
                assertEquals("5000", String.valueOf(bounds.get("maxStalenessMs")));
            }
        }
    }

    @Test
    void aSingleConnectionToAServerWithoutAGroupIsTheOneItOpened() throws Exception {
        try (ScriptedServer.Scenario servers = servers("{'a': {}}");
                Connection connection = Mnemic.connect(servers.url("tcp://app:secret@{a}/shop"))) {
            connection.query("ROWS").toList();
            assertEquals(1, servers.servers.get("a").open());
            assertNull(servers.servers.get("a").declaredReads().getFirst());
        }
    }

    private static String outcome(Runnable work) {
        try {
            work.run();
            return "done";
        } catch (RuntimeException failure) {
            return failure.toString();
        }
    }
}
