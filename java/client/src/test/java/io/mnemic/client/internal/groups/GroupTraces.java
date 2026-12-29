// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.groups;

import io.mnemic.client.Reads;
import io.mnemic.client.internal.protocol.Address;
import io.mnemic.client.internal.protocol.Frames;
import io.mnemic.client.internal.protocol.ServerReport;
import io.mnemic.client.testing.Kit;
import java.math.BigDecimal;
import java.util.ArrayList;
import java.util.Collection;
import java.util.HashMap;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Objects;
import java.util.Set;
import java.util.TreeMap;
import java.util.UUID;
import java.util.stream.Collectors;
import java.util.stream.Stream;
import org.jspecify.annotations.Nullable;

/** Plays a trace of the kit's {@code group-rules.json} to the rules and compares what they hold after each step. */
final class GroupTraces {
    private static final int PORT = 5150;

    private final Map<String, Object> trace;
    private final Map<String, Object> options;
    private final GroupRules rules;
    private final Map<Integer, GroupCall> calls = new HashMap<>();
    private final Map<String, Long> numbers = new HashMap<>();
    private double part;
    private GroupRules.Decisions decisions;
    private @Nullable Long pause;

    /** A trace whose first step comes next. */
    GroupTraces(Map<String, Object> trace) {
        this.trace = trace;
        this.options = trace.containsKey("options") ? Kit.object(trace, "options") : Map.of();
        this.part = trace.containsKey("random") ? number(trace, "random").doubleValue() : 1;
        List<Address> given = strings(trace, "given").stream()
                .map(letter -> new Address(letter + ".test", PORT))
                .toList();
        this.rules = new GroupRules(new GroupRules.Options(
                given,
                Boolean.TRUE.equals(options.get("direct")),
                options.containsKey("group") ? group(Kit.integer(options, "group")) : null,
                !Boolean.FALSE.equals(options.get("ownWrites")),
                Boolean.TRUE.equals(options.get("trustsFingerprints")),
                GroupTimers.STANDARD,
                () -> part));
        this.decisions = rules.decisions();
    }

    /** The group a number of the kit stands for. */
    static UUID group(int number) {
        return new UUID(0x4000L, 0x8000_0000_0000_0000L | number);
    }

    /** Plays every step and gives what differs, each with its step. */
    List<String> play() {
        List<String> differences = new ArrayList<>();
        int index = 0;
        for (Map<String, Object> step : Kit.objects(trace, "steps")) {
            long at = number(step, "at").longValueExact();
            pause = null;
            rules.advance(at);
            event(at, step);
            decisions = rules.decisions();
            Map<String, Object> then = step.containsKey("then") ? Kit.object(step, "then") : Map.of();
            for (Map.Entry<String, Object> member : then.entrySet()) {
                Object got = held(member.getKey(), member.getValue());
                Object want = plain(member.getValue());
                if (!Objects.equals(want, got)) {
                    differences.add("step " + index + " at " + at + ": " + member.getKey() + " is " + got
                            + " where the kit says " + want);
                }
            }
            index++;
        }
        return differences;
    }

    private static BigDecimal number(Map<String, Object> holder, String name) {
        return (BigDecimal) holder.get(name);
    }

    private static List<String> strings(Map<String, Object> holder, String name) {
        return ((List<?>) holder.get(name)).stream().map(String.class::cast).toList();
    }

    /** The kit's numbers as doubles, so that they compare with what the rules hold. */
    private static Object plain(Object value) {
        if (value instanceof BigDecimal number) {
            return number.doubleValue();
        }
        if (value instanceof Map<?, ?> map) {
            Map<Object, Object> plain = new TreeMap<>();
            map.forEach((key, held) -> plain.put(key, plain(held)));
            return plain;
        }
        return value;
    }

    // Events

    private void event(long at, Map<String, Object> step) {
        if (step.containsKey("start")) {
            rules.start(at);
        } else if (step.containsKey("report")) {
            Map<String, Object> report = Kit.object(step, "report");
            String from = Kit.string(report, "from");
            Object over = report.get("over");
            boolean pooled = "connection".equals(over) || "through".equals(over);
            GroupRules.Link link = report.containsKey("openedFor")
                    ? link(server(Kit.string(report, "openedFor")), from, !pooled)
                    : link(from, !pooled);
            rules.report(
                    at,
                    "through".equals(over) ? new GroupRules.Link(link.server(), link.address(), 0, true) : link,
                    report(from, report),
                    true);
        } else if (step.containsKey("noReport")) {
            rules.noReport(at, link(Kit.string(Kit.object(step, "noReport"), "from"), true));
        } else if (step.containsKey("failed")) {
            failed(at, Kit.object(step, "failed"));
        } else if (step.containsKey("pong")) {
            Map<String, Object> pong = Kit.object(step, "pong");
            rules.pong(
                    at,
                    server(Kit.string(pong, "from")),
                    number(pong, "roundTripMs").doubleValue());
        } else if (step.containsKey("inUse")) {
            Kit.object(step, "inUse")
                    .forEach((server, count) -> rules.inUse(server(server), ((BigDecimal) count).intValueExact()));
        } else if (step.containsKey("choose")) {
            choose(at, Kit.object(step, "choose"));
        } else if (step.containsKey("left")) {
            rules.left(at, calls.get(Kit.integer(Kit.object(step, "left"), "call")));
        } else if (step.containsKey("ended")) {
            pause = ended(at, Kit.object(step, "ended"));
        } else if (step.containsKey("position")) {
            position(at, Kit.object(step, "position"));
        } else if (step.containsKey("close")) {
            rules.close(at);
        } else if (!step.containsKey("wait") && !step.containsKey("answer")) {
            throw new AssertionError("No event in " + step);
        }
    }

    private void failed(long at, Map<String, Object> failed) {
        Failure how = switch (Kit.string(failed, "by")) {
            case "opening" -> Failure.OPENING;
            case "ping" -> Failure.PING;
            case "ended" -> Failure.ENDED;
            case "watchEnded" -> Failure.WATCH_ENDED;
            case "credentials" -> Failure.CREDENTIALS;
            case "certificate" -> Failure.CERTIFICATE;
            case "connectRefused" -> Failure.REFUSED_CONNECT;
            case "connectBusy" -> Failure.REFUSED_FOR_NOW;
            default -> throw new AssertionError(failed);
        };
        GroupServer server = server(Kit.string(failed, "server"));
        GroupCall call = failed.containsKey("call") ? calls.get(Kit.integer(failed, "call")) : null;
        if (call != null && call.given() instanceof GroupCall.Chosen chosen) {
            rules.failed(
                    at, new GroupRules.Link(chosen.server(), chosen.address(), 0, chosen.through()), how, call, null);
            return;
        }
        boolean watch = how == Failure.PING || how == Failure.WATCH_ENDED;
        boolean refused = how == Failure.CREDENTIALS || how == Failure.CERTIFICATE;
        // A refusal is read where the server is in use, by its check when that asks there.
        boolean check = how == Failure.OPENING
                || how == Failure.REFUSED_FOR_NOW
                || (refused && (server.checkAddress == null || server.address().same(server.checkAddress)));
        long number = watch ? server.watch : check ? server.check : 0;
        Address address = check && server.checkAddress != null ? server.checkAddress : server.address();
        if (!watch || number != 0) {
            rules.failed(at, new GroupRules.Link(server, address, number, false), how, null, null);
        }
    }

    private void choose(long at, Map<String, Object> asked) {
        GroupCall call = call(asked);
        calls.put(Kit.integer(asked, "call"), call);
        rules.choose(at, call, asked.containsKey("goesOnFrom") ? calls.get(Kit.integer(asked, "goesOnFrom")) : null);
    }

    /** The pause after an attempt, or {@code null} when its work has failed. */
    private @Nullable Long ended(long at, Map<String, Object> ended) {
        GroupCall call = calls.get(Kit.integer(ended, "call"));
        SentAgain.Next next = Stream.of(SentAgain.Next.values())
                .filter(one -> one.name().equalsIgnoreCase(Kit.string(ended, "next")))
                .findFirst()
                .orElseThrow();
        if (!(call.given() instanceof GroupCall.Chosen chosen)) {
            throw new AssertionError("call without a connection in " + ended);
        }
        long paused = rules.ended(
                at,
                call,
                chosen.server(),
                next,
                next == SentAgain.Next.AGAIN,
                number(ended, "unit").doubleValue(),
                ended.containsKey("attempts") ? Kit.integer(ended, "attempts") : GroupTimers.ATTEMPTS);
        return paused == GroupRules.NO_MORE ? null : paused;
    }

    private GroupCall call(Map<String, Object> asked) {
        Set<GroupServer> failedOn = new HashSet<>();
        if (asked.containsKey("failedOn")) {
            strings(asked, "failedOn").forEach(letter -> failedOn.add(server(letter)));
        }
        List<?> draw = (List<?>) asked.getOrDefault("draw", List.of(BigDecimal.ZERO, BigDecimal.ZERO));
        return new GroupCall(
                asked.containsKey("reads") ? Reads.ofText(Kit.string(asked, "reads")) : null,
                asked.containsKey("stalenessMs") ? number(asked, "stalenessMs").longValueExact() : 0,
                asked.containsKey("after") ? Position.ofText(Kit.string(asked, "after")) : null,
                asked.containsKey("database") ? Kit.string(asked, "database") : "shop",
                failedOn,
                ((BigDecimal) draw.get(0)).doubleValue(),
                ((BigDecimal) draw.get(1)).doubleValue());
    }

    private void position(long at, Map<String, Object> told) {
        String database = Kit.string(told, "database");
        if (Boolean.TRUE.equals(told.get("lost"))) {
            rules.positionLost(at, database, at * 1_000_000);
            return;
        }
        rules.positioned(
                at,
                database,
                number(told, "value").longValueExact(),
                Boolean.TRUE.equals(told.get("current")),
                told.containsKey("sentAt") ? number(told, "sentAt").longValueExact() * 1_000_000 : at * 1_000_000);
    }

    /** The connection at an address: the check that runs there, or else one of the pool. */
    private GroupRules.Link link(String from, boolean mayBeCheck) {
        Address address = new Address(from + ".test", PORT);
        if (mayBeCheck) {
            for (GroupServer server : rules.servers()) {
                if (server.check != 0 && address.same(Objects.requireNonNull(server.checkAddress))) {
                    return new GroupRules.Link(server, address, server.check, false);
                }
            }
        }
        return new GroupRules.Link(serverAt(address), address, 0, false);
    }

    /** The connection at an address opened for one server, where another has the address by now. */
    private static GroupRules.Link link(GroupServer server, String from, boolean mayBeCheck) {
        Address address = new Address(from + ".test", PORT);
        boolean check = mayBeCheck && server.checkAddress != null && address.same(server.checkAddress);
        return new GroupRules.Link(server, address, check ? server.check : 0, false);
    }

    private GroupServer serverAt(Address address) {
        return rules.servers().stream()
                .filter(server -> address.same(server.address()))
                .findFirst()
                .or(() -> rules.servers().stream()
                        .filter(server -> GroupServer.holds(server.addresses(), address))
                        .findFirst())
                .orElseGet(() -> new GroupServer(-1, address));
    }

    /** The server a letter of an event names: the one the client reaches at that address, or the one with that id. */
    private GroupServer server(String letter) {
        Address address = new Address(letter + ".test", PORT);
        return rules.servers().stream()
                .filter(server -> letter.equals(server.id()))
                .findFirst()
                .orElseGet(() -> serverAt(address));
    }

    private ServerReport report(String from, Map<String, Object> told) {
        List<ServerReport.Server> servers = new ArrayList<>();
        List<?> listed = (List<?>) (told.containsKey("servers") ? told.get("servers") : trace.get("servers"));
        for (Object one : listed) {
            String text = one instanceof Map<?, ?> named ? (String) named.get("server") : (String) one;
            Object fingerprint = one instanceof Map<?, ?> named ? named.get("fingerprint") : null;
            String[] parts = text.split("@", -1);
            servers.add(new ServerReport.Server(
                    parts[0], new Address(parts[parts.length - 1] + ".test", PORT), (String) fingerprint));
        }
        List<String> ids = servers.stream().map(ServerReport.Server::id).toList();
        String self = told.containsKey("self") ? (String) told.get("self") : idAt(from, servers);
        int flags = 0;
        for (String flag : strings(told, "flags")) {
            flags |= switch (flag) {
                case "writes" -> ServerReport.TAKES_WRITES;
                case "reads" -> ServerReport.CURRENT_READS;
                case "staleReads" -> ServerReport.STALE_READS;
                default -> ServerReport.TRANSACTION_OUTCOMES;
            };
        }
        long instance = told.containsKey("instance") ? Kit.integer(told, "instance") : 1;
        String counted = (self == null ? from : self) + "/" + instance;
        long number = told.containsKey("number")
                ? number(told, "number").longValueExact()
                : numbers.getOrDefault(counted, 0L) + 1;
        numbers.put(counted, number);
        String writable = (flags & ServerReport.TAKES_WRITES) != 0 ? self : (String) told.get("writable");
        // No two servers share an instance on the wire, so the kit's count of starts is made one by the server.
        long drawn = instance * 1_000 + (self == null ? from : self).hashCode();
        return new ServerReport(
                group(told.containsKey("group") ? Kit.integer(told, "group") : 1),
                drawn,
                number,
                number(told, "epoch").longValueExact(),
                new ServerReport.Revision(0, told.containsKey("revision") ? Kit.integer(told, "revision") : 1),
                flags,
                told.containsKey("stalenessMs")
                        ? told.get("stalenessMs") == null
                                ? ServerReport.STALENESS_UNKNOWN
                                : number(told, "stalenessMs").longValueExact()
                        : 0,
                told.containsKey("reason") ? Kit.string(told, "reason") : "",
                self == null || !ids.contains(self) ? ServerReport.NONE : ids.indexOf(self),
                writable == null ? ServerReport.NONE : ids.indexOf(writable),
                servers);
    }

    private static @Nullable String idAt(String from, List<ServerReport.Server> servers) {
        return servers.stream()
                .map(ServerReport.Server::id)
                .filter(from::equals)
                .findFirst()
                .orElse(null);
    }

    // What the client holds

    private static String letter(Address address) {
        return address.host().replace(".test", "");
    }

    private static String name(GroupServer server) {
        return server.id() == null ? letter(server.address()) : server.id();
    }

    private static String named(@Nullable String id, Address address) {
        String at = letter(address);
        return id == null || id.equals(at) ? at : id + "@" + at;
    }

    private static List<String> names(Collection<GroupServer> servers) {
        return servers.stream().map(GroupTraces::name).sorted().toList();
    }

    private @Nullable Object held(String member, Object wanted) {
        return switch (member) {
            case "group" -> title(rules.state().name());
            case "writable" -> rules.writable() == null ? null : name(rules.writable());
            case "states" ->
                each(wanted, letter -> {
                    GroupServer server = known(letter, ((Map<?, ?>) wanted).get(letter) != null);
                    return server == null ? null : title(server.state().name());
                });
            case "check" ->
                decisions.checks().stream()
                        .map(check -> named(check.server().id(), check.address()))
                        .sorted()
                        .toList();
            case "ping" -> names(decisions.pings());
            case "probe" -> names(decisions.probes());
            case "probeShort" -> names(decisions.shortProbes());
            case "close" -> names(decisions.closeIdle());
            case "closeThrough" -> names(decisions.closeThrough());
            case "forget" -> names(decisions.forgotten());
            case "chosen" -> chosen();
            case "bounds" -> bounds();
            case "trusts" -> each(wanted, letter -> rules.trusts(server(letter)));
            case "roundTrips" ->
                each(wanted, letter -> {
                    double average = server(letter).roundTripMs();
                    return Double.isNaN(average) ? null : Math.round(average * 1e6) / 1e6;
                });
            case "changed" -> decisions.changed();
            case "pauseMs" -> pause == null ? null : pause.doubleValue();
            default -> throw new AssertionError("Unknown member " + member);
        };
    }

    /** The server a member of the kit names: by its id, or by its address until it has one. */
    private @Nullable GroupServer known(String letter, boolean byLostAddress) {
        Address address = new Address(letter + ".test", PORT);
        return rules.servers().stream()
                .filter(server -> letter.equals(server.id()))
                .findFirst()
                .or(() -> rules.servers().stream()
                        .filter(server -> server.id() == null && address.same(server.address()))
                        .findFirst())
                .or(() -> rules.servers().stream()
                        .filter(server -> byLostAddress && GroupServer.holds(server.given, address))
                        .findFirst())
                .orElse(null);
    }

    private static Map<Object, Object> each(Object wanted, java.util.function.Function<String, Object> of) {
        Map<Object, Object> held = new TreeMap<>();
        ((Map<?, ?>) wanted).keySet().forEach(letter -> held.put(letter, of.apply((String) letter)));
        return held;
    }

    private Map<Object, Object> chosen() {
        Map<Object, Object> chosen = new TreeMap<>();
        calls.forEach((number, call) -> {
            if (decisions.given().contains(call)) {
                chosen.put(
                        number.toString(),
                        switch (Objects.requireNonNull(call.given())) {
                            case GroupCall.Wait waits -> "wait";
                            case GroupCall.Failed failed -> new TreeMap<>(Map.of("error", error(failed.why())));
                            case GroupCall.Chosen given -> {
                                String name = named(given.server().id(), given.address());
                                yield given.through() ? new TreeMap<>(Map.of("through", name)) : name;
                            }
                        });
            }
        });
        return chosen;
    }

    private static String error(GroupCall.Reason why) {
        if (why == GroupCall.Reason.REFUSED_CONNECT) {
            return "connectRefused";
        }
        if (why == GroupCall.Reason.REFUSED_FOR_NOW) {
            return "connectBusy";
        }
        return why.name().contains("SERVER") ? why.name() : why.name().toLowerCase(Locale.ROOT);
    }

    private @Nullable Object bounds() {
        GroupCall call = decisions.given().iterator().next();
        Frames.ReadBounds bounds = rules.bounds(call);
        if (bounds == null) {
            return null;
        }
        Map<Object, Object> held = new TreeMap<>(new LinkedHashMap<>());
        held.put("maxStalenessMs", (double) bounds.maxStalenessMs());
        held.put("minPosition", (double) bounds.minPosition());
        return held;
    }

    private static String title(String name) {
        return name.charAt(0) + name.substring(1).toLowerCase(Locale.ROOT);
    }

    /** The traces a client that always has background work plays. */
    static List<Map<String, Object>> withWatches(Map<String, Object> file) {
        return Kit.objects(file, "traces").stream()
                .filter(trace -> !trace.containsKey("options")
                        || !Boolean.FALSE.equals(Kit.object(trace, "options").get("watches")))
                .collect(Collectors.toList());
    }
}
