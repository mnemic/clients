// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.groups;

import io.mnemic.client.Reads;
import io.mnemic.client.internal.groups.GroupCall.Chosen;
import io.mnemic.client.internal.groups.GroupCall.Failed;
import io.mnemic.client.internal.groups.GroupCall.Given;
import io.mnemic.client.internal.groups.GroupCall.Reason;
import io.mnemic.client.internal.groups.GroupServer.State;
import io.mnemic.client.internal.protocol.Address;
import io.mnemic.client.internal.protocol.Frames;
import io.mnemic.client.internal.protocol.ServerReport;
import java.util.ArrayList;
import java.util.Comparator;
import java.util.HashMap;
import java.util.HashSet;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.Set;
import java.util.UUID;
import java.util.function.DoubleSupplier;
import org.jspecify.annotations.Nullable;

/**
 * What a client knows of several servers that hold the same data, and what follows from it, by the rules of the page of
 * several servers. It has no I/O, clock, thread or randomness of its own: each event goes in with the time in milliseconds
 * of a clock that never goes back, and {@link #decisions} gives what the pool does about it.
 *
 * <p>An event changes facts, and {@link #settle} then works out all that follows from the facts: the list, the server that
 * takes writes, what each call is given, which checks begin. No event decides any of that by itself.
 *
 * <p>Not thread-safe: its pool calls it under one lock.
 */
public final class GroupRules {
    /** No further attempt. */
    public static final long NO_MORE = -1;

    /** The time that never comes. */
    public static final long NEVER = Long.MAX_VALUE;

    /**
     * What the application set.
     *
     * @param given the addresses it gave, one or more, in its order
     * @param direct whether the client stays on the one address
     * @param group the only group it accepts, or {@code null}
     * @param ownWrites whether a declared read shows the pool's own writes
     * @param trustsFingerprints whether it trusts servers by their fingerprints, so also by those the list names
     * @param timers the timers
     * @param part the part of its step a server that is down waits for its next check, drawn anew from 0.5 up to 1
     */
    public record Options(
            List<Address> given,
            boolean direct,
            @Nullable UUID group,
            boolean ownWrites,
            boolean trustsFingerprints,
            GroupTimers timers,
            DoubleSupplier part) {}

    /** The group's state. */
    public enum GroupState {
        /** No address answered yet. */
        FINDING,
        /** The only address told of no group, or the client stays on it. */
        SINGLE,
        /** A server told of the client's group. */
        FOLLOWING,
        /** A given address tells of another group than the client's, or of none. */
        SPLIT
    }

    /**
     * The connection an event came from.
     *
     * @param server the server it was opened for, or that answered on it
     * @param address where it was opened
     * @param check the number of the check that opened it, whose watch it then is; 0 for a connection of the pool
     * @param through whether it did not ask for {@code ServedHere}, so that another server may answer on it
     */
    public record Link(GroupServer server, Address address, long check, boolean through) {}

    /** A check to begin: a connection to open that becomes the server's watch. */
    public record Check(long number, GroupServer server, Address address) {}

    /**
     * What the pool does about the events since it last asked.
     *
     * @param checks the checks to begin
     * @param pings the servers whose watch sends a Ping
     * @param probes the servers whose connections that await an answer send a Ping at once
     * @param shortProbes the servers whose watch, and whose connections that await an answer, send a Ping at once and have
     *     the short time for a sign of life, since another took over from them
     * @param closeIdle the servers whose idle connections close
     * @param closeThrough the servers whose connections that carry work on close
     * @param forgotten the servers the client knows no more: their idle connections close, and leased ones on return
     * @param closeWatches the numbers of the checks and watches to close
     * @param given the calls that were given something, each of which holds what
     * @param changed whether the servers known changed as the application sees them
     */
    public record Decisions(
            List<Check> checks,
            Set<GroupServer> pings,
            Set<GroupServer> probes,
            Set<GroupServer> shortProbes,
            Set<GroupServer> closeIdle,
            Set<GroupServer> closeThrough,
            Set<GroupServer> forgotten,
            Set<Long> closeWatches,
            Set<GroupCall> given,
            boolean changed) {}

    /**
     * A server as the application sees it.
     *
     * @param server the server
     * @param id its id, or {@code null}
     * @param address the address in use
     * @param state its state
     * @param takesWrites whether a write goes to it now
     * @param epoch the epoch of its last report, -1 without one
     * @param stalenessMs how far its data is behind at most
     * @param reason why it takes no writes, or empty
     */
    public record Seen(
            GroupServer server,
            @Nullable String id,
            Address address,
            State state,
            boolean takesWrites,
            long epoch,
            long stalenessMs,
            String reason) {}

    /** What an address the application gave last answered, and whether a server of the client's group ever did. */
    private static final class GivenAddress {
        final Address address;
        boolean ours;
        boolean foreign;

        GivenAddress(Address address) {
            this.address = address;
        }
    }

    private static final class Known {
        long value = -1;
        boolean unknown;
        long unknownSince;
    }

    private final Options options;
    private final GroupTimers timers;
    private final List<GivenAddress> given = new ArrayList<>();
    private final List<GroupServer> servers = new ArrayList<>();
    private final Set<GroupCall> calls = new LinkedHashSet<>();
    private final Map<String, Known> positions = new HashMap<>();

    private boolean started;
    private boolean closed;

    /** Whether any server told of a group, which ends the work with a single server as with one alone. */
    private boolean told;

    private boolean answered;
    private @Nullable UUID group;
    private long epoch = -1;
    private @Nullable ServerReport list;
    private long listOrder;
    private boolean listChanged;
    private @Nullable GroupServer writable;
    private long epochMissingSince = NEVER;
    private long listMissingSince = NEVER;
    private long forgotAt = Long.MIN_VALUE;
    private long order;
    private long number;
    private int learned;
    private long time = Long.MIN_VALUE;

    /** The server that took over the writes last, as a report told it, and its epoch. */
    private @Nullable GroupServer taker;

    private @Nullable String takerId;
    private long takerEpoch = -1;

    private List<Check> checks = new ArrayList<>();
    private Set<GroupServer> pings = new LinkedHashSet<>();
    private Set<GroupServer> probes = new LinkedHashSet<>();
    private Set<GroupServer> shortProbes = new LinkedHashSet<>();
    private Set<GroupServer> closeIdle = new LinkedHashSet<>();
    private Set<GroupServer> closeThrough = new LinkedHashSet<>();
    private Set<GroupServer> forgotten = new LinkedHashSet<>();
    private Set<Long> closeWatches = new LinkedHashSet<>();
    private Set<GroupCall> givenCalls = new LinkedHashSet<>();
    private boolean changed;
    private List<Seen> seen = List.of();

    /** Rules that know the given addresses and nothing else. */
    public GroupRules(Options options) {
        this.options = options;
        this.timers = options.timers();
        this.group = options.group();
        for (Address address : options.given()) {
            given.add(new GivenAddress(address));
            GroupServer server = learn(address);
            server.given.add(address);
        }
        this.seen = view();
    }

    // What the pool asks

    /** What to do about the events since the last call, which leaves nothing to do. */
    public Decisions decisions() {
        Decisions decisions = new Decisions(
                checks,
                pings,
                probes,
                shortProbes,
                closeIdle,
                closeThrough,
                forgotten,
                closeWatches,
                givenCalls,
                changed);
        checks = new ArrayList<>();
        pings = new LinkedHashSet<>();
        probes = new LinkedHashSet<>();
        shortProbes = new LinkedHashSet<>();
        closeIdle = new LinkedHashSet<>();
        closeThrough = new LinkedHashSet<>();
        forgotten = new LinkedHashSet<>();
        closeWatches = new LinkedHashSet<>();
        givenCalls = new LinkedHashSet<>();
        changed = false;
        return decisions;
    }

    /** When {@link #advance} has something to do next, or {@link #NEVER}. */
    public long nextDue() {
        if (closed || !started) {
            return NEVER;
        }
        long due = Math.min(startsAgainAt(epochMissingSince), startsAgainAt(listMissingSince));
        for (GroupServer server : servers) {
            due = Math.min(due, dueCheck(server));
            if (server.watch != 0) {
                due = Math.min(due, server.nextPingAt);
            }
        }
        if (!alone()) {
            for (GroupCall call : calls) {
                due = Math.min(due, call.pausing ? Math.min(call.deadline, call.resumes) : call.deadline);
            }
        }
        return due;
    }

    /** The group's state. */
    public GroupState state() {
        if (options.direct()) {
            return GroupState.SINGLE;
        }
        if (split()) {
            return GroupState.SPLIT;
        }
        if (servers.stream().anyMatch(server -> server.report != null)) {
            return GroupState.FOLLOWING;
        }
        return answered && given.size() == 1 ? GroupState.SINGLE : GroupState.FINDING;
    }

    /** The server a write goes to now, or {@code null}. */
    public @Nullable GroupServer writable() {
        return closed ? null : writable;
    }

    /** The servers known now, in the order the client learned of them. */
    public List<GroupServer> servers() {
        return List.copyOf(servers);
    }

    /** The servers known now as the application sees them. */
    public List<Seen> view() {
        List<Seen> view = new ArrayList<>(servers.size());
        for (GroupServer server : servers) {
            ServerReport report = server.report;
            view.add(new Seen(
                    server,
                    server.id,
                    server.address,
                    server.state,
                    server == writable,
                    report == null ? -1 : report.epoch(),
                    report == null ? ServerReport.STALENESS_UNKNOWN : report.stalenessMs(),
                    report == null ? "" : report.reason()));
        }
        return view;
    }

    /** The group a server told of, or {@code null} while none told of any. */
    public @Nullable UUID toldGroup() {
        return told ? group : null;
    }

    /**
     * Whether the client works as with a single server: one address is given, and no server told of the client's group, nor
     * the last one of another than the client accepts.
     */
    public boolean alone() {
        return options.direct() || (given.size() == 1 && !told && !given.getFirst().foreign);
    }

    /** The fingerprint of the list the client trusts for the server beside its own, or {@code null}. */
    public @Nullable String trusts(GroupServer server) {
        ServerReport.Server listed = options.trustsFingerprints() ? listed(server) : null;
        return listed == null ? null : listed.fingerprint();
    }

    /** What a declared read is sent with now, or {@code null} for work sent without the Read flag. */
    public Frames.@Nullable ReadBounds bounds(GroupCall call) {
        if (call.reads == null || !told) {
            return null;
        }
        if (call.stalenessMs == 0) {
            return Frames.ReadBounds.CURRENT;
        }
        long position = call.after == null ? -1 : call.after.value();
        Known known = options.ownWrites() ? positions.get(Position.key(call.database)) : null;
        if (known != null) {
            if (known.unknown) {
                return Frames.ReadBounds.CURRENT;
            }
            position = Math.max(position, known.value);
        }
        return new Frames.ReadBounds(call.stalenessMs, position);
    }

    /** The highest position known of a database, or {@code null}. */
    public @Nullable Position position(String database) {
        Known known = positions.get(Position.key(database));
        return known == null || known.value < 0 || group == null ? null : new Position(group, known.value, database);
    }

    // Events

    /** The application makes its first call. */
    public void start(long now) {
        started = true;
        advance(now);
    }

    /** Acts on every timer due up to now, each at its own time. */
    public void advance(long now) {
        if (closed) {
            return;
        }
        if (time == Long.MIN_VALUE) {
            time = now;
        }
        for (long due = nextDue(); due <= now; due = nextDue()) {
            settle(Math.max(due, time));
        }
        settle(Math.max(now, time));
    }

    /**
     * A server told of its group, in a Connect-Ok or later.
     *
     * @param opened whether it is the report of the connection's Connect-Ok, whose address then leads to the server
     * @return the server that answered, to whose pool the connection belongs, or {@code null} when the connection closes
     */
    public @Nullable GroupServer report(long now, Link link, ServerReport report, boolean opened) {
        advance(now);
        if (closed) {
            return null;
        }
        if (link.through()) {
            // Another server may have written it.
            return link.server();
        }
        GroupServer expected = holder(link);
        if (expected == null) {
            return null;
        }
        boolean check = link.check() != 0 && expected.check == link.check();
        // Nothing checks the one server of a client that works with it alone, so a refusal of before holds nothing
        // back.
        boolean alone = alone();
        answered = true;
        UUID ours = group == null ? report.groupId() : group;
        group = ours;
        told |= report.groupId().equals(ours);
        GroupServer server = null;
        if (!report.groupId().equals(ours)) {
            boolean stale = !check && expected.report != null && !expected.newer(report);
            if (!stale) {
                foreign(now, expected, link, check);
            }
        } else {
            server = answeredBy(now, expected, link.address(), report, opened);
            if (server == null) {
                if (link.check() != 0 || GroupServer.holds(expected.addresses(), link.address())) {
                    fail(now, expected, link, Failure.OPENING, null);
                }
            } else {
                accept(now, server, report, check || alone);
                if (check) {
                    watched(now, expected, server, link);
                }
            }
        }
        settle(now);
        if (server != null) {
            askTheOneBefore(server);
        }
        return server;
    }

    /**
     * A Connect-Ok carried no report, though the client asked.
     *
     * @return the server, or {@code null} when the connection closes
     */
    public @Nullable GroupServer noReport(long now, Link link) {
        advance(now);
        if (closed) {
            return null;
        }
        if (link.through()) {
            return link.server();
        }
        GroupServer expected = holder(link);
        if (expected == null) {
            return null;
        }
        answered = true;
        GroupServer server = null;
        if (alone() && options.group() == null) {
            expected.state = State.UP;
            expected.mayHoldIdle = true;
            server = expected;
        } else {
            foreign(now, expected, link, link.check() != 0 && expected.check == link.check());
        }
        settle(now);
        return server;
    }

    /**
     * Something failed on a connection.
     *
     * @param call the call the connection was being opened for, or {@code null}
     * @param cause the failure as the application would see it, or {@code null}
     */
    public void failed(long now, Link link, Failure how, @Nullable GroupCall call, @Nullable Throwable cause) {
        advance(now);
        if (closed) {
            return;
        }
        if (call != null) {
            if (alone()) {
                give(call, new Failed(reason(how), cause));
                settle(now);
                return;
            }
            if (link.through()) {
                call.tried.add(link.server());
                call.given = null;
                settle(now);
                return;
            }
            failedCall(now, call, link.server(), how, cause);
        }
        GroupServer server = holder(link);
        boolean silent = how == Failure.REFUSED_CONNECT || how == Failure.REFUSED_FOR_NOW;
        if (server != null && (link.check() != 0 || !silent) && !link.through() && !alone()) {
            fail(now, server, link, how, cause);
        }
        settle(now);
    }

    /** The watch of a server measured a round trip. */
    public void pong(long now, GroupServer server, double roundTripMs) {
        advance(now);
        if (!closed && server.watch != 0) {
            server.roundTrip =
                    Double.isNaN(server.roundTrip) ? roundTripMs : 0.8 * server.roundTrip + 0.2 * roundTripMs;
        }
    }

    /** The number of connections in use of a server from now on. */
    public void inUse(GroupServer server, int connections) {
        server.inUse = connections;
    }

    /**
     * A call asks for a server.
     *
     * @param before the call's attempt before, which {@link #ended} told of, or {@code null} for its first; the same call when
     *     it asks once more
     */
    public void choose(long now, GroupCall call, @Nullable GroupCall before) {
        started = true;
        advance(now);
        if (closed) {
            give(call, new Failed(Reason.CLOSED, null));
            return;
        }
        if (before != null && !before.equals(call)) {
            call.goOnFrom(before);
        }
        call.given = null;
        if (call.changeEnds != NEVER) {
            // A server that loses the right to take writes does not start the time for a change again.
            call.deadline = call.changeEnds;
            call.startedAgain = true;
        } else if (!call.sharesTime && !call.equals(before)) {
            call.deadline = now + timers.selectMs();
        }
        calls.add(call);
        settle(now);
    }

    /** The call has its connection, or its caller gave up. */
    public void left(long now, GroupCall call) {
        calls.remove(call);
        advance(now);
    }

    /**
     * An attempt that had its connection ended, and its work goes on or has failed. Another attempt goes on from the call by
     * {@link #choose}: after {@link SentAgain.Next#AGAIN} when the pause is over, and otherwise at once, since the pause
     * then holds for the servers the call failed on, and another one that fits is not to be slept through.
     *
     * @param server the server of the attempt
     * @param next what follows by the table
     * @param keeps whether the call did not fail on that server
     * @param unit a number drawn from 0 up to 1
     * @param attempts how many attempts that end in a conflict the application allows
     * @return the pause in milliseconds, or {@link #NO_MORE} when the work fails with what ended the attempt
     */
    public long ended(
            long now,
            GroupCall call,
            GroupServer server,
            SentAgain.Next next,
            boolean keeps,
            double unit,
            int attempts) {
        advance(now);
        call.goesOn = true;
        call.held = Set.of();
        if (!keeps) {
            call.failedOn.add(server);
        }
        return switch (next) {
            case AGAIN -> {
                if (call.counted + 1 >= attempts) {
                    yield NO_MORE;
                }
                call.counted++;
                call.changes = 0;
                call.changeEnds = NEVER;
                call.unwritten = 0;
                call.sharesTime = false;
                yield GroupTimers.pauseMs(call.counted, unit);
            }
            case CHANGED -> {
                if (attempts == 1 || call.changeEnds <= now) {
                    yield NO_MORE;
                }
                if (call.changeEnds == NEVER) {
                    call.changeEnds = now + timers.selectMs();
                }
                call.changes++;
                call.unwritten = 0;
                call.sharesTime = false;
                yield hold(now, call, server, GroupTimers.pauseMs(call.changes, unit));
            }
            case UNCOUNTED -> {
                // The connection may only have been idle for too long. A server that ends each session gets a pause.
                long pause = call.unwritten == 0 ? 0 : GroupTimers.pauseMs(call.unwritten, unit);
                call.unwritten++;
                call.sharesTime = true;
                yield hold(now, call, server, pause);
            }
            case ON_WRITABLE -> {
                call.unwritten = 0;
                call.sharesTime = false;
                yield 0;
            }
            default -> NO_MORE;
        };
    }

    private static long hold(long now, GroupCall call, GroupServer server, long pause) {
        call.held = new HashSet<>(call.failedOn);
        call.held.add(server);
        call.heldUntil = now + pause;
        return pause;
    }

    /**
     * An answer told a position.
     *
     * @param sentAt when its statement was sent, in nanoseconds, since a read may follow a lost write within the millisecond
     * @param current whether the position covers every write acknowledged before the answer
     */
    public void positioned(long now, String database, long value, boolean current, long sentAt) {
        advance(now);
        if (Math.floorDiv(sentAt, 1_000_000L) < forgotAt || closed) {
            return;
        }
        Known known = positions.computeIfAbsent(Position.key(database), name -> new Known());
        known.value = Math.max(known.value, value);
        if (known.unknown && current && sentAt > known.unknownSince) {
            known.unknown = false;
        }
    }

    /**
     * The client learned that the position of a write is unknown.
     *
     * @param at when it did, in nanoseconds
     */
    public void positionLost(long now, String database, long at) {
        advance(now);
        Known known = positions.computeIfAbsent(Position.key(database), name -> new Known());
        known.unknown = true;
        known.unknownSince = at;
    }

    /** The application closes the pool, after which no event changes anything. */
    public void close(long now) {
        if (closed) {
            return;
        }
        advance(now);
        for (GroupCall call : List.copyOf(calls)) {
            give(call, new Failed(Reason.CLOSED, null));
        }
        for (GroupServer server : List.copyOf(servers)) {
            forget(server);
        }
        writable = null;
        closed = true;
    }

    // Who answered

    /** The server a connection belongs to now, or {@code null} when the client gave it up. */
    private @Nullable GroupServer holder(Link link) {
        if (link.check() == 0) {
            return link.server().gone ? null : link.server();
        }
        for (GroupServer server : servers) {
            if (server.check == link.check() || server.watch == link.check()) {
                return server;
            }
        }
        return null;
    }

    private @Nullable GivenAddress given(Address address) {
        for (GivenAddress one : given) {
            if (one.address.same(address)) {
                return one;
            }
        }
        return null;
    }

    /** The server that wrote a report of the client's group, or {@code null} when a told address led to another. */
    private @Nullable GroupServer answeredBy(
            long now, GroupServer expected, Address address, ServerReport report, boolean opened) {
        ServerReport.Server own = report.own();
        boolean same = own == null ? namesNobodyFor(expected, report) : own.id().equals(expected.id);
        if (options.direct()) {
            expected.id = own == null ? expected.id : own.id();
            return expected;
        }
        if (!opened) {
            // The connection told already who serves it.
            return same
                    ? expected
                    : expected.id == null ? identified(now, expected, Objects.requireNonNull(own)) : null;
        }
        GivenAddress asked = given(address);
        GroupServer server = expected;
        if (!same) {
            GroupServer there = asked == null ? null : givenTo(address);
            if (asked == null || (there != expected && answers(there, own))) {
                // The list says that the server expected is reached there, and it is not.
                return null;
            }
            server = expected.id == null
                    ? identified(now, expected, Objects.requireNonNull(own))
                    : moved(expected, address, own);
        }
        if (asked != null) {
            asked.ours = true;
            asked.foreign = false;
            for (GroupServer other : List.copyOf(servers)) {
                if (other != server && other.given.removeIf(address::same)) {
                    leftWithout(other);
                }
            }
            if (!GroupServer.holds(server.given, address)) {
                server.given.add(address);
            }
        }
        if (GroupServer.holds(server.addresses(), address)) {
            // The list may have dropped the address while the check there was under way.
            server.address = address;
        }
        return server;
    }

    /** The server a given address belongs to. */
    private @Nullable GroupServer givenTo(Address address) {
        for (GroupServer server : servers) {
            if (GroupServer.holds(server.given, address)) {
                return server;
            }
        }
        return null;
    }

    /** Whether a server is the one that names itself so, or nobody. */
    private static boolean answers(@Nullable GroupServer server, ServerReport.@Nullable Server own) {
        return server != null && Objects.equals(server.id, own == null ? null : own.id());
    }

    private boolean namesNobodyFor(GroupServer expected, ServerReport report) {
        if (expected.id == null) {
            return true;
        }
        if (expected.named != null && expected.named == report.instance()) {
            return true;
        }
        return listed(expected) == null
                && report.servers().stream().noneMatch(server -> server.id().equals(expected.id));
    }

    /**
     * The server a server without an id turned out to be: itself, now with its id, or the one the client knows by it, which
     * takes its addresses.
     */
    private GroupServer identified(long now, GroupServer expected, ServerReport.Server own) {
        GroupServer known = byId(own.id());
        if (known == null) {
            expected.id = own.id();
            return expected;
        }
        merge(now, expected, known);
        return known;
    }

    /** Gives a server the addresses, and the check it does not have, of one without an id that was it all along. */
    private void merge(long now, GroupServer nameless, GroupServer known) {
        for (Address address : nameless.given) {
            if (!GroupServer.holds(known.given, address)) {
                known.given.add(address);
            }
        }
        if (nameless.check != 0 && known.check == 0 && known.watch == 0) {
            known.check = nameless.check;
            known.checkAddress = nameless.checkAddress;
            known.lastCheckAt =
                    known.checkedBefore ? Math.max(known.lastCheckAt, nameless.lastCheckAt) : nameless.lastCheckAt;
            known.checkedBefore = true;
            nameless.check = 0;
        }
        nameless.given.clear();
        if (known.state != State.UP) {
            known.nextCheckAt = Math.min(known.nextCheckAt, now);
        }
        forget(nameless);
    }

    /** Another server than before answers at a given address: the one with this id, or one without an id. */
    private GroupServer moved(GroupServer before, Address address, ServerReport.@Nullable Server own) {
        GroupServer server = own == null ? null : byId(own.id());
        if (server == null) {
            server = learn(address);
            server.id = own == null ? null : own.id();
            ServerReport.Server listed = listed(server);
            server.told = listed == null ? null : listed.address();
        }
        before.given.removeIf(address::same);
        if (!GroupServer.holds(server.given, address)) {
            server.given.add(address);
        }
        leftWithout(before);
        return server;
    }

    /** Works out how a server is reached that lost a given address to another. */
    private void leftWithout(GroupServer server) {
        List<Address> rest = server.addresses();
        if (rest.isEmpty()) {
            forget(server);
            return;
        }
        if (!GroupServer.holds(server.given, server.address)) {
            Address before = server.address;
            server.address = rest.getFirst();
            if (rest.size() == 1 && rest.getFirst().same(before)) {
                // The list names the address that led to another server, and there is no other way to this one.
                suspect(server);
            }
        }
    }

    private @Nullable GroupServer byId(String id) {
        for (GroupServer server : servers) {
            if (id.equals(server.id)) {
                return server;
            }
        }
        return null;
    }

    private ServerReport.@Nullable Server listed(GroupServer server) {
        if (list == null || server.id == null) {
            return null;
        }
        for (ServerReport.Server one : list.servers()) {
            if (one.id().equals(server.id)) {
                return one;
            }
        }
        return null;
    }

    private GroupServer learn(Address address) {
        GroupServer server = new GroupServer(learned++, address);
        servers.add(server);
        return server;
    }

    // What an event does to a server

    /** Takes a report of the client's group from the server that wrote it. */
    private void accept(long now, GroupServer server, ServerReport report, boolean check) {
        boolean newer = server.newer(report);
        if (!newer && !check) {
            return;
        }
        if (newer) {
            server.take(report, ++order);
            heard(report);
            ServerReport.Server named = report.named();
            GroupServer other = named == null ? null : byId(named.id());
            if (report.epoch() == epoch && other != null && other.state == State.DOWN) {
                checkNow(now, other);
            }
        }
        if (check && server.report != null) {
            // The server answers again, so what it said last counts again.
            heard(server.report);
        }
        if (check || server.state != State.REFUSED) {
            server.state = State.UP;
            server.mayHoldIdle = true;
            if (check) {
                server.step = 0;
                server.putOff = false;
            }
        }
    }

    /** The list and the epoch follow the highest a report says. */
    private void heard(ServerReport report) {
        if (list == null || report.revision().compareTo(list.revision()) > 0) {
            list = report;
            listOrder = order;
            listChanged = true;
        }
        epoch = Math.max(epoch, report.epoch());
    }

    /** The connection of a check that succeeded becomes the watch of the server that answered, unless it has one. */
    private void watched(long now, GroupServer expected, GroupServer server, Link link) {
        expected.check = 0;
        if (server.check == link.check()) {
            server.check = 0;
        }
        if (options.direct()) {
            return;
        }
        if (server.watch != 0) {
            closeWatches.add(link.check());
            return;
        }
        closeWatches.remove(link.check());
        if (server.check != 0) {
            // Another check asks at another of its addresses still, and it has answered.
            closeWatches.add(server.check);
            server.check = 0;
        }
        server.watch = link.check();
        server.nextPingAt = now;
    }

    /** A server tells of another group than the client's, or of none. */
    private void foreign(long now, GroupServer expected, Link link, boolean check) {
        GivenAddress asked = given(link.address());
        if (options.direct() || alone()) {
            for (GroupCall call : List.copyOf(calls)) {
                give(call, new Failed(Reason.SERVERS_NOT_ONE_GROUP, null));
            }
        }
        if (options.direct()) {
            return;
        }
        if (asked != null) {
            asked.foreign = true;
        }
        refuse(now, expected, link, null, null, check);
    }

    private void fail(long now, GroupServer server, Link link, Failure how, @Nullable Throwable cause) {
        boolean check = link.check() != 0 && server.check == link.check();
        if (cause != null) {
            server.lastFailure = cause;
            server.lastFailureAt = now;
        }
        if (how == Failure.CREDENTIALS || how == Failure.CERTIFICATE) {
            // What refuses the client tells it of no group any more.
            silent(link.address());
            refuse(now, server, link, how, cause, check);
            return;
        }
        if (check && how == Failure.REFUSED_FOR_NOW && server.state == State.UP) {
            server.check = 0;
            putOff(now, server, server.putOff);
            server.putOff = true;
            return;
        }
        if (check) {
            server.check = 0;
            silent(link.address());
            boolean up = server.state == State.UP;
            if (up) {
                suspect(server);
            } else {
                down(now, server);
            }
            turn(server, link.address());
            return;
        }
        if (link.check() != 0) {
            // The connection of a watch.
            if (how == Failure.WATCH_ENDED) {
                server.watch = 0;
                return;
            }
        }
        if (how != Failure.WATCH_ENDED) {
            suspect(server);
        }
        if (how == Failure.OPENING) {
            silent(link.address());
            turn(server, link.address());
        }
    }

    private void silent(Address address) {
        GivenAddress asked = given(address);
        if (asked != null) {
            // The one address of a client that knows no group is as if it had never answered.
            answered &= told || !asked.foreign;
            asked.foreign = false;
        }
    }

    /** Turns from the address in use, which failed, to the next one of the server. */
    private static void turn(GroupServer server, Address failed) {
        if (!server.address.same(failed)) {
            return;
        }
        List<Address> all = server.addresses();
        for (int index = 0; index < all.size(); index++) {
            if (all.get(index).same(failed)) {
                server.address = all.get((index + 1) % all.size());
                return;
            }
        }
    }

    private void suspect(GroupServer server) {
        if (server.state == State.UP) {
            server.state = State.SUSPECT;
            server.putOff = false;
            probes.add(server);
            dropWatch(server);
        }
    }

    private void down(long now, GroupServer server) {
        putOff(now, server, server.state == State.DOWN);
        server.state = State.DOWN;
        server.putOff = false;
        closed(server);
    }

    /** The next check waits: the first step, or one twice as long as the last. */
    private void putOff(long now, GroupServer server, boolean again) {
        server.step = again && server.step > 0 ? Math.min(server.step * 2, timers.downMostMs()) : timers.downFirstMs();
        server.nextCheckAt = now + (long) Math.ceil(server.step * options.part().getAsDouble());
    }

    private void refuse(
            long now, GroupServer server, Link link, @Nullable Failure why, @Nullable Throwable cause, boolean check) {
        boolean again = server.state == State.REFUSED && !check;
        if (check) {
            server.check = 0;
        }
        server.refusal = why;
        server.lastFailure = cause == null ? server.lastFailure : cause;
        server.refusedOrder = ++order;
        if (again) {
            return;
        }
        if (server.check != 0) {
            closeWatches.add(server.check);
            server.check = 0;
        }
        server.state = State.REFUSED;
        server.step = 0;
        server.nextCheckAt = now + timers.refusedMs();
        closed(server);
        dropWatch(server);
        turn(server, link.address());
    }

    /** What closes, and is forgotten, when a server is down or refused. */
    private void closed(GroupServer server) {
        server.roundTrip = Double.NaN;
        if (server.mayHoldIdle) {
            server.mayHoldIdle = false;
            closeIdle.add(server);
        }
    }

    private void dropWatch(GroupServer server) {
        if (server.watch != 0) {
            closeWatches.add(server.watch);
            server.watch = 0;
        }
    }

    private void forget(GroupServer server) {
        servers.remove(server);
        server.gone = true;
        forgotten.add(server);
        if (server.check != 0) {
            closeWatches.add(server.check);
            server.check = 0;
        }
        dropWatch(server);
    }

    private static void checkNow(long now, GroupServer server) {
        server.nextCheckAt = now;
        server.step = 0;
    }

    // What follows from the facts

    /** Works out all that follows from the facts at a time, timers due among them. */
    private void settle(long now) {
        time = now;
        if (closed) {
            return;
        }
        if (listChanged) {
            applyList(now);
        }
        believe();
        startAgain(now);
        settleCalls(now);
        for (GroupServer server : servers) {
            if (server.watch != 0 && server.nextPingAt <= now) {
                pings.add(server);
                server.nextPingAt = now + timers.heartbeatMs();
            }
            if (dueCheck(server) <= now) {
                server.check = ++number;
                server.checkAddress = server.address;
                server.checkedBefore = true;
                server.lastCheckAt = now;
                checks.add(new Check(server.check, server, server.address));
            }
        }
        List<Seen> view = view();
        if (!view.equals(seen)) {
            seen = view;
            changed = true;
        }
    }

    /** When the next check of a server begins, or {@link #NEVER} while it has a watch or a check. */
    private long dueCheck(GroupServer server) {
        if (alone() || !started || server.check != 0 || server.watch != 0) {
            return NEVER;
        }
        boolean waits = server.putOff || server.state == State.DOWN || server.state == State.REFUSED;
        long due = waits ? server.nextCheckAt : Long.MIN_VALUE;
        return server.checkedBefore ? Math.max(due, server.lastCheckAt + timers.checkGapMs()) : due;
    }

    /** Makes the servers known those of the list and those at the given addresses. */
    private void applyList(long now) {
        listChanged = false;
        if (list == null || options.direct()) {
            return;
        }
        for (ServerReport.Server listed : list.servers()) {
            GroupServer server = byId(listed.id());
            GroupServer nameless = namelessAt(listed.address());
            if (nameless != null) {
                if (server == null) {
                    nameless.id = listed.id();
                    server = nameless;
                } else {
                    merge(now, nameless, server);
                }
            }
            if (server == null) {
                server = learn(listed.address());
                server.id = listed.id();
            }
            boolean moved = server.told != null && !server.told.same(listed.address());
            boolean first = server.told == null && !GroupServer.holds(server.given, listed.address());
            if (server.told == null && server.report != null && server.report.self() == ServerReport.NONE) {
                // Its last report named nobody, so another server may have written it.
                dropWatch(server);
            }
            server.told = listed.address();
            List<Address> all = server.addresses();
            if (server.state != State.UP && (moved || first) && server.check == 0) {
                server.address = all.getFirst();
                checkNow(now, server);
            } else if (!GroupServer.holds(all, server.address)) {
                server.address = all.getFirst();
            }
        }
        for (GroupServer server : List.copyOf(servers)) {
            if (server.id == null || listed(server) != null) {
                continue;
            }
            if (server.given.isEmpty()) {
                forget(server);
            } else if (server.told != null) {
                server.told = null;
                if (!GroupServer.holds(server.given, server.address)) {
                    server.address = server.given.getFirst();
                }
                if (server.mayHoldIdle) {
                    closeIdle.add(server);
                }
            }
        }
    }

    /** The server without an id at a given address that nobody answered since the list came. */
    private @Nullable GroupServer namelessAt(Address address) {
        GivenAddress asked = given(address);
        if (asked == null) {
            return null;
        }
        for (GroupServer server : servers) {
            if (server.id == null
                    && (server.report == null || server.reported < listOrder)
                    && GroupServer.holds(server.given, address)) {
                return server;
            }
        }
        return null;
    }

    /** Finds the server that takes writes: the one that is up and claimed the highest epoch first. */
    private void believe() {
        GroupServer before = writable;
        GroupServer best = null;
        for (GroupServer server : servers) {
            if (server.state == State.UP && server.claims(epoch) && (best == null || server.claimed < best.claimed)) {
                best = server;
            }
        }
        if (before != null && !before.gone && before.state == State.UP && before.claims(epoch)) {
            best = before;
        }
        writable = best;
        if (best != null && before == null) {
            for (GroupServer server : servers) {
                if (server.carries) {
                    server.carries = false;
                    closeThrough.add(server);
                }
            }
        }
    }

    /**
     * When another server takes writes in a higher epoch, the one that took them before is asked at once whether it still
     * answers, once for each that took over, and not when it said so itself.
     */
    private void askTheOneBefore(GroupServer teller) {
        String next = writable == null ? named(newest()) : writable.id;
        if (next == null) {
            return;
        }
        GroupServer before = taker;
        boolean another = !next.equals(takerId);
        if (another
                && before != null
                && epoch > takerEpoch
                && !before.equals(teller)
                && (before.state == State.UP || before.state == State.SUSPECT)) {
            shortProbes.add(before);
        }
        GroupServer known = byId(next);
        taker = known == null && !another ? before : known;
        takerId = next;
        takerEpoch = epoch;
    }

    /** Goes on from a lower epoch, or an older list, that alone was heard for two heartbeats. */
    private void startAgain(long now) {
        if (options.direct()) {
            return;
        }
        long heard = -1;
        boolean anyUp = false;
        boolean hasList = false;
        for (GroupServer server : servers) {
            if (server.state == State.UP && server.report != null) {
                anyUp = true;
                heard = Math.max(heard, server.report.epoch());
                hasList |= list != null && server.report.revision().equals(list.revision());
            }
        }
        long lower = heard;
        boolean claimed =
                heard < epoch && servers.stream().anyMatch(server -> server.state == State.UP && server.claims(lower));
        epochMissingSince = claimed ? Math.min(epochMissingSince, now) : NEVER;
        listMissingSince = anyUp && list != null && !hasList ? Math.min(listMissingSince, now) : NEVER;
        if (startsAgainAt(epochMissingSince) <= now) {
            epoch = lower;
            positions.clear();
            forgotAt = now;
            takeNewestList(true);
        } else if (startsAgainAt(listMissingSince) <= now) {
            takeNewestList(false);
        } else {
            return;
        }
        epochMissingSince = NEVER;
        listMissingSince = NEVER;
        applyList(now);
        believe();
        startAgain(now);
    }

    private long startsAgainAt(long since) {
        return since == NEVER ? NEVER : since + 2 * timers.heartbeatMs();
    }

    private void takeNewestList(boolean ofClaimants) {
        ServerReport newest = null;
        for (GroupServer server : servers) {
            ServerReport report = server.report;
            if (server.state == State.UP
                    && report != null
                    && (!ofClaimants || server.claims(epoch))
                    && (newest == null || report.revision().compareTo(newest.revision()) > 0)) {
                newest = report;
            }
        }
        if (newest != null) {
            list = newest;
            listOrder = ++order;
        }
    }

    // Calls

    /**
     * Whether a given address tells of another group than the client's, or of none, always did, and leads to no server that
     * answered for the group at another address.
     */
    private boolean split() {
        if (options.direct()) {
            return false;
        }
        for (GivenAddress one : given) {
            if (one.foreign && !one.ours) {
                GroupServer server = givenTo(one.address);
                if (server == null || server.report == null) {
                    return true;
                }
            }
        }
        return false;
    }

    private void settleCalls(long now) {
        for (GroupCall call : List.copyOf(calls)) {
            if (!alone() && call.deadline <= now) {
                give(call, expired(call));
                continue;
            }
            if (call.given instanceof Chosen chosen && fits(call, chosen)) {
                continue;
            }
            if (call.given instanceof Chosen chosen && call.chosenForWrites && !call.startedAgain) {
                ServerReport report = chosen.server().report;
                if (report != null && !chosen.server().claims(epoch) && !chosen.through()) {
                    call.startedAgain = true;
                    call.deadline = now + timers.selectMs();
                }
            }
            boolean paused = call.pausing;
            Given next = next(call);
            call.resumes = next instanceof Chosen chosen && !alone() ? resumes(call, chosen.server()) : Long.MIN_VALUE;
            call.pausing = now < call.resumes;
            if (call.pausing) {
                give(call, GroupCall.WAIT);
            } else if (next != null) {
                give(call, next);
            } else if (paused || !(call.given instanceof GroupCall.Wait)) {
                wait(now, call);
            }
        }
    }

    /** When the pauses of a call that hold for a server are over. */
    private static long resumes(GroupCall call, GroupServer server) {
        return Math.max(
                call.busyOn.contains(server) ? call.notBefore : Long.MIN_VALUE,
                call.held.contains(server) ? call.heldUntil : Long.MIN_VALUE);
    }

    /** The call begins to wait, and the first one that does has every server that is down checked now. */
    private void wait(long now, GroupCall call) {
        boolean first = calls.stream()
                .noneMatch(other -> !other.equals(call) && !other.pausing && other.given instanceof GroupCall.Wait);
        give(call, GroupCall.WAIT);
        if (first) {
            for (GroupServer server : servers) {
                if (server.state == State.DOWN) {
                    checkNow(now, server);
                }
            }
        }
    }

    private void give(GroupCall call, Given next) {
        if (next instanceof Chosen chosen) {
            call.chosenForWrites = chosen.server() == writable;
            chosen.server().carries |= chosen.through();
        }
        if (next instanceof Failed) {
            calls.remove(call);
        }
        if (!next.equals(call.given)) {
            call.given = next;
            givenCalls.add(call);
        }
    }

    /** What a call is given now, or {@code null} when it waits. */
    private @Nullable Given next(GroupCall call) {
        if (call.after != null && (told || (alone() && answered))) {
            boolean fits = told
                    && call.after.group().equals(group)
                    && Position.key(call.after.database()).equals(Position.key(call.database));
            if (!fits) {
                return new Failed(Reason.AFTER, null);
            }
        }
        if (alone()) {
            GroupServer only = servers.getFirst();
            return new Chosen(only, only.address, false);
        }
        if (split()) {
            return new Failed(Reason.SERVERS_NOT_ONE_GROUP, null);
        }
        if (servers.stream().allMatch(server -> server.state == State.REFUSED)) {
            return refusal(true);
        }
        GroupServer server = pick(call);
        if (server != null) {
            return new Chosen(server, server.address, false);
        }
        GroupServer other = carrier(call);
        return other == null ? null : new Chosen(other, other.address, true);
    }

    /** The latest refusal of the user or a certificate, or that the servers are not of one group. */
    private @Nullable Failed refusal(boolean all) {
        GroupServer latest = null;
        for (GroupServer server : servers) {
            if (server.state == State.REFUSED
                    && server.refusal != null
                    && (latest == null || server.refusedOrder > latest.refusedOrder)) {
                latest = server;
            }
        }
        if (latest == null) {
            return all ? new Failed(Reason.SERVERS_NOT_ONE_GROUP, null) : null;
        }
        return new Failed(reason(Objects.requireNonNull(latest.refusal)), latest.lastFailure);
    }

    private static Reason reason(Failure how) {
        return switch (how) {
            case CREDENTIALS -> Reason.CREDENTIALS;
            case CERTIFICATE -> Reason.CERTIFICATE;
            case REFUSED_CONNECT -> Reason.REFUSED_CONNECT;
            case REFUSED_FOR_NOW -> Reason.REFUSED_FOR_NOW;
            default -> Reason.OPENING;
        };
    }

    private Failed expired(GroupCall call) {
        if (call.refused != null) {
            return call.refused;
        }
        if (call.busy != null) {
            return call.busy;
        }
        if (call.given instanceof Chosen) {
            return new Failed(Reason.OPENING, null);
        }
        if (call.goesOn && pick(call) != null) {
            return new Failed(Reason.LAST, null);
        }
        if (servers.stream().anyMatch(server -> server.state == State.UP)) {
            return new Failed(call.reads == null ? Reason.NO_WRITABLE_SERVER : Reason.NO_READABLE_SERVER, null);
        }
        Failed refused = refusal(false);
        return refused != null ? refused : new Failed(Reason.NO_SERVER_ANSWERED, null);
    }

    /** The connection being opened for a call failed. */
    private void failedCall(long now, GroupCall call, GroupServer server, Failure how, @Nullable Throwable cause) {
        boolean takesWrites = server.claims(epoch);
        call.failedOn.add(server);
        call.given = null;
        if (how == Failure.REFUSED_FOR_NOW) {
            call.busy = new Failed(Reason.REFUSED_FOR_NOW, cause);
            call.busyOn.add(server);
            call.busyStep = call.busyStep == 0
                    ? GroupTimers.PAUSE_FIRST_MS
                    : Math.min(GroupTimers.PAUSE_MOST_MS, call.busyStep * 2);
            call.notBefore =
                    now + (long) Math.ceil(call.busyStep * options.part().getAsDouble());
            return;
        }
        boolean read = call.reads != null;
        if (how != Failure.REFUSED_CONNECT && (how != Failure.CREDENTIALS || !(takesWrites || read))) {
            return;
        }
        Failed refused = new Failed(reason(how), cause);
        if (takesWrites || !read) {
            // The word of the server that takes writes is final.
            give(call, refused);
            return;
        }
        // One that only reads may not know a user or a database yet that was made a moment ago.
        call.refused = call.refused == null ? refused : call.refused;
        call.refusedOn.add(server);
        call.onWritable |= how == Failure.CREDENTIALS
                || servers.stream().noneMatch(other -> !call.refusedOn.contains(other) && serves(call, other));
    }

    /** Whether what a call was given still fits it. */
    private boolean fits(GroupCall call, Chosen chosen) {
        GroupServer server = chosen.server();
        if (alone()) {
            return call.after == null || !answered || told;
        }
        if (server.gone || split() || !server.address.equals(chosen.address())) {
            return false;
        }
        if (chosen.through()) {
            return pick(call) == null && mayCarry(call, server);
        }
        if (server.state != State.UP) {
            return false;
        }
        return server.claims(epoch) ? call.mayWrite() : !call.writes() && serves(call, server);
    }

    /** Whether a server that only reads serves a declared read. */
    private boolean serves(GroupCall call, GroupServer server) {
        ServerReport report = server.report;
        if (server.state != State.UP
                || report == null
                || report.has(ServerReport.TAKES_WRITES)
                || report.epoch() != epoch
                || listed(server) == null) {
            return false;
        }
        return serves(report, call.stalenessMs, timers);
    }

    /** Whether a server that told this answers a declared read of data up to this age, 0 for current data. */
    public static boolean serves(ServerReport report, long stalenessMs, GroupTimers timers) {
        return stalenessMs == 0
                ? report.has(ServerReport.CURRENT_READS)
                : report.has(ServerReport.STALE_READS)
                        && report.stalenessMs() <= Math.max(stalenessMs, timers.staleFloorMs());
    }

    /** The server that fits a call, or {@code null}. */
    private @Nullable GroupServer pick(GroupCall call) {
        GroupServer writer = call.mayWrite() ? writer(call) : null;
        if (call.writes()) {
            return writer;
        }
        List<GroupServer> readers = new ArrayList<>();
        List<GroupServer> fresh = new ArrayList<>();
        for (GroupServer server : servers) {
            if (serves(call, server) && !call.refusedOn.contains(server)) {
                readers.add(server);
                if (!call.failedOn.contains(server)) {
                    fresh.add(server);
                }
            }
        }
        boolean freshWriter = writer != null && !call.failedOn.contains(writer);
        boolean writerFirst = call.reads == Reads.PREFER_WRITABLE || !call.failedOn.isEmpty();
        if (freshWriter && writerFirst) {
            return writer;
        }
        if (call.reads == Reads.NEAREST && freshWriter) {
            fresh.add(writer);
        }
        if (!fresh.isEmpty()) {
            return draw(call, fresh);
        }
        if (writer != null) {
            return writer;
        }
        return readers.isEmpty() ? null : draw(call, readers);
    }

    /** The server that takes writes, or, for a call that failed there, another that claims the same epoch. */
    private @Nullable GroupServer writer(GroupCall call) {
        if (writable == null || !call.failedOn.contains(writable)) {
            return writable;
        }
        GroupServer other = null;
        for (GroupServer server : servers) {
            if (server.state == State.UP
                    && server.claims(epoch)
                    && !call.failedOn.contains(server)
                    && (other == null || server.claimed < other.claimed)) {
                other = server;
            }
        }
        return other == null ? writable : other;
    }

    /** Another server that may take the call on to a server that takes writes and that the client cannot reach. */
    private @Nullable GroupServer carrier(GroupCall call) {
        List<GroupServer> carriers = new ArrayList<>();
        List<GroupServer> fresh = new ArrayList<>();
        for (GroupServer server : servers) {
            if (mayCarry(call, server)) {
                carriers.add(server);
                if (!call.failedOn.contains(server)) {
                    fresh.add(server);
                }
            }
        }
        return carriers.isEmpty() ? null : draw(call, fresh.isEmpty() ? carriers : fresh);
    }

    private boolean mayCarry(GroupCall call, GroupServer server) {
        if (!call.mayWrite()
                || call.tried.contains(server)
                || server.state != State.UP
                || server.report == null
                || server.report.epoch() != epoch
                || listed(server) == null) {
            return false;
        }
        GroupServer named = named();
        return named != null && named != server && (named.state == State.DOWN || named.state == State.REFUSED);
    }

    /** The server the newest report of the highest epoch names as taking writes. */
    private @Nullable GroupServer named() {
        String id = named(newest());
        return id == null ? null : byId(id);
    }

    private static @Nullable String named(@Nullable ServerReport report) {
        ServerReport.Server named = report == null ? null : report.named();
        return named == null ? null : named.id();
    }

    /** The newest report of the highest epoch, or {@code null}. */
    private @Nullable ServerReport newest() {
        GroupServer newest = null;
        for (GroupServer server : servers) {
            if (server.report != null
                    && server.report.epoch() == epoch
                    && (newest == null || server.reported > newest.reported)) {
                newest = server;
            }
        }
        return newest == null ? null : newest.report;
    }

    /** Draws two of the fastest servers and takes the one with fewer connections in use. */
    private GroupServer draw(GroupCall call, List<GroupServer> fitting) {
        double fastest = Double.POSITIVE_INFINITY;
        for (GroupServer server : fitting) {
            if (!Double.isNaN(server.roundTrip)) {
                fastest = Math.min(fastest, server.roundTrip);
            }
        }
        double slowest = fastest + timers.latencyWindowMs();
        List<GroupServer> near = new ArrayList<>(fitting);
        near.removeIf(server -> server.roundTrip > slowest);
        near.sort(Comparator.comparing(server -> server.id == null ? "" : server.id));
        int size = near.size();
        if (size == 1) {
            return near.getFirst();
        }
        int place = (int) (call.first * size);
        int other = (int) (call.second * (size - 1));
        if (other >= place) {
            other++;
        }
        GroupServer one = near.get(place);
        GroupServer two = near.get(other);
        return two.inUse < one.inUse ? two : one;
    }
}
