// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.groups;

import io.mnemic.client.Reads;
import io.mnemic.client.internal.protocol.Address;
import io.mnemic.client.internal.protocol.ServerReport;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.Random;
import java.util.Set;
import java.util.UUID;
import org.jspecify.annotations.Nullable;

/**
 * A random world of servers that start, stop, take over, move and tell late, a pool that does what the rules decide, and
 * what must hold after each step. A world ends with everything mended, and then the client has to find every server and the
 * one that takes writes, and to leave them alone.
 */
final class GroupWorld {
    private static final UUID GROUP = GroupTraces.group(1);
    private static final UUID OTHER = GroupTraces.group(2);
    private static final GroupTimers TIMERS = GroupTimers.STANDARD;

    /** One version of the group's list. */
    private record Listed(long revision, Map<String, Address> servers) {}

    /** A server's process and what it says. */
    private final class Node {
        final String id;
        final Address own;
        UUID group = GROUP;
        long instance = random.nextLong();
        long number;
        boolean running = true;
        boolean reachable = true;
        boolean joined = true;
        boolean writes;
        long epoch;
        long stalenessMs;

        @Nullable
        String named;

        Listed list;
        ServerReport report;

        Node(String id, Listed list) {
            this.id = id;
            this.own = new Address(id + ".test", 5150);
            this.list = list;
            this.report = tell();
        }

        ServerReport tell() {
            List<ServerReport.Server> servers = new ArrayList<>();
            int self = ServerReport.NONE;
            int writable = ServerReport.NONE;
            for (Map.Entry<String, Address> one : list.servers().entrySet()) {
                if (joined && one.getKey().equals(id)) {
                    self = servers.size();
                }
                if (joined && one.getKey().equals(named)) {
                    writable = servers.size();
                }
                servers.add(new ServerReport.Server(one.getKey(), one.getValue(), null));
            }
            boolean takes = writes && self != ServerReport.NONE;
            int flags = takes ? ServerReport.TAKES_WRITES : 0;
            if (self != ServerReport.NONE) {
                flags |= ServerReport.CURRENT_READS | ServerReport.STALE_READS;
            }
            report = new ServerReport(
                    group,
                    instance,
                    ++number,
                    epoch,
                    new ServerReport.Revision(0, list.revision()),
                    flags,
                    stalenessMs,
                    "",
                    self,
                    takes ? self : writable == self ? ServerReport.NONE : writable,
                    servers);
            return report;
        }

        void push() {
            tell();
            for (Line line : lines) {
                if (line.node == this && line.instance == instance && line.opened && !line.through) {
                    line.unread = report;
                }
            }
        }

        void restart(boolean namesItself) {
            instance = random.nextLong();
            number = 0;
            running = true;
            joined = namesItself;
            writes = false;
            tell();
        }
    }

    /** A connection of the client. */
    private static final class Line {
        final long check;
        final Address address;
        final boolean through;

        @Nullable
        GroupServer server;

        @Nullable
        GroupCall call;

        @Nullable
        Node node;

        long instance;
        boolean opened;

        @Nullable
        ServerReport unread;

        Line(GroupServer server, Address address, long check, boolean through, @Nullable GroupCall call) {
            this.server = server;
            this.address = address;
            this.check = check;
            this.through = through;
            this.call = call;
        }

        GroupRules.Link link() {
            return new GroupRules.Link(Objects.requireNonNull(server), address, check, through);
        }
    }

    private final Random random;
    private final GroupRules rules;
    private final List<Node> nodes = new ArrayList<>();
    private final Map<String, Node> behind = new HashMap<>();
    private final List<Address> given = new ArrayList<>();
    private final List<Line> lines = new ArrayList<>();
    private final Map<GroupCall, Long> calls = new LinkedHashMap<>();

    /** The attempts that run on a connection, with its server. */
    private final Map<GroupCall, GroupServer> working = new LinkedHashMap<>();

    /** When the time for a change ends for the calls that go on after one. */
    private final Map<GroupCall, Long> changeEnds = new HashMap<>();

    private final Map<GroupServer, Long> lastCheck = new HashMap<>();
    private Listed list;
    private long revision = 1;
    private long epoch = 1;
    private long now = 1_000;
    private int checksBegun;
    private final StringBuilder story = new StringBuilder();

    GroupWorld(long seed) {
        this.random = new Random(seed);
        int size = 1 + random.nextInt(4);
        Map<String, Address> servers = new LinkedHashMap<>();
        for (int index = 0; index < size; index++) {
            String id = String.valueOf((char) ('a' + index));
            servers.put(id, new Address(id + ".test", 5150));
        }
        this.list = new Listed(revision, servers);
        for (String id : servers.keySet()) {
            Node node = new Node(id, list);
            nodes.add(node);
            behind.put(node.own.key(), node);
        }
        takeOver(pick(nodes));
        for (Node node : nodes) {
            if (given.isEmpty() || random.nextBoolean()) {
                given.add(node.own);
            }
        }
        for (int index = random.nextInt(3); index > 0; index--) {
            Address forwarded = new Address("vip" + index, 6000);
            given.add(forwarded);
            behind.put(forwarded.key(), pick(nodes));
        }
        UUID only = random.nextInt(4) == 0 ? GROUP : null;
        this.rules = new GroupRules(
                new GroupRules.Options(given, false, only, true, false, TIMERS, () -> 0.5 + random.nextDouble() / 2));
        rules.start(now);
        carryOut();
        if (rules.alone()) {
            call();
        }
    }

    private <T> T pick(List<T> all) {
        return all.get(random.nextInt(all.size()));
    }

    private void takeOver(Node next) {
        epoch++;
        for (Node node : nodes) {
            if (node == next || (node.running && random.nextInt(4) > 0)) {
                node.writes = node == next;
                node.epoch = epoch;
                node.named = next.id;
                node.push();
            }
        }
    }

    // Steps

    /** One random step, after which everything that must hold is checked. */
    void step() {
        switch (random.nextInt(29)) {
            case 0, 1, 2 -> pass(random.nextInt(300));
            case 3 -> pass(random.nextInt(12_000));
            case 4, 5, 6, 7, 8 -> open();
            case 9, 10, 11 -> read();
            case 12, 13 -> call();
            case 14 -> takeOver(pick(nodes));
            case 15 -> {
                Node node = pick(nodes);
                note("stops " + node.id);
                node.running = false;
            }
            case 16 -> {
                Node node = pick(nodes);
                note("starts " + node.id);
                node.restart(random.nextBoolean());
            }
            case 17 -> {
                Node node = pick(nodes);
                node.joined = true;
                node.named = nodes.stream()
                        .filter(other -> other.writes)
                        .map(other -> other.id)
                        .findFirst()
                        .orElse(null);
                node.list = list;
                node.epoch = random.nextInt(4) == 0 ? node.epoch : Math.max(node.epoch, epoch);
                node.writes &= node.epoch == epoch;
                node.stalenessMs = random.nextInt(3) * 1_000L;
                node.push();
            }
            case 18 -> {
                Node node = pick(nodes);
                node.reachable = !node.reachable;
                note((node.reachable ? "reaches " : "cuts off ") + node.id);
            }
            case 19 -> newList();
            case 20 -> {
                Address forwarded = pick(given);
                Node node = pick(nodes);
                note(forwarded + " leads to " + node.id);
                behind.put(forwarded.key(), node);
            }
            case 21 -> end();
            case 22 -> {
                Node node = pick(nodes);
                if (random.nextInt(3) == 0) {
                    node.group = node.group.equals(GROUP) ? OTHER : GROUP;
                    note(node.id + " tells of " + node.group);
                    node.restart(true);
                }
            }
            case 23 -> {
                if (random.nextInt(12) == 0) {
                    epoch = random.nextInt((int) epoch + 1);
                    note("starts again at " + epoch);
                    takeOver(pick(nodes));
                }
            }
            case 24 -> {
                // Two servers claim one epoch, which no group should do.
                Node node = pick(nodes);
                if (random.nextInt(8) == 0) {
                    node.writes = true;
                    node.epoch = epoch;
                    node.named = node.id;
                    node.push();
                }
            }
            case 25, 26, 27 -> goOn();
            default -> leave();
        }
        check();
    }

    private void note(String what) {
        if (story.length() > 6_000) {
            story.delete(0, 3_000);
        }
        story.append(now).append(' ').append(what).append('\n');
    }

    private void newList() {
        Map<String, Address> servers = new LinkedHashMap<>();
        for (Node node : nodes) {
            if (random.nextInt(4) > 0) {
                Address forwarded = random.nextInt(5) == 0 ? pick(given) : node.own;
                boolean taken = servers.values().stream().anyMatch(forwarded::same);
                servers.put(node.id, taken ? node.own : forwarded);
            }
        }
        if (servers.values().stream().map(Address::key).distinct().count() < servers.size()) {
            return;
        }
        // A group set up again under its id may start its versions low, though never with one it had.
        revision++;
        list = new Listed(random.nextInt(8) == 0 ? -revision & 0xFFFF : revision * 100_000, servers);
        note("lists " + list);
        for (Node node : nodes) {
            if (random.nextBoolean()) {
                node.list = list;
                node.push();
            }
        }
    }

    private void pass(long ms) {
        long until = now + ms;
        while (true) {
            long due = rules.nextDue();
            if (due > until) {
                break;
            }
            require(due >= now - 1 || due == Long.MIN_VALUE, "a timer due before now: " + due);
            now = Math.max(now, due);
            rules.advance(now);
            carryOut();
            require(rules.nextDue() > now, "a timer that stays due at " + now);
        }
        now = until;
        rules.advance(now);
        carryOut();
    }

    /** A connection being opened succeeds or fails. */
    private void open() {
        List<Line> opening = lines.stream().filter(line -> !line.opened).toList();
        if (opening.isEmpty()) {
            return;
        }
        open(pick(opening));
    }

    private void open(Line line) {
        Node node = behind.get(line.address.key());
        if (node == null || !node.running || !node.reachable) {
            lines.remove(line);
            fail(line, Failure.OPENING);
            return;
        }
        int odds = random.nextInt(40);
        if (odds < 4 && !mending) {
            lines.remove(line);
            fail(
                    line,
                    odds == 0
                            ? Failure.CREDENTIALS
                            : odds > 1
                                    ? Failure.REFUSED_FOR_NOW
                                    : line.check != 0 ? Failure.CERTIFICATE : Failure.REFUSED_CONNECT);
            return;
        }
        line.node = node;
        line.instance = node.instance;
        line.opened = true;
        note("opened " + line.address + " check " + line.check + " at " + node.id + " " + short_(node.report));
        boolean none = !mending && random.nextInt(60) == 0;
        GroupServer server =
                none ? rules.noReport(now, line.link()) : rules.report(now, line.link(), node.report, true);
        GroupCall call = line.call;
        line.call = null;
        line.server = server;
        if (server == null) {
            lines.remove(line);
        }
        if (call != null && call.given() instanceof GroupCall.Chosen chosen && chosen.server() == server) {
            calls.remove(call);
            rules.left(now, call);
            working.put(call, server);
        }
        carryOut();
        if (call != null
                && calls.containsKey(call)
                && call.given() instanceof GroupCall.Chosen chosen
                && lines.stream().noneMatch(other -> call.equals(other.call))) {
            // It chose anew: another server than the one that answered.
            lines.add(new Line(chosen.server(), chosen.address(), 0, chosen.through(), call));
        }
    }

    private static String short_(ServerReport report) {
        return "epoch " + report.epoch() + " number " + report.number() + " flags " + report.flags() + " self "
                + report.self() + " revision " + report.revision().low() + " group "
                + report.groupId().getLeastSignificantBits() % 10;
    }

    private void fail(Line line, Failure how) {
        note(how + " " + line.address + " check " + line.check);
        GroupCall call = line.call != null && calls.containsKey(line.call) ? line.call : null;
        rules.failed(now, line.link(), how, call, null);
        carryOut();
        if (call != null
                && calls.containsKey(call)
                && call.given() instanceof GroupCall.Chosen chosen
                && lines.stream().noneMatch(other -> call.equals(other.call))) {
            lines.add(new Line(chosen.server(), chosen.address(), 0, chosen.through(), call));
        }
    }

    /** An unread report is read, late perhaps, from a process that ended too. */
    private void read() {
        List<Line> unread = lines.stream().filter(line -> line.unread != null).toList();
        if (unread.isEmpty()) {
            return;
        }
        read(pick(unread));
    }

    private void read(Line line) {
        ServerReport report = Objects.requireNonNull(line.unread);
        line.unread = null;
        note("reads at " + line.address + " check " + line.check + " " + short_(report));
        GroupServer server = rules.report(now, line.link(), report, false);
        if (server == null) {
            lines.remove(line);
        } else {
            line.server = server;
        }
        carryOut();
    }

    /** A connection ends. */
    private void end() {
        List<Line> open = lines.stream().filter(line -> line.opened).toList();
        if (open.isEmpty()) {
            return;
        }
        Line line = pick(open);
        lines.remove(line);
        if (random.nextInt(3) > 0) {
            fail(line, line.check == 0 ? Failure.ENDED : random.nextBoolean() ? Failure.WATCH_ENDED : Failure.PING);
        } else if (line.check != 0) {
            fail(line, Failure.WATCH_ENDED);
        }
    }

    private GroupCall call() {
        Set<GroupServer> failedOn = new HashSet<>();
        for (GroupServer server : rules.servers()) {
            if (!mending && random.nextInt(8) == 0) {
                failedOn.add(server);
            }
        }
        Reads reads = random.nextBoolean() ? null : pick(List.of(Reads.values()));
        return call(reads, failedOn);
    }

    private GroupCall call(@Nullable Reads reads, Set<GroupServer> failedOn) {
        GroupCall call = new GroupCall(
                reads, random.nextInt(2) * 500, null, "shop", failedOn, random.nextDouble(), random.nextDouble());
        calls.put(call, now);
        rules.choose(now, call, null);
        carryOut();
        return call;
    }

    /** An attempt ends, and its work goes on with another one or has failed. */
    private void goOn() {
        if (working.isEmpty()) {
            return;
        }
        GroupCall call = pick(new ArrayList<>(working.keySet()));
        GroupServer server = Objects.requireNonNull(working.remove(call));
        SentAgain.Next next = pick(List.of(
                SentAgain.Next.CHANGED, SentAgain.Next.CHANGED, SentAgain.Next.UNCOUNTED, SentAgain.Next.AGAIN));
        boolean keeps = random.nextInt(4) == 0;
        int counted = call.counted();
        long pause = rules.ended(now, call, server, next, keeps, random.nextDouble(), GroupTimers.ATTEMPTS);
        note("ended " + next + (keeps ? " not on " : " on ") + server + " and pauses " + pause);
        Long ends = changeEnds.remove(call);
        if (next == SentAgain.Next.CHANGED && ends == null) {
            ends = now + TIMERS.selectMs();
        } else if (next == SentAgain.Next.AGAIN) {
            ends = null;
        }
        if (pause == GroupRules.NO_MORE) {
            require(
                    next == SentAgain.Next.AGAIN
                            ? counted == GroupTimers.ATTEMPTS - 1
                            : next == SentAgain.Next.CHANGED && ends != null && ends <= now,
                    "work gave up early after " + next);
            carryOut();
            return;
        }
        require(call.counted() == counted + (next == SentAgain.Next.AGAIN ? 1 : 0), next + " was counted wrongly");
        if (next == SentAgain.Next.AGAIN) {
            pass(pause);
        }
        GroupCall then = new GroupCall(
                call.reads, call.stalenessMs, null, "shop", Set.of(), random.nextDouble(), random.nextDouble());
        calls.put(then, now);
        if (ends != null) {
            changeEnds.put(then, ends);
        }
        rules.choose(now, then, call);
        carryOut();
    }

    private void leave() {
        if (!calls.isEmpty()) {
            GroupCall call = pick(new ArrayList<>(calls.keySet()));
            calls.remove(call);
            rules.left(now, call);
            lines.removeIf(line -> call.equals(line.call) && !line.opened);
            carryOut();
        }
    }

    /** Does what the rules decided, as the pool does. */
    private void carryOut() {
        GroupRules.Decisions decisions = rules.decisions();
        for (GroupServer server : decisions.probes()) {
            note("suspect " + server);
        }
        for (GroupServer server : decisions.shortProbes()) {
            note("asks in a hurry " + server);
            require(server != rules.writable(), "the server that takes writes is asked as the one before");
        }
        for (long number : decisions.closeWatches()) {
            lines.removeIf(line -> line.check == number);
        }
        for (GroupServer server : decisions.forgotten()) {
            note("forgets " + server);
        }
        for (GroupServer server : decisions.closeThrough()) {
            lines.removeIf(line -> line.through && line.server == server && line.opened);
        }
        for (GroupRules.Check check : decisions.checks()) {
            checksBegun++;
            note("checks " + check.server() + " by " + check.number());
            Long last = lastCheck.put(check.server(), now);
            require(
                    last == null || now - last >= TIMERS.checkGapMs(),
                    "two checks of " + check.server() + " within the gap");
            if (!decisions.closeWatches().contains(check.number())) {
                lines.add(new Line(check.server(), check.address(), check.number(), false, null));
            }
        }
        for (GroupCall call : decisions.given()) {
            if (!calls.containsKey(call)) {
                continue;
            }
            if (call.given() instanceof GroupCall.Failed) {
                calls.remove(call);
                lines.removeIf(line -> call.equals(line.call) && !line.opened);
            } else {
                lines.removeIf(line -> call.equals(line.call) && !line.opened);
                if (call.given() instanceof GroupCall.Chosen chosen) {
                    lines.add(new Line(chosen.server(), chosen.address(), 0, chosen.through(), call));
                }
            }
        }
        for (GroupServer server : decisions.pings()) {
            rules.pong(now, server, 1 + random.nextInt(30));
        }
    }

    // What must hold

    private void require(boolean holds, String what) {
        if (!holds) {
            String told = story.toString();
            throw new AssertionError(
                    what + "\nservers " + describe() + "\n" + told.substring(Math.max(0, told.length() - 2_500)));
        }
    }

    private String describe() {
        StringBuilder all = new StringBuilder(rules.state() + " writable " + rules.writable() + "; ");
        for (GroupServer server : rules.servers()) {
            all.append(server)
                    .append(' ')
                    .append(server.state())
                    .append(" given ")
                    .append(server.given)
                    .append(" told ")
                    .append(server.told)
                    .append(" watch ")
                    .append(server.watch)
                    .append(" check ")
                    .append(server.check)
                    .append(server.report == null ? "" : " " + short_(server.report))
                    .append("; ");
        }
        return all.append(" given ")
                .append(given)
                .append(" truth ")
                .append(list)
                .toString();
    }

    private void check() {
        List<GroupServer> servers = rules.servers();
        Set<String> ids = new HashSet<>();
        Map<String, Integer> owners = new HashMap<>();
        Set<Long> held = new HashSet<>();
        for (GroupServer server : servers) {
            require(server.id() == null || ids.add(server.id()), "two servers with the id " + server.id());
            server.given.forEach(address -> owners.merge(address.key(), 1, Integer::sum));
            require(!server.addresses().isEmpty(), server + " has no address");
            require(
                    GroupServer.holds(server.addresses(), server.address()),
                    server + " uses an address it does not have");
            require(!server.gone(), server + " is known and forgotten");
            boolean up = server.state() == GroupServer.State.UP;
            require(server.watch == 0 || up, server + " has a watch and is " + server.state());
            require(
                    up || Double.isNaN(server.roundTripMs()) || server.state() == GroupServer.State.SUSPECT,
                    server + " keeps a round trip");
            if (server.watch != 0) {
                held.add(server.watch);
            }
            if (server.check != 0) {
                held.add(server.check);
            }
            if (!rules.alone() && server.watch == 0 && server.check == 0) {
                require(rules.nextDue() <= now + TIMERS.downMostMs(), server + " is never checked again");
                require(
                        server.state() != GroupServer.State.SUSPECT
                                || rules.nextDue() <= server.lastCheckAt + TIMERS.checkGapMs(),
                        server + " is suspect and checked late");
            }
        }
        for (Address address : given) {
            require(
                    owners.getOrDefault(address.key(), 0) == 1,
                    address + " is held " + owners.get(address.key()) + " times");
        }
        Set<Long> open = new HashSet<>();
        for (Line line : lines) {
            if (line.check != 0) {
                require(open.add(line.check), "one check twice");
            }
        }
        require(open.equals(held), "the pool holds the watches " + open + " and the rules " + held);
        GroupServer writable = rules.writable();
        if (writable != null) {
            require(writable.state() == GroupServer.State.UP, "the writable server is not up");
            require(
                    Objects.requireNonNull(writable.report()).has(ServerReport.TAKES_WRITES),
                    "the writable server does not say so");
            for (GroupServer server : servers) {
                require(
                        server == writable
                                || server.state() != GroupServer.State.UP
                                || server.report() == null
                                || !server.report().has(ServerReport.TAKES_WRITES)
                                || server.report().epoch() <= writable.report().epoch(),
                        server + " claims a higher epoch than " + writable);
            }
        }
        for (Map.Entry<GroupCall, Long> entry : calls.entrySet()) {
            GroupCall call = entry.getKey();
            require(call.given() != null, "a call was given nothing");
            require(rules.alone() || now - entry.getValue() <= 4 * TIMERS.selectMs(), "a call waits for ever");
            require(
                    now < changeEnds.getOrDefault(call, GroupRules.NEVER),
                    "a call waits longer than a change may take");
            if (call.given() instanceof GroupCall.Chosen chosen && !rules.alone()) {
                require(!chosen.server().gone(), "a call has a forgotten server");
                require(chosen.server().state() == GroupServer.State.UP, "a call has a server that is not up");
                require(rules.state() != GroupRules.GroupState.SPLIT, "a call has a server in a split group");
                require(chosen.address().equals(chosen.server().address()), "a call goes to an address of before");
                require(
                        now >= call.heldUntil || !call.held.contains(chosen.server()),
                        "a call has a server that pauses for it");
            }
        }
        require(rules.nextDue() > now, "a timer is due and nobody acts on it");
    }

    private boolean mending;

    /** Mends everything, gives the client two minutes, and checks that it found all of it and then leaves it alone. */
    void mend() {
        mending = true;
        note("mended");
        Map<String, Address> servers = new LinkedHashMap<>();
        nodes.forEach(node -> servers.put(node.id, node.own));
        list = new Listed((revision + 1) * 100_000 + 1, servers);
        for (Node node : nodes) {
            behind.put(node.own.key(), node);
            node.reachable = true;
            node.group = GROUP;
            node.list = list;
            node.named = null;
            node.restart(true);
        }
        for (Address address : given) {
            behind.putIfAbsent(address.key(), nodes.getFirst());
        }
        Node writer = pick(nodes);
        epoch++;
        for (Node node : nodes) {
            node.epoch = epoch;
            node.writes = node == writer;
            node.named = writer.id;
            node.push();
        }
        // The processes of before are gone, and what they still said is read.
        for (Line line : List.copyOf(lines)) {
            if (lines.contains(line) && line.opened) {
                if (line.unread != null) {
                    read(line);
                }
                if (lines.remove(line) && line.server != null) {
                    fail(line, line.check == 0 ? Failure.ENDED : Failure.WATCH_ENDED);
                }
                check();
            }
        }
        if (rules.alone()) {
            call(null, Set.of());
        }
        run(120_000);
        if (rules.toldGroup() != null && !GROUP.equals(rules.toldGroup())) {
            // The first group a server told of was another one, which the client keeps for good.
            return;
        }
        require(rules.state() == GroupRules.GroupState.FOLLOWING, "the group is " + rules.state());
        require(rules.servers().size() == nodes.size(), "the client knows other servers than there are");
        for (GroupServer server : rules.servers()) {
            require(server.state() == GroupServer.State.UP, server + " is " + server.state());
            Node node = nodes.stream()
                    .filter(one -> one.id.equals(server.id()))
                    .findFirst()
                    .orElseThrow();
            require(Objects.requireNonNull(server.report()).instance() == node.instance, server + " told before");
        }
        require(rules.writable() != null && writer.id.equals(rules.writable().id()), "another server takes writes");
        int before = checksBegun;
        run(120_000);
        require(checksBegun == before, (checksBegun - before) + " checks while nothing happened");
        for (Reads reads : Reads.values()) {
            GroupCall call = call(reads, Set.of());
            boolean none = reads == Reads.READ_ONLY && nodes.size() == 1;
            require(
                    none
                            ? call.given() instanceof GroupCall.Wait
                            : call.given() instanceof GroupCall.Chosen chosen && !chosen.through(),
                    reads + " was given " + call.given());
            require(
                    reads != Reads.WRITABLE
                            || (call.given() instanceof GroupCall.Chosen chosen && chosen.server() == rules.writable()),
                    "a write goes elsewhere");
        }
        rules.close(now);
        carryOut();
        require(lines.stream().noneMatch(line -> line.check != 0), "a watch outlived the pool");
        require(rules.nextDue() == GroupRules.NEVER, "a timer outlived the pool");
    }

    /** Lets time pass, in which each connection opens and each report is read. */
    private void run(long ms) {
        long until = now + ms;
        while (now < until) {
            for (Line line : List.copyOf(lines)) {
                if (lines.contains(line) && !line.opened) {
                    open(line);
                } else if (lines.contains(line) && line.unread != null) {
                    read(line);
                }
            }
            check();
            pass(Math.min(100, until - now));
        }
    }
}
