// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTimeoutPreemptively;
import static org.junit.jupiter.api.Assertions.assertTrue;

import io.mnemic.client.internal.groups.GroupTimers;
import io.mnemic.client.testing.Kit;
import io.mnemic.client.testing.ScriptedServer;
import java.io.IOException;
import java.io.UncheckedIOException;
import java.math.BigDecimal;
import java.time.Duration;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Objects;
import java.util.UUID;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.Future;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicReference;
import java.util.stream.Stream;
import org.jspecify.annotations.Nullable;
import org.junit.jupiter.api.AfterAll;
import org.junit.jupiter.api.BeforeAll;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.Arguments;
import org.junit.jupiter.params.provider.MethodSource;

/**
 * Every scenario of the pinned kit's {@code groups.json}, played to a pool with scripted servers on loopback: what each call
 * gave, what every server received, and that nothing is left of the pool once it is closed.
 */
class GroupScenariosTest {
    /** What a busy machine may add to a call's time; far less than the time to choose a server or to settle. */
    private static final long GRACE_MS = 1_000;

    private static final Map<String, Object> FILE = Kit.load("groups.json");

    /**
     * Another process that holds this one for as many seconds as a line tells it. It runs before the first scenario, since to
     * start it can take longer than the 200 ms by which the kit's pause comes before the end of the time for a Pong.
     */
    private static Process holder;

    @BeforeAll
    static void startHolder() throws IOException {
        holder = new ProcessBuilder(
                        "/bin/sh",
                        "-c",
                        "echo ready; while read -r time; do kill -STOP $0; sleep $time; kill -CONT $0; echo held; done",
                        Long.toString(ProcessHandle.current().pid()))
                .start();
        assertEquals("ready", holder.inputReader().readLine());
    }

    @AfterAll
    static void endHolder() {
        holder.destroy();
    }

    /** How a caller gives up. */
    private enum GivesUp {
        BY_HANDLE,
        BY_INTERRUPT
    }

    static Stream<Arguments> scenarios() {
        String only = System.getProperty("scenario", "");
        return Kit.objects(FILE, "scenarios").stream()
                .filter(scenario -> Kit.string(scenario, "name").contains(only))
                .filter(scenario -> Kit.objects(scenario, "run").stream().noneMatch(GroupScenariosTest::notOffered))
                .flatMap(scenario -> {
                    String name = Kit.string(scenario, "name");
                    boolean givesUp =
                            Kit.objects(scenario, "run").stream().anyMatch(step -> step.containsKey("cancelAfterMs"));
                    return givesUp
                            ? Stream.of(
                                    Arguments.of(name + ", by its handle", scenario, GivesUp.BY_HANDLE),
                                    Arguments.of(name + ", by an interrupt", scenario, GivesUp.BY_INTERRUPT))
                            : Stream.of(Arguments.of(name, scenario, GivesUp.BY_HANDLE));
                });
    }

    /** A pool of this client runs no function without a transaction. */
    private static boolean notOffered(Map<String, Object> step) {
        return step.containsKey("function");
    }

    @ParameterizedTest(name = "{0}")
    @MethodSource("scenarios")
    void plays(String name, Map<String, Object> scenario, GivesUp givesUp) {
        assertTimeoutPreemptively(Duration.ofSeconds(60), () -> play(scenario, givesUp));
    }

    private static void play(Map<String, Object> scenario, GivesUp givesUp) throws Exception {
        try (ScriptedServer.Scenario servers = new ScriptedServer.Scenario(FILE, scenario)) {
            GroupTimers timers = timers(scenario);
            servers.settleMs = timers.settleMs();
            ConnectionPool pool = Mnemic.pool(
                    servers.url(Kit.string(scenario, "url")),
                    PoolOptions.builder()
                            .ownWrites(!Boolean.FALSE.equals(scenario.get("ownWrites")))
                            .timers(timers)
                            .build());
            List<String> differences = new ArrayList<>();
            try (pool) {
                int number = 0;
                AtomicReference<@Nullable UUID> asked = new AtomicReference<>();
                for (Map<String, Object> step : Kit.objects(scenario, "run")) {
                    number++;
                    if (step.containsKey("together")) {
                        together(pool, servers, Kit.objects(step, "together"), givesUp, differences);
                    } else {
                        take(pool, servers, step, givesUp, "step " + number, asked, differences);
                    }
                }
            }
            Map<String, Object> then = Kit.object(scenario, "then");
            if (then.containsKey("received")) {
                compare(servers, then, "received", differences);
            }
            if (then.containsKey("atMost")) {
                Map<String, Object> most = Kit.object(then, "atMost");
                most.forEach((letter, count) -> {
                    int received = servers.servers.get(letter).received.size();
                    if (received > Kit.integer(most, letter)) {
                        differences.add(letter + " received " + received + ", more than " + count);
                    }
                });
            }
            if (then.containsKey("declared")) {
                compare(servers, then, "declared", differences);
            }
            long until = System.nanoTime() + Duration.ofSeconds(2).toNanos();
            while (servers.servers.values().stream().anyMatch(server -> server.open() > 0)
                    && System.nanoTime() < until) {
                Thread.sleep(5);
            }
            servers.servers.forEach((letter, server) -> {
                if (server.open() > 0) {
                    differences.add(server.open() + " connections to " + letter + " are left open");
                }
            });
            if (pool.connections().running() > 0) {
                differences.add(pool.connections().running() + " threads are left running");
            }
            assertEquals(List.of(), differences);
        }
    }

    /** Takes one step and compares what it gave. */
    private static void take(
            ConnectionPool pool,
            ScriptedServer.Scenario servers,
            Map<String, Object> step,
            GivesUp givesUp,
            String name,
            AtomicReference<@Nullable UUID> asked,
            List<String> differences)
            throws InterruptedException {
        Map<String, Object> expected = step.containsKey("then") ? Kit.object(step, "then") : Map.of();
        Map<String, Object> got = new LinkedHashMap<>();
        long took = step(pool, servers, step, expected, givesUp, asked, got);
        for (Map.Entry<String, Object> each : expected.entrySet()) {
            Object found = got.get(each.getKey());
            // Any error is a failure, whichever this client has for it.
            boolean same = each.getValue().equals("failed")
                    ? got.containsKey("failure")
                    : each.getValue().equals(found);
            if (!same) {
                differences.add(name + ", " + each.getKey() + ": " + found + " in place of " + each.getValue() + " "
                        + got.getOrDefault("failure", ""));
            }
        }
        if (step.containsKey("atLeastMs") && took < Kit.integer(step, "atLeastMs")) {
            differences.add(name + " took only " + took + " ms");
        }
        if (step.containsKey("withinMs") && took > Kit.integer(step, "withinMs") + GRACE_MS) {
            differences.add(name + " took " + took + " ms");
        }
    }

    private static void together(
            ConnectionPool pool,
            ScriptedServer.Scenario servers,
            List<Map<String, Object>> steps,
            GivesUp givesUp,
            List<String> differences)
            throws Exception {
        List<String> found = new CopyOnWriteArrayList<>();
        try (ExecutorService threads = Executors.newVirtualThreadPerTaskExecutor()) {
            List<Future<?>> running = new ArrayList<>();
            for (Map<String, Object> step : steps) {
                String name = "step " + (running.size() + 1) + " of those together";
                running.add(threads.submit(() -> {
                    take(pool, servers, step, givesUp, name, new AtomicReference<>(), found);
                    return null;
                }));
            }
            for (Future<?> each : running) {
                each.get();
            }
        }
        differences.addAll(found);
    }

    /** Holds this whole process, the scripted servers too, until {@link #holder} lets it go on. */
    private static void standStill(int millis) {
        try {
            holder.outputWriter().write(BigDecimal.valueOf(millis, 3).toPlainString() + '\n');
            holder.outputWriter().flush();
            assertEquals("held", holder.inputReader().readLine());
        } catch (IOException none) {
            throw new UncheckedIOException(none);
        }
    }

    /**
     * The kit's times. A scenario that bounds no time and does not end because one is over has an application's own to choose
     * a server and to settle, which are only limits there and which a busy machine does not reach.
     */
    private static GroupTimers timers(Map<String, Object> scenario) {
        GroupTimers kit = kitTimers(scenario);
        boolean testsATime = scenario.containsKey("times")
                || Kit.objects(scenario, "run").stream()
                        .flatMap(step ->
                                step.containsKey("together") ? Kit.objects(step, "together").stream() : Stream.of(step))
                        .anyMatch(step -> step.containsKey("withinMs")
                                || step.containsKey("atLeastMs")
                                || endsByATime(step.get("then")));
        return testsATime ? kit : kit.with(GroupTimers.STANDARD.selectMs(), GroupTimers.STANDARD.settleMs());
    }

    private static boolean endsByATime(@Nullable Object then) {
        return then instanceof Map<?, ?> expected
                && expected.get("outcome") instanceof String outcome
                && (outcome.equals("unknown") || outcome.startsWith("NO_") || outcome.startsWith("Transient/"));
    }

    private static GroupTimers kitTimers(Map<String, Object> scenario) {
        Map<String, Object> times = new HashMap<>(Kit.object(FILE, "times"));
        if (scenario.containsKey("times")) {
            times.putAll(Kit.object(scenario, "times"));
        }
        return new GroupTimers(
                Kit.integer(times, "heartbeatMs"),
                Kit.integer(times, "pongMs"),
                Kit.integer(times, "shortPongMs"),
                Kit.integer(times, "checkMs"),
                Kit.integer(times, "signInMs"),
                Kit.integer(times, "checkGapMs"),
                Kit.integer(times, "downFirstMs"),
                Kit.integer(times, "downMostMs"),
                Kit.integer(times, "refusedMs"),
                Kit.integer(times, "selectMs"),
                Kit.integer(times, "settleMs"),
                GroupTimers.STANDARD.latencyWindowMs(),
                GroupTimers.STANDARD.staleFloorMs());
    }

    private static void compare(
            ScriptedServer.Scenario servers, Map<String, Object> then, String what, List<String> differences) {
        Map<String, Object> expected = Kit.object(then, what);
        expected.forEach((letters, wanted) -> {
            List<Object> found = new ArrayList<>();
            for (String letter : letters.split(" or ", -1)) {
                ScriptedServer server = servers.servers.get(letter);
                found.addAll(what.equals("received") ? server.received : server.declaredReads());
            }
            if (!found.equals(wanted)) {
                differences.add(letters + " " + what + " " + found + " in place of " + wanted);
            }
        });
    }

    /** Takes one step and notes what it gave; how long it took, in milliseconds. */
    private static long step(
            ConnectionPool pool,
            ScriptedServer.Scenario servers,
            Map<String, Object> step,
            Map<String, Object> expected,
            GivesUp givesUp,
            AtomicReference<@Nullable UUID> asked,
            Map<String, Object> got)
            throws InterruptedException {
        long started = System.nanoTime();
        if (step.containsKey("change")) {
            servers.change(Kit.object(step, "change"));
        } else if (step.containsKey("leads")) {
            servers.lead(Kit.object(step, "leads"));
        } else {
            Thread during = null;
            if (step.containsKey("during")) {
                Map<String, Object> meanwhile = Kit.object(step, "during");
                during = Thread.startVirtualThread(() -> {
                    pause(Kit.integer(meanwhile, "afterMs"));
                    if (meanwhile.containsKey("standStillMs")) {
                        standStill(Kit.integer(meanwhile, "standStillMs"));
                    } else {
                        servers.change(Kit.object(meanwhile, "change"));
                    }
                });
            }
            CancelHandle handle = new CancelHandle();
            Thread giver = null;
            if (step.containsKey("cancelAfterMs")) {
                Thread caller = Thread.currentThread();
                giver = Thread.startVirtualThread(() -> {
                    pause(Kit.integer(step, "cancelAfterMs"));
                    if (givesUp == GivesUp.BY_HANDLE) {
                        handle.cancel();
                    } else {
                        caller.interrupt();
                    }
                });
            }
            call(pool, step, handle, asked, got);
            if (giver != null) {
                assertEquals(givesUp == GivesUp.BY_INTERRUPT, Thread.interrupted(), "the interrupt flag is kept");
                giver.join();
            }
            if (during != null) {
                during.join();
            }
        }
        long took = Duration.ofNanos(System.nanoTime() - started).toMillis();
        if (step.containsKey("during") && Kit.object(step, "during").containsKey("standStillMs")) {
            int least = Kit.integer(Kit.object(step, "during"), "standStillMs");
            assertTrue(took >= least, "the process stood still, but the step took " + took + " ms");
        }
        if (expected.containsKey("position")) {
            got.put("position", pool.position().orElse(null));
        }
        if (expected.containsKey("writable")) {
            long until = System.nanoTime() + Duration.ofSeconds(1).toNanos();
            while (!expected.get("writable").equals(writable(pool)) && System.nanoTime() < until) {
                Thread.sleep(5);
            }
            got.put("writable", writable(pool));
        }
        return took;
    }

    private static void pause(long millis) {
        try {
            Thread.sleep(millis);
        } catch (InterruptedException interruption) {
            Thread.currentThread().interrupt();
        }
    }

    private static @Nullable String writable(ConnectionPool pool) {
        return pool.servers().stream()
                .filter(PoolServer::takesWrites)
                .map(PoolServer::id)
                .findFirst()
                .orElse(null);
    }

    private static void call(
            ConnectionPool pool,
            Map<String, Object> step,
            CancelHandle handle,
            AtomicReference<@Nullable UUID> asked,
            Map<String, Object> got) {
        AtomicInteger counted = new AtomicInteger();
        String outcome = "success";
        try {
            if (step.containsKey("transaction")) {
                pool.runTransaction(transaction -> {
                    counted.incrementAndGet();
                    for (Object statement : (List<?>) step.get("transaction")) {
                        transaction.execute(Statement.of((String) statement), options(step, handle));
                    }
                    return null;
                });
            } else if (step.containsKey("execute")) {
                Map<String, Object> parameters = step.containsKey("parameterBytes")
                        ? Map.of("Big", new byte[Kit.integer(step, "parameterBytes")])
                        : Map.of();
                pool.execute(Statement.of(Kit.string(step, "execute"), parameters), options(step, handle));
            } else if (step.containsKey("batch")) {
                List<Statement> statements = ((List<?>) step.get("batch"))
                        .stream().map(text -> Statement.of((String) text)).toList();
                pool.batch(statements, BatchOptions.none().cancelHandle(handle));
            } else if (step.containsKey("lease")) {
                try (Connection lease = pool.acquire()) {
                    for (Object statement : (List<?>) step.get("lease")) {
                        lease.execute((String) statement);
                    }
                }
            } else if (step.containsKey("transactionOutcome")) {
                PoolTransactionOutcome answer = pool.transactionOutcome(
                        Objects.requireNonNull(asked.get(), "no outcome is unknown"),
                        Duration.ofMillis(Kit.integer(Kit.object(step, "transactionOutcome"), "ageMs")));
                got.put("answer", answer.state().name().toLowerCase(Locale.ROOT).replace('_', '-'));
            } else {
                try (Rows rows = pool.query(Statement.of(Kit.string(step, "query")), options(step, handle))) {
                    for (Row row : rows) {
                        assertEquals(1, row.size());
                        int taken = counted.incrementAndGet();
                        if (taken == 1 && step.containsKey("pauseMs")) {
                            pause(Kit.integer(step, "pauseMs"));
                        }
                        if (step.containsKey("leaveAfterRows") && taken == Kit.integer(step, "leaveAfterRows")) {
                            break;
                        }
                    }
                }
            }
        } catch (RuntimeException failure) {
            outcome = outcome(failure);
            got.put("failure", failure.toString());
            if (failure instanceof TransactionOutcomeUnknownException unknown) {
                asked.set(unknown.transactionId());
            }
        }
        got.put("outcome", outcome);
        got.put(step.containsKey("transaction") ? "runs" : "rows", BigDecimal.valueOf(counted.get()));
    }

    private static RequestOptions options(Map<String, Object> step, CancelHandle handle) {
        RequestOptions.Builder options = RequestOptions.builder();
        if (step.containsKey("cancelAfterMs")) {
            options.cancelHandle(handle);
        }
        if (step.containsKey("read")) {
            Map<String, Object> read = Kit.object(step, "read");
            options.reads(Objects.requireNonNull(Reads.ofText(Kit.string(read, "reads"))));
            if (read.containsKey("stalenessMs")) {
                options.staleness(Duration.ofMillis(Kit.integer(read, "stalenessMs")));
            }
            if (read.containsKey("after")) {
                options.after(Kit.string(read, "after"));
            }
        }
        return options.build();
    }

    private static String outcome(RuntimeException failure) {
        return switch (failure) {
            case TransactionOutcomeUnknownException unknown -> "unknown";
            case NoServerException none -> none.code();
            case ServerException answered -> answered.errorClass().mqlName() + "/" + answered.code();
            case CancelledException cancelled -> "cancelled";
            case ConnectionException lost -> "connection";
            case IllegalArgumentException refused -> "refused";
            default -> failure.toString();
        };
    }
}
