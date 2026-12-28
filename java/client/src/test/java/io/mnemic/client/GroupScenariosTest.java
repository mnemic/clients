// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTimeoutPreemptively;

import io.mnemic.client.internal.groups.GroupTimers;
import io.mnemic.client.testing.Kit;
import io.mnemic.client.testing.ScriptedServer;
import java.math.BigDecimal;
import java.time.Duration;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.stream.Stream;
import org.jspecify.annotations.Nullable;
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

    /** How a caller gives up. */
    private enum GivesUp {
        BY_HANDLE,
        BY_INTERRUPT
    }

    static Stream<Arguments> scenarios() {
        String only = System.getProperty("scenario", "");
        return Kit.objects(FILE, "scenarios").stream()
                .filter(scenario -> Kit.string(scenario, "name").contains(only))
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

    @ParameterizedTest(name = "{0}")
    @MethodSource("scenarios")
    void plays(String name, Map<String, Object> scenario, GivesUp givesUp) {
        assertTimeoutPreemptively(Duration.ofSeconds(60), () -> play(scenario, givesUp));
    }

    private static void play(Map<String, Object> scenario, GivesUp givesUp) throws Exception {
        try (ScriptedServer.Scenario servers = new ScriptedServer.Scenario(FILE, scenario)) {
            ConnectionPool pool = Mnemic.pool(
                    servers.url(Kit.string(scenario, "url")),
                    PoolOptions.builder()
                            .ownWrites(!Boolean.FALSE.equals(scenario.get("ownWrites")))
                            .timers(timers())
                            .build());
            List<String> differences = new ArrayList<>();
            try (pool) {
                int number = 0;
                for (Map<String, Object> step : Kit.objects(scenario, "run")) {
                    number++;
                    Map<String, Object> expected = step.containsKey("then") ? Kit.object(step, "then") : Map.of();
                    Map<String, Object> got = new LinkedHashMap<>();
                    long took = step(pool, servers, step, expected, givesUp, got);
                    for (Map.Entry<String, Object> each : expected.entrySet()) {
                        Object found = got.get(each.getKey());
                        if (!each.getValue().equals(found)) {
                            differences.add("step " + number + ", " + each.getKey() + ": " + found + " in place of "
                                    + each.getValue() + " " + got.getOrDefault("failure", ""));
                        }
                    }
                    if (step.containsKey("withinMs") && took > Kit.integer(step, "withinMs") + GRACE_MS) {
                        differences.add("step " + number + " took " + took + " ms");
                    }
                }
            }
            Map<String, Object> then = Kit.object(scenario, "then");
            compare(servers, then, "received", differences);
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

    private static GroupTimers timers() {
        Map<String, Object> times = Kit.object(FILE, "times");
        return new GroupTimers(
                Kit.integer(times, "heartbeatMs"),
                Kit.integer(times, "pongMs"),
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
            Map<String, Object> got)
            throws InterruptedException {
        long started = System.nanoTime();
        if (step.containsKey("change")) {
            servers.change(Kit.object(step, "change"));
        } else {
            Thread during = null;
            if (step.containsKey("during")) {
                Map<String, Object> meanwhile = Kit.object(step, "during");
                during = Thread.startVirtualThread(() -> {
                    pause(Kit.integer(meanwhile, "afterMs"));
                    servers.change(Kit.object(meanwhile, "change"));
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
            call(pool, step, handle, got);
            if (giver != null) {
                assertEquals(givesUp == GivesUp.BY_INTERRUPT, Thread.interrupted(), "the interrupt flag is kept");
                giver.join();
            }
            if (during != null) {
                during.join();
            }
        }
        long took = Duration.ofNanos(System.nanoTime() - started).toMillis();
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
            ConnectionPool pool, Map<String, Object> step, CancelHandle handle, Map<String, Object> got) {
        AtomicInteger counted = new AtomicInteger();
        String outcome = "success";
        try {
            if (step.containsKey("transaction")) {
                pool.runTransaction(transaction -> {
                    counted.incrementAndGet();
                    for (Object statement : (List<?>) step.get("transaction")) {
                        transaction.execute((String) statement);
                    }
                    return null;
                });
            } else if (step.containsKey("execute")) {
                pool.execute(Statement.of(Kit.string(step, "execute")), options(step, handle));
            } else {
                try (Rows rows = pool.query(Statement.of(Kit.string(step, "query")), options(step, handle))) {
                    for (Row row : rows) {
                        assertEquals(1, row.size());
                        if (counted.incrementAndGet() == 1 && step.containsKey("pauseMs")) {
                            pause(Kit.integer(step, "pauseMs"));
                        }
                    }
                }
            }
        } catch (RuntimeException failure) {
            outcome = outcome(failure);
            got.put("failure", failure.toString());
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
