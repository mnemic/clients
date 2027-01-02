// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import io.mnemic.client.internal.groups.Failure;
import io.mnemic.client.internal.groups.GroupCall;
import io.mnemic.client.internal.groups.GroupRules;
import io.mnemic.client.internal.groups.GroupServer;
import io.mnemic.client.internal.groups.GroupTimers;
import io.mnemic.client.internal.groups.Position;
import io.mnemic.client.internal.groups.SentAgain;
import io.mnemic.client.internal.protocol.Address;
import io.mnemic.client.internal.protocol.ConnectRequest;
import io.mnemic.client.internal.protocol.Frames;
import io.mnemic.client.internal.protocol.ServerReport;
import io.mnemic.client.internal.transport.ConnectionUrl;
import java.security.cert.CertificateException;
import java.time.Duration;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.HashSet;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.Set;
import java.util.UUID;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.ConcurrentLinkedQueue;
import java.util.concurrent.RejectedExecutionException;
import java.util.concurrent.ScheduledFuture;
import java.util.concurrent.ScheduledThreadPoolExecutor;
import java.util.concurrent.ThreadLocalRandom;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.TimeoutException;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.locks.Condition;
import java.util.concurrent.locks.ReentrantLock;
import java.util.function.Consumer;
import java.util.function.Function;
import org.jspecify.annotations.Nullable;

/**
 * The connections of a pool to every server it knows: a bounded pool of them for each server and, once a server told of its
 * group, a watch on each.
 *
 * <p>{@link GroupRules} decides everything the page of several servers decides; this class tells it what happened and does
 * what it says. Every fact, the rules among them, is guarded by one lock, which no I/O holds: what takes time runs on a
 * virtual thread of its own, which {@link #close} ends and waits for. The lock is taken before a connection's own, never
 * after it, so a connection tells what it read without holding its lock.
 *
 * <p>With one address, and as long as no server told of a group, a caller opens the connection it needs on its own thread and
 * gets that connection's failure as it is; nothing watches the server and no timer runs.
 */
final class ServerConnections {
    /** The connections being opened to one server at once, so that a takeover brings no crowd to one sign-in. */
    private static final int OPENINGS = 2;

    /** The noted answers that are told to the rules without waiting for the next call. */
    private static final int NOTED = 256;

    /** How long closing waits for a thread it ended. */
    private static final Duration ENDING = Duration.ofSeconds(5);

    /**
     * What the URL and the options say together of the servers.
     *
     * @param addresses the addresses the application gave
     * @param reads where a query goes that does not say it itself
     * @param stalenessMs how old the data of a declared read may be, 0 for current data
     * @param direct whether the pool stays on the one address
     * @param group the only group it accepts
     */
    record Settings(
            List<Address> addresses,
            Reads reads,
            long stalenessMs,
            boolean direct,
            @Nullable UUID group) {
        /**
         * Joins the two, each of which may leave out what the other says.
         *
         * @throws IllegalArgumentException when they contradict each other
         */
        static Settings of(ConnectionUrl url, PoolOptions options) {
            List<Address> addresses = url.addresses();
            if (!options.addresses().isEmpty()) {
                List<Address> named = ConnectionUrl.addresses(options.addresses());
                Set<String> keys = keys(named);
                Set<String> inUrl = keys(addresses);
                if (inUrl.size() > 1 ? !inUrl.equals(keys) : !keys.containsAll(inUrl)) {
                    throw new IllegalArgumentException("The connection URL and the options name different addresses;"
                            + " give the same ones in both, one of them in the URL, or give them once.");
                }
                addresses = named;
            }
            Boolean direct = once("direct", url.direct(), options.direct().orElse(null));
            if (Boolean.TRUE.equals(direct) && addresses.size() > 1) {
                throw new IllegalArgumentException(
                        "A pool that stays on one address is given one, not " + addresses.size() + ".");
            }
            Reads reads = once("reads", url.reads(), options.reads().orElse(null));
            Duration staleness =
                    once("staleness", url.staleness(), options.staleness().orElse(null));
            return new Settings(
                    List.copyOf(addresses),
                    reads == null ? Reads.WRITABLE : reads,
                    staleness == null ? 0 : staleness.toMillis(),
                    Boolean.TRUE.equals(direct),
                    once("group", url.group(), options.group().orElse(null)));
        }

        private static Set<String> keys(List<Address> addresses) {
            Set<String> keys = new HashSet<>();
            addresses.forEach(address -> keys.add(address.key()));
            return keys;
        }

        private static <T> @Nullable T once(String what, @Nullable T inUrl, @Nullable T option) {
            if (inUrl != null && option != null && !inUrl.equals(option)) {
                throw new IllegalArgumentException("The connection URL and the options both give '" + what
                        + "', with other values; give it the same value in both, or give it once.");
            }
            return inUrl != null ? inUrl : option;
        }
    }

    /** A caller that asks for a connection, for one attempt of its work. */
    static final class Caller extends GroupCall {
        private final Condition changed;

        /** Whether an attempt before this one sent something. */
        boolean sentBefore;

        private boolean asking;

        /** The pool it waits in line at, for a connection that carries it on or for any other. */
        private @Nullable ServerPool queued;

        private boolean through;
        private @Nullable Opening opening;
        private @Nullable Member handed;

        /** The pool in which it may open a connection itself, whose place is taken. */
        private @Nullable ServerPool turn;

        /** Since when every connection of the pool it waits at is leased; 0 while one may come otherwise. */
        private long fullSince;

        /** The server given last and since when, by {@link System#nanoTime()}; 0 while none is. */
        private @Nullable GroupServer chosen;

        private long chosenAt;

        /** The server of this attempt, or of the one before while this one has no connection. */
        private @Nullable GroupServer server;

        /** What ended this attempt, or the one before while this one has no connection. */
        @Nullable
        RuntimeException ended;

        private @Nullable RuntimeException lastFailure;

        private Caller(
                Condition changed, @Nullable Reads reads, long stalenessMs, @Nullable Position after, String database) {
            super(
                    reads,
                    stalenessMs,
                    after,
                    database,
                    Set.of(),
                    ThreadLocalRandom.current().nextDouble(),
                    ThreadLocalRandom.current().nextDouble());
            this.changed = changed;
        }
    }

    /**
     * What ends a caller's wait beside the rules, once the pool works with several servers.
     *
     * @param timeout the time the caller allows its whole call, or {@code null}
     * @param deadline when that ends, as {@link System#nanoTime()}
     * @param cancel the handle that cancels the call, or {@code null}
     */
    record Limits(
            @Nullable Duration timeout,
            long deadline,
            @Nullable CancelHandle cancel) {
        static final Limits NONE = new Limits(null, 0, null);

        static Limits of(@Nullable Duration timeout, @Nullable CancelHandle cancel) {
            return timeout == null && cancel == null
                    ? NONE
                    : new Limits(timeout, timeout == null ? 0 : System.nanoTime() + timeout.toNanos(), cancel);
        }

        /** What is left of the caller's time, or {@code null} without a limit. */
        @Nullable
        Duration left() {
            return timeout == null ? null : Duration.ofNanos(Math.max(1, deadline - System.nanoTime()));
        }

        /** Throws when the caller's time ended or it cancelled the call. */
        void check(boolean sent) {
            String what = sent ? "nothing was sent again" : "nothing was sent";
            if (cancel != null && cancel.isCancelled()) {
                throw new CancelledException(
                        "The call was cancelled while it waited for a server; " + what + ".", null, null);
            }
            if (timeout != null && deadline - System.nanoTime() <= 0) {
                throw new RequestTimeoutException(
                        "The call timed out after " + timeout + " while it waited for a server; " + what + ".",
                        null,
                        null);
            }
        }
    }

    /** The connections to one server. */
    private static final class ServerPool {
        final GroupServer server;
        final Set<Member> members = new LinkedHashSet<>();
        final ArrayDeque<Member> idle = new ArrayDeque<>();
        final ArrayDeque<Caller> waiters = new ArrayDeque<>();

        /** What is being opened and was not ended by the pool. */
        final Set<Opening> openings = new LinkedHashSet<>();

        /** The connections held and being opened. */
        int open;

        int opening;

        ServerPool(GroupServer server) {
            this.server = server;
        }

        @Nullable
        Member takeIdle(boolean through) {
            for (Member member : idle) {
                if (member.through == through) {
                    idle.remove(member);
                    return member;
                }
            }
            return null;
        }
    }

    /** A connection being opened, for the caller that waits for it as long as it does. */
    private static final class Opening {
        final ServerPool pool;
        final GroupRules.Link link;
        final @Nullable String fingerprint;
        final long started = System.nanoTime();

        @Nullable
        Caller owner;

        /** What opens it, unless a caller's own thread does. */
        private @Nullable Thread thread;

        Opening(ServerPool pool, GroupRules.Link link, @Nullable String fingerprint, Caller owner) {
            this.pool = pool;
            this.link = link;
            this.fingerprint = fingerprint;
            this.owner = owner;
        }
    }

    /** A connection of the pool. */
    final class Member implements WireConnection.Listener {
        final WireConnection connection;
        private final Address address;
        private final boolean through;
        private ServerPool pool;
        private long idleSince;

        /** Whether a holder just gave it back or it was just opened, so that it needs no Ping. */
        private boolean fresh = true;

        /** Whether it closes when it comes back. */
        private boolean givenUp;

        private boolean ended;
        private final AtomicBoolean probed = new AtomicBoolean();

        private Member(WireConnection connection, Opening opening) {
            this.connection = connection;
            this.address = opening.link.address();
            this.through = opening.link.through();
            this.pool = opening.pool;
        }

        private GroupRules.Link link() {
            return new GroupRules.Link(pool.server, address, 0, through);
        }

        /** The server it leads to. */
        GroupServer server() {
            lock.lock();
            try {
                return pool.server;
            } finally {
                lock.unlock();
            }
        }

        @Override
        public void told(ServerReport report) {
            tell(now -> {
                GroupServer server = rules.report(now, link(), report, false);
                decide();
                if (server == null) {
                    givenUp = true;
                    if (pool.idle.remove(this)) {
                        drop(this);
                    }
                } else if (server != pool.server) {
                    move(this, server);
                }
                return null;
            });
        }

        @Override
        public void ended() {
            tell(now -> {
                if (!ended && pool.members.contains(this)) {
                    ended = true;
                    if (!pool.idle.contains(this) || connection.endedByServer()) {
                        rules.failed(now, link(), Failure.ENDED, null, connection.endedBy());
                    }
                }
                return null;
            });
        }

        @Override
        public void answered(WireConnection.Answered answered) {
            note(answered);
        }

        /** Asks at once, with the short time for a sign of life; a Ping that waits already has that time from now on. */
        private void probeShort() {
            Duration time = Duration.ofMillis(timers.shortPongMs());
            if (!connection.hurry(time)) {
                probe(time);
            }
        }

        /** Asks a connection that awaits an answer whether its server is still there, and closes it when not. */
        private void probe(Duration time) {
            if (!probed.compareAndSet(false, true)) {
                return;
            }
            background("mnemic-probe-", address, () -> {
                try {
                    // Closing the pool interrupts the probe, and says nothing of the server.
                    if (connection.answering()
                            && connection.probe(time) < 0
                            && !Thread.currentThread().isInterrupted()) {
                        connection.giveUp(new TimeoutException("The server sent nothing in the time for a sign of life"
                                + " while an answer was due, neither a Pong nor anything else."));
                    }
                } finally {
                    probed.set(false);
                }
            });
        }
    }

    /** The one connection that watches a server: it holds no database, and every report and every Pong comes on it. */
    private final class Watch implements WireConnection.Listener {
        final GroupRules.Check check;
        GroupServer server;
        private @Nullable Thread opening;
        private @Nullable WireConnection connection;
        private boolean stopped;

        Watch(GroupRules.Check check) {
            this.check = check;
            this.server = check.server();
        }

        private GroupRules.Link link() {
            return new GroupRules.Link(check.server(), check.address(), check.number(), false);
        }

        /** Begins the check. Called under the lock. */
        void start(@Nullable String fingerprint) {
            opening = background("mnemic-watch-", check.address(), () -> open(fingerprint));
        }

        private void open(@Nullable String fingerprint) {
            WireConnection opened;
            try {
                opened = WireConnection.open(
                        url.serverLevelAt(check.address()),
                        watching,
                        new WireConnection.Opening(
                                ConnectRequest.SERVED_HERE, fingerprint, Duration.ofMillis(timers.checkMs())));
            } catch (RuntimeException failure) {
                failed(kind(failure), failure);
                return;
            }
            boolean kept = tell(now -> {
                opening = null;
                if (stopped) {
                    return false;
                }
                connection = opened;
                report(now, opened.listen(this), true);
                return !stopped;
            });
            if (!kept) {
                opened.close();
            } else if (!opened.isOpen()) {
                ended();
            }
        }

        /** Tells the rules a report of the watch. Called under the lock. */
        private void report(long now, @Nullable ServerReport report, boolean opened) {
            GroupServer answered =
                    report == null ? rules.noReport(now, link()) : rules.report(now, link(), report, opened);
            if (answered == null) {
                stop();
            } else {
                server = answered;
            }
        }

        private void failed(Failure how, Throwable cause) {
            tell(now -> {
                opening = null;
                if (!stopped) {
                    stopped = true;
                    watches.remove(check.number());
                    rules.failed(now, link(), how, null, cause);
                }
                return null;
            });
        }

        @Override
        public void told(ServerReport report) {
            tell(now -> {
                if (!stopped) {
                    report(now, report, false);
                }
                return null;
            });
        }

        @Override
        public void ended() {
            WireConnection ended = connection;
            if (ended != null) {
                Throwable cause = ended.endedBy();
                failed(
                        ended.endedByServer() ? Failure.ENDED : Failure.WATCH_ENDED,
                        cause == null ? new TimeoutException("The connection ended.") : cause);
            }
        }

        @Override
        public void answered(WireConnection.Answered answered) {
            // A watch runs no statement.
        }

        /** Asks at once, with the short time for a sign of life, as {@link Member#probeShort}. Called under the lock. */
        void pingShort() {
            Duration time = Duration.ofMillis(timers.shortPongMs());
            WireConnection pinged = connection;
            if (pinged != null && !pinged.hurry(time)) {
                ping(time);
            }
        }

        /** Measures a round trip; without an answer the watch ends. Called under the lock. */
        void ping(Duration time) {
            WireConnection pinged = connection;
            if (pinged == null) {
                return;
            }
            background("mnemic-ping-", check.address(), () -> {
                long nanos = pinged.probe(time);
                if (nanos >= 0) {
                    tell(now -> {
                        if (!stopped) {
                            rules.pong(now, server, nanos / 1e6);
                        }
                        return null;
                    });
                } else if (pinged.isOpen()) {
                    failed(Failure.PING, new TimeoutException("The server answered no Ping in time."));
                    pinged.close();
                }
            });
        }

        /** Ends the check or the watch, which tells nothing any more. Called under the lock. */
        void stop() {
            stopped = true;
            watches.remove(check.number());
            Thread running = opening;
            if (running != null && running != Thread.currentThread()) {
                running.interrupt();
            }
            WireConnection open = connection;
            if (open != null) {
                closeLater(open);
            }
        }
    }

    private final ConnectionUrl url;
    private final PoolOptions options;
    private final Settings settings;
    private final GroupTimers timers;
    private final ConnectionOptions watching;
    private final boolean trustsFingerprints;
    private final @Nullable Instrumentation instrumentation;

    /** What observes the connections to each address, by its key; the first address's begins with the pool. */
    private final Map<String, Instrumentation.PoolInstruments> instruments = new ConcurrentHashMap<>();

    /** What observes the choice of servers. */
    private final Instrumentation.@Nullable ServerGroupInstruments choices;

    /** The id of the server that took writes last. */
    private @Nullable String writableId;

    /** What ends early when the pool closes: the pauses between two attempts. */
    private final Map<Object, Runnable> onClose = new HashMap<>();

    private final long origin = System.nanoTime();

    private final ReentrantLock lock = new ReentrantLock();
    private final Condition returned = lock.newCondition();
    private final GroupRules rules;
    private final Set<ServerPool> pools = new LinkedHashSet<>();
    private final Map<Long, Watch> watches = new HashMap<>();
    private final Set<Member> leased = new LinkedHashSet<>();

    /** The callers that wait, for a server or for a connection. */
    private final Set<Caller> waiting = new LinkedHashSet<>();

    /** The threads that run for the pool, and whether closing it interrupts each. */
    private final Map<Thread, Boolean> threads = new HashMap<>();

    private final ConcurrentLinkedQueue<WireConnection.Answered> noted = new ConcurrentLinkedQueue<>();
    private final AtomicInteger notedSize = new AtomicInteger();
    private final ScheduledThreadPoolExecutor scheduler;
    private @Nullable ScheduledFuture<?> timer;
    private long timerDue = GroupRules.NEVER;
    private @Nullable List<PoolServer> untold;
    private boolean telling;
    private boolean closed;

    /** Whether a server told of the pool's group, and the pool follows it. */
    private volatile boolean following;

    ServerConnections(
            ConnectionUrl url,
            PoolOptions options,
            Settings settings,
            ScheduledThreadPoolExecutor scheduler,
            @Nullable Instrumentation instrumentation) {
        this.url = url;
        this.options = options;
        this.settings = settings;
        this.timers = options.timers();
        this.scheduler = scheduler;
        this.watching = options.connection().watching(Duration.ofMillis(timers.signInMs()));
        this.trustsFingerprints = url.tls()
                && !io.mnemic.client.internal.transport.Tls.fingerprints(
                                url, options.connection().tls())
                        .isEmpty();
        this.rules = new GroupRules(new GroupRules.Options(
                settings.addresses(),
                settings.direct(),
                settings.group(),
                options.ownWrites(),
                trustsFingerprints,
                timers,
                () -> 0.5 + ThreadLocalRandom.current().nextDouble() / 2));
        this.instrumentation = instrumentation;
        this.choices = instrumentation == null ? null : instrumentation.startServerGroup();
        instruments(url.address());
    }

    // What the pool asks

    /** Whether the pool follows a server group, so that a call goes to a fitting server and may be sent again. */
    boolean following() {
        return following;
    }

    Settings settings() {
        return settings;
    }

    /** The connections and waiting callers now. */
    PoolStatistics statistics() {
        lock.lock();
        try {
            int idle = 0;
            int used = 0;
            for (ServerPool pool : pools) {
                idle += pool.idle.size();
                used += used(pool);
            }
            return new PoolStatistics(idle, used, waiting.size(), options.maxSize());
        } finally {
            lock.unlock();
        }
    }

    /** The servers known now. */
    List<PoolServer> servers() {
        lock.lock();
        try {
            return view();
        } finally {
            lock.unlock();
        }
    }

    /** The highest position of the pool's database any answer told, or {@code null}. */
    @Nullable
    Position position() {
        return this.<@Nullable Position>tell(now -> rules.position(url.boundDatabase()));
    }

    /**
     * What observes the connections to an address, begun with the first of them. Never called under the lock, which reading
     * the counts takes.
     */
    private Instrumentation.@Nullable PoolInstruments instruments(Address address) {
        Instrumentation observer = instrumentation;
        return observer == null
                ? null
                : instruments.computeIfAbsent(
                        address.key(),
                        key -> observer.startPool(new Instrumentation.PoolInfo(
                                options.name().orElse(address.text() + "/" + url.boundDatabase()),
                                address.host(),
                                address.port(),
                                url.boundDatabase(),
                                options.maxSize(),
                                () -> statistics(address))));
    }

    /** The connections to one address and the callers that wait for one; those that wait for a server count at the first. */
    private PoolStatistics statistics(Address address) {
        lock.lock();
        try {
            int idle = 0;
            int used = 0;
            for (ServerPool pool : pools) {
                for (Member member : pool.members) {
                    if (member.address.same(address)) {
                        if (pool.idle.contains(member)) {
                            idle++;
                        } else {
                            used++;
                        }
                    }
                }
            }
            int pending = 0;
            for (Caller call : waiting) {
                ServerPool pool = call.queued;
                if (address.same(pool == null ? url.address() : pool.server.address())) {
                    pending++;
                }
            }
            return new PoolStatistics(idle, used, pending, options.maxSize());
        } finally {
            lock.unlock();
        }
    }

    /** What a declared read is sent with now, or {@code null} when it is sent as any statement. */
    Frames.@Nullable ReadBounds bounds(GroupCall call) {
        return tell(now -> rules.bounds(call));
    }

    /** Whether the server that takes writes says that it answers what became of a transaction. */
    boolean answersOutcomes(Member member) {
        lock.lock();
        try {
            ServerReport report = member.pool.server.report();
            return report != null && report.has(ServerReport.TRANSACTION_OUTCOMES);
        } finally {
            lock.unlock();
        }
    }

    /** Whether the server takes writes, as its last report says. */
    boolean takesWrites(Member member) {
        lock.lock();
        try {
            ServerReport report = member.pool.server.report();
            return report != null && report.has(ServerReport.TAKES_WRITES);
        } finally {
            lock.unlock();
        }
    }

    /** Tells the rules that an attempt ended: the pause after it, or {@link GroupRules#NO_MORE}. */
    long ended(Caller call, Member member, SentAgain.Next next, boolean keeps, int attempts) {
        return tell(now -> rules.ended(
                now,
                call,
                member.server(),
                next,
                keeps,
                ThreadLocalRandom.current().nextDouble(),
                attempts));
    }

    /** What a question about a lost {@code COMMIT} told of the position of its writes, {@code null} for nothing. */
    void settled(@Nullable Long position, long askedAt) {
        note(new WireConnection.Answered(position == null ? -1 : position, false, askedAt, System.nanoTime()));
    }

    /** A caller for an attempt of a declared read, or of any other work. */
    Caller caller(@Nullable Reads reads, long stalenessMs, @Nullable Position after) {
        return new Caller(lock.newCondition(), reads, stalenessMs, after, url.boundDatabase());
    }

    /** The group the pool's servers told of, or {@code null}. */
    @Nullable
    UUID group() {
        lock.lock();
        try {
            return rules.toldGroup();
        } finally {
            lock.unlock();
        }
    }

    // Leasing

    /**
     * Leases a connection to a server that fits the caller, waiting for one as long as the rules say.
     *
     * @param before the attempt before, of which {@link #ended} told, or {@code null} for the first
     */
    Member take(Caller call, @Nullable Caller before, Limits limits) {
        long started = System.nanoTime();
        CancelHandle cancel = limits.cancel();
        Runnable detach = cancel == null ? () -> {} : cancel.attach(() -> wake(call));
        try {
            if (before != null) {
                call.ended = before.ended;
                call.server = before.server;
            }
            ask(call, before);
            while (true) {
                Member member = await(call, started, limits);
                if (member == null) {
                    member = openHere(call);
                    if (member == null) {
                        continue;
                    }
                } else {
                    boolean fresh = member.fresh;
                    if (!usable(member)) {
                        discard(member);
                        if (fresh) {
                            // One that was idle for a while says nothing about the next one. A server that ends each
                            // session as it begins gets a pause.
                            call.ended = new ConnectionException(
                                    "The connection ended before anything was sent on it.",
                                    RequestOutcome.NOT_SENT,
                                    member.connection.endedBy());
                            call.server = member.server();
                            ended(call, member, SentAgain.Next.UNCOUNTED, false, GroupTimers.ATTEMPTS);
                        }
                        ask(call, call);
                        continue;
                    }
                }
                Instrumentation.PoolInstruments observed = instruments(member.address);
                if (observed != null) {
                    observed.acquireWaited(Duration.ofNanos(System.nanoTime() - started));
                }
                chose(call, member.server(), started);
                return member;
            }
        } catch (NoServerException none) {
            if (choices != null) {
                choices.serverWaited(none.waited(), call.declaresRead(), false);
            }
            throw none;
        } finally {
            detach.run();
            leave(call);
        }
    }

    /** Tells of the server a call got, once one was chosen among several. */
    private void chose(Caller call, GroupServer server, long started) {
        if (choices != null && call.chosenAt != 0) {
            choices.serverWaited(Duration.ofNanos(call.chosenAt - started), call.declaresRead(), true);
            if (call.server != null && !call.server.equals(server)) {
                choices.callMoved();
            }
        }
        call.server = server;
    }

    /** A call of the pool that follows several servers failed with an unknown outcome. */
    void outcomeUnknown() {
        if (choices != null && following) {
            choices.outcomeUnknown();
        }
    }

    /** Tells of another server that took over the writes, on a thread of its own. Called under the lock. */
    private void noteWritable() {
        GroupServer writable = rules.writable();
        String id = writable == null ? null : writable.id();
        if (choices == null || id == null || id.equals(writableId)) {
            return;
        }
        if (writableId != null) {
            try {
                scheduler.execute(choices::writableServerChanged);
            } catch (RejectedExecutionException closing) {
                // A pool that closes tells nothing any more.
            }
        }
        writableId = id;
    }

    private void ask(Caller call, @Nullable Caller before) {
        tell(now -> {
            if (closed) {
                throw new IllegalStateException("The pool is closed.");
            }
            call.asking = true;
            rules.choose(now, call, before);
            return null;
        });
    }

    private void wake(Caller call) {
        lock.lock();
        try {
            call.changed.signal();
        } finally {
            lock.unlock();
        }
    }

    /**
     * Waits until the caller has a connection, which is then leased to it, or may open one itself, for which it gets
     * {@code null}.
     */
    private @Nullable Member await(Caller call, long started, Limits limits) {
        lock.lock();
        try {
            while (true) {
                Member handed = call.handed;
                if (handed != null) {
                    call.handed = null;
                    return handed;
                }
                if (call.turn != null) {
                    return null;
                }
                if (closed) {
                    throw closedWhileWaiting();
                }
                GroupCall.Given given = Objects.requireNonNull(call.given());
                if (given instanceof GroupCall.Failed failed) {
                    if (call.fullSince != 0 && failed.why() == GroupCall.Reason.OPENING && failed.cause() == null) {
                        // The time to choose a server ended in the line of a full pool, which is what kept the call.
                        throw exhausted(call, call.fullSince);
                    }
                    throw failure(call, failed, started);
                }
                boolean alone = rules.alone();
                if (alone || !(given instanceof GroupCall.Chosen)) {
                    call.chosenAt = 0;
                }
                if (given instanceof GroupCall.Chosen chosen) {
                    if (!alone && (call.chosenAt == 0 || !chosen.server().equals(call.chosen))) {
                        call.chosen = chosen.server();
                        call.chosenAt = System.nanoTime();
                    }
                    ServerPool pool = poolOf(chosen.server());
                    if (call.queued != null && (call.queued != pool || call.through != chosen.through())) {
                        unqueue(call);
                    }
                    if (call.queued == null) {
                        Member idle = pool.takeIdle(chosen.through());
                        if (idle != null) {
                            lease(call, idle);
                            return idle;
                        }
                        if (alone && pool.open < options.maxSize()) {
                            turn(call, pool);
                            return null;
                        }
                        call.queued = pool;
                        call.through = chosen.through();
                        pool.waiters.addLast(call);
                    }
                    Opening opening = call.opening;
                    if (opening != null && !opening.link.address().same(chosen.address())) {
                        passOn(opening);
                    }
                    more(pool);
                    boolean full = call.opening == null && pool.open - pool.opening >= options.maxSize();
                    call.fullSince = !full ? 0 : call.fullSince == 0 ? System.nanoTime() : call.fullSince;
                } else {
                    unqueue(call);
                    call.fullSince = 0;
                }
                if (!alone) {
                    limits.check(call.sentBefore);
                }
                pause(call, started, alone ? Limits.NONE : limits, alone);
            }
        } finally {
            lock.unlock();
        }
    }

    /** Waits for a signal, or until the first limit of the caller ends. Called under the lock. */
    @SuppressWarnings("WaitNotInLoop") // Its caller loops.
    private void pause(Caller call, long started, Limits limits, boolean alone) {
        long since = alone ? started : call.fullSince;
        long left = Long.MAX_VALUE;
        if (alone || since != 0) {
            left = since + options.acquireTimeout().toNanos() - System.nanoTime();
            if (left <= 0) {
                throw exhausted(call, since);
            }
        }
        if (limits.timeout() != null) {
            left = Math.min(left, Math.max(1, limits.deadline() - System.nanoTime()));
        }
        waiting.add(call);
        try {
            if (left == Long.MAX_VALUE) {
                call.changed.await();
            } else {
                call.changed.awaitNanos(left);
            }
        } catch (InterruptedException interruption) {
            Thread.currentThread().interrupt();
            throw new CancelledException("The acquire was interrupted while it waited.", null, interruption);
        } finally {
            waiting.remove(call);
        }
    }

    /** The failure of a caller that waited in the line of a full pool until its time ended. Called under the lock. */
    private PoolExhaustedException exhausted(Caller call, long since) {
        ServerPool pool = call.queued;
        Instrumentation.PoolInstruments observed =
                instruments.get((pool == null ? url.address() : pool.server.address()).key());
        if (observed != null) {
            observed.acquireTimedOut();
        }
        String name = pool == null || rules.alone()
                ? url.authority()
                : pool.server.address().text();
        return new PoolExhaustedException(
                name + "/" + url.boundDatabase(), options.maxSize(), Duration.ofNanos(System.nanoTime() - since));
    }

    private static IllegalStateException closedWhileWaiting() {
        return new IllegalStateException("The pool closed while the acquire waited.");
    }

    /** Why a caller got no server, as the application sees it. Called under the lock. */
    private RuntimeException failure(Caller call, GroupCall.Failed failed, long started) {
        Throwable cause = failed.cause();
        return switch (failed.why()) {
            case CLOSED -> closedWhileWaiting();
            case AFTER ->
                new IllegalArgumentException(
                        "The position to read after belongs to another server group or database than"
                                + " this pool, or its server belongs to no group; nothing was sent.");
            case NO_WRITABLE_SERVER, NO_READABLE_SERVER, NO_SERVER_ANSWERED, SERVERS_NOT_ONE_GROUP ->
                new NoServerException(
                        failed.why().name(),
                        Duration.ofNanos(System.nanoTime() - started),
                        view(),
                        !call.sentBefore,
                        call.ended);
            case LAST -> Objects.requireNonNull(call.ended);
            default -> {
                Throwable known = cause == null ? call.lastFailure : cause;
                if (known instanceof MnemicException failure) {
                    yield WireConnection.forCaller(failure);
                }
                if (known instanceof RuntimeException failure) {
                    yield failure;
                }
                yield new ConnectionException(
                        "No connection opened within the " + timers.selectMs() + " ms a call waits for a server.",
                        RequestOutcome.NOT_SENT,
                        known);
            }
        };
    }

    /** Takes a place in the pool for a connection the caller opens itself. Called under the lock. */
    private void turn(Caller call, ServerPool pool) {
        pool.open++;
        pool.opening++;
        call.turn = pool;
        call.queued = null;
    }

    /** Opens a connection on the caller's own thread; {@code null} when the caller has to choose again. */
    private @Nullable Member openHere(Caller call) {
        Opening opening;
        lock.lock();
        try {
            ServerPool pool = Objects.requireNonNull(call.turn);
            call.turn = null;
            opening = opening(pool, call);
        } finally {
            lock.unlock();
        }
        WireConnection connection;
        try {
            connection = dial(opening);
        } catch (RuntimeException failure) {
            boolean interrupted = failure instanceof CancelledException;
            notOpened(opening, failure, !interrupted);
            lock.lock();
            try {
                if (interrupted || call.given() instanceof GroupCall.Failed) {
                    throw failure;
                }
            } finally {
                lock.unlock();
            }
            return null;
        }
        return opened(opening, connection, call);
    }

    private Opening opening(ServerPool pool, Caller call) {
        boolean through = call.given() instanceof GroupCall.Chosen chosen && chosen.through();
        GroupRules.Link link = new GroupRules.Link(pool.server, pool.server.address(), 0, through);
        Opening opening = new Opening(pool, link, rules.trusts(pool.server), call);
        pool.openings.add(opening);
        call.opening = opening;
        return opening;
    }

    private WireConnection dial(Opening opening) {
        return WireConnection.open(
                url.at(opening.link.address()),
                options.connection(),
                new WireConnection.Opening(
                        opening.link.through() ? 0 : ConnectRequest.SERVED_HERE, opening.fingerprint, null));
    }

    /**
     * A connection opened: it goes to the pool of the server that answered.
     *
     * @param here the caller whose thread opened it, or {@code null}
     * @return the connection when that caller keeps it
     */
    private @Nullable Member opened(Opening opening, WireConnection connection, @Nullable Caller here) {
        Instrumentation.PoolInstruments observed = instruments(opening.link.address());
        if (observed != null) {
            observed.connectionCreated(Duration.ofNanos(System.nanoTime() - opening.started));
        }
        Member member = new Member(connection, opening);
        boolean ends = false;
        Member kept = null;
        lock.lock();
        try {
            ServerPool pool = opening.pool;
            if (!pool.openings.remove(opening)) {
                ends = true;
                return null;
            }
            pool.opening--;
            disown(opening);
            GroupServer server = null;
            if (!closed) {
                long now = now();
                ServerReport report = connection.listen(member);
                server = report == null
                        ? rules.noReport(now, opening.link)
                        : rules.report(now, opening.link, report, true);
            }
            if (server == null) {
                pool.open--;
                ends = true;
            } else {
                ServerPool home = poolOf(server);
                pool.open--;
                home.open++;
                member.pool = home;
                home.members.add(member);
            }
            decide();
            if (server != null) {
                if (following) {
                    connection.followServers();
                }
                if (here != null
                        && here.given() instanceof GroupCall.Chosen chosen
                        && chosen.server() == server
                        && chosen.through() == member.through) {
                    lease(here, member);
                    kept = member;
                } else {
                    place(member);
                }
            }
            more(pool);
            returned.signalAll();
            if (closed && here != null) {
                throw closedWhileWaiting();
            }
        } finally {
            lock.unlock();
            if (ends) {
                connection.close();
            }
        }
        if (!connection.isOpen()) {
            member.ended();
        }
        return kept;
    }

    /** A connection could not be opened. */
    private void notOpened(Opening opening, RuntimeException failure, boolean tell) {
        tell(now -> {
            ServerPool pool = opening.pool;
            if (!pool.openings.remove(opening)) {
                return null;
            }
            pool.open--;
            pool.opening--;
            Caller owner = opening.owner;
            disown(opening);
            if (tell && !closed) {
                if (owner != null) {
                    owner.lastFailure = failure;
                    owner.chosenAt = 0;
                }
                rules.failed(now, opening.link, kind(failure), owner != null && owner.asking ? owner : null, failure);
                decide();
            }
            more(pool);
            returned.signalAll();
            return null;
        });
    }

    /**
     * Ends the openings at a server that stopped fitting. How they end says nothing any more about the server, which may be
     * well again by then, nor about the callers that waited for them. Called under the lock.
     */
    private void endOpenings(ServerPool pool) {
        for (Opening opening : pool.openings) {
            pool.open--;
            pool.opening--;
            disown(opening);
            if (opening.thread != null && opening.thread != Thread.currentThread()) {
                opening.thread.interrupt();
            }
        }
        pool.openings.clear();
        returned.signalAll();
    }

    private static void disown(Opening opening) {
        Caller owner = opening.owner;
        if (owner != null && owner.opening == opening) {
            owner.opening = null;
        }
        opening.owner = null;
    }

    /** Gives an opening whose caller needs it no more to the first one in line that has none. Called under the lock. */
    private static void passOn(Opening opening) {
        disown(opening);
        for (Caller waiter : opening.pool.waiters) {
            if (waiter.opening == null
                    && waiter.through == opening.link.through()
                    && waiter.given() instanceof GroupCall.Chosen chosen
                    && chosen.address().same(opening.link.address())) {
                opening.owner = waiter;
                waiter.opening = opening;
                return;
            }
        }
    }

    /** What a failure to open a connection says. */
    private static Failure kind(Throwable failure) {
        for (Throwable each = failure; each != null; each = each.getCause()) {
            if (each instanceof CertificateException) {
                return Failure.CERTIFICATE;
            }
        }
        if (failure instanceof SessionTerminatedException || failure instanceof SessionEndedException) {
            return Failure.ENDED;
        }
        if (failure instanceof ServerException refused) {
            if (refused.code().equals("AUTHENTICATION_FAILED")) {
                return Failure.CREDENTIALS;
            }
            return refused.errorClass() == ErrorClass.TRANSIENT || refused.errorClass() == ErrorClass.RESOURCE_PRESSURE
                    ? Failure.REFUSED_FOR_NOW
                    : Failure.REFUSED_CONNECT;
        }
        return Failure.OPENING;
    }

    /** Lets those in line have what the pool has room for. Called under the lock. */
    private void more(ServerPool pool) {
        if (closed) {
            return;
        }
        boolean alone = rules.alone();
        while (pool.open < options.maxSize() && (alone || pool.opening < OPENINGS)) {
            Caller next = null;
            for (Caller waiter : pool.waiters) {
                if (waiter.opening == null && wants(waiter, pool, waiter.through)) {
                    next = waiter;
                    break;
                }
            }
            if (next == null) {
                return;
            }
            if (alone) {
                pool.waiters.remove(next);
                turn(next, pool);
                next.changed.signal();
                continue;
            }
            pool.open++;
            pool.opening++;
            Opening opening = opening(pool, next);
            opening.thread = background("mnemic-opening-", opening.link.address(), () -> openFor(opening));
        }
    }

    private void openFor(Opening opening) {
        WireConnection connection;
        try {
            connection = dial(opening);
        } catch (RuntimeException failure) {
            notOpened(opening, failure, !(failure instanceof CancelledException));
            return;
        }
        opened(opening, connection, null);
    }

    private static boolean wants(Caller call, ServerPool pool, boolean through) {
        return call.given() instanceof GroupCall.Chosen chosen
                && chosen.server() == pool.server
                && chosen.through() == through;
    }

    /** Leases a connection to a caller, which asks the rules nothing more. Called under the lock. */
    private void lease(Caller call, Member member) {
        unqueue(call);
        leased.add(member);
        if (call.asking) {
            call.asking = false;
            rules.left(now(), call);
        }
        rules.inUse(member.pool.server, used(member.pool));
        decide();
    }

    /** Gives a connection nobody holds to the first caller in line for one, or keeps it idle. Called under the lock. */
    private void place(Member member) {
        ServerPool pool = member.pool;
        for (Caller waiter : pool.waiters) {
            if (waiter.through == member.through && wants(waiter, pool, member.through)) {
                lease(waiter, member);
                member.fresh = true;
                waiter.handed = member;
                waiter.changed.signal();
                return;
            }
        }
        member.idleSince = System.nanoTime();
        member.fresh = false;
        pool.idle.addFirst(member);
        rules.inUse(pool.server, used(pool));
    }

    /** The caller stands in no line any more. Called under the lock. */
    private void unqueue(Caller call) {
        ServerPool pool = call.queued;
        if (pool != null) {
            pool.waiters.remove(call);
            call.queued = null;
        }
        Opening opening = call.opening;
        if (opening != null) {
            passOn(opening);
        }
    }

    /** The caller has its connection, or gave up: what it was handed meanwhile goes to the next one. */
    private void leave(Caller call) {
        tell(now -> {
            unqueue(call);
            Member handed = call.handed;
            if (handed != null) {
                call.handed = null;
                leased.remove(handed);
                place(handed);
            }
            ServerPool turn = call.turn;
            if (turn != null) {
                call.turn = null;
                turn.open--;
                turn.opening--;
                more(turn);
            }
            if (call.asking) {
                call.asking = false;
                rules.left(now, call);
            }
            return null;
        });
    }

    /** Whether a connection can serve a caller: one that was idle a while answers a Ping first. */
    private boolean usable(Member member) {
        if (!member.connection.reusable()) {
            return false;
        }
        if (member.fresh) {
            return true;
        }
        boolean recent = System.nanoTime() - member.connection.lastRead()
                < options.healthCheckBypass().toNanos();
        return recent || member.connection.healthy(options.healthCheckTimeout());
    }

    /** Gives a leased connection to its caller for good: the pool knows nothing of it any more. */
    WireConnection keep(Member member) {
        lock.lock();
        try {
            leased.remove(member);
            remove(member);
        } finally {
            lock.unlock();
        }
        member.connection.leavePool();
        return member.connection;
    }

    /** Closes a connection taken for a caller that cannot serve it. */
    private void discard(Member member) {
        member.connection.close();
        lock.lock();
        try {
            leased.remove(member);
            remove(member);
        } finally {
            lock.unlock();
        }
    }

    /** A holder gives a connection back: it goes to the next caller, stays idle, or closes. */
    void giveBack(Member member, long leasedAt) {
        WireConnection connection = member.connection;
        Instrumentation.PoolInstruments observed = instruments(member.address);
        if (observed != null) {
            observed.connectionUsed(Duration.ofNanos(System.nanoTime() - leasedAt));
        }
        // A connection with a request still unanswered is closed, so nothing one holder sent reaches the next.
        boolean keep = connection.reusable() && !connection.answering();
        if (keep && connection.sessionDirty()) {
            keep = WireConnection.withInterruptSetAside(() -> connection.resetWithin(options.resetTimeout()))
                    && connection.reusable();
        }
        boolean close = !keep;
        lock.lock();
        try {
            drain();
            leased.remove(member);
            if (keep && !closed && stays(member)) {
                place(member);
            } else {
                close = true;
                remove(member);
            }
            returned.signalAll();
        } finally {
            lock.unlock();
        }
        if (close) {
            connection.close();
        }
    }

    /** Whether a connection that comes back may serve another caller. Called under the lock. */
    private boolean stays(Member member) {
        GroupServer server = member.pool.server;
        if (member.givenUp || server.gone()) {
            return false;
        }
        if (rules.alone()) {
            return true;
        }
        boolean out = server.state() == GroupServer.State.DOWN || server.state() == GroupServer.State.REFUSED;
        return !out && !(member.through && rules.writable() != null);
    }

    /** Takes a connection out of its pool, whose place the next in line may take. Called under the lock. */
    private void remove(Member member) {
        ServerPool pool = member.pool;
        if (pool.members.remove(member)) {
            pool.idle.remove(member);
            pool.open--;
            rules.inUse(pool.server, used(pool));
            more(pool);
            if (pool.open == 0 && pool.server.gone()) {
                pools.remove(pool);
            }
        }
        returned.signalAll();
    }

    /** Takes an idle connection out of its pool and closes it. Called under the lock. */
    private void drop(Member member) {
        remove(member);
        closeLater(member.connection);
    }

    /** A connection turned out to lead to another server. Called under the lock. */
    private void move(Member member, GroupServer server) {
        ServerPool before = member.pool;
        boolean idle = before.idle.contains(member);
        if (!before.members.contains(member)) {
            return;
        }
        remove(member);
        ServerPool home = poolOf(server);
        member.pool = home;
        home.members.add(member);
        home.open++;
        if (idle) {
            place(member);
        } else {
            rules.inUse(server, used(home));
        }
    }

    private int used(ServerPool pool) {
        return pool.open - pool.idle.size() - pool.opening;
    }

    /** The pool of a server, made when it is first used. Called under the lock. */
    private ServerPool poolOf(GroupServer server) {
        if (server.pool() instanceof ServerPool pool) {
            return pool;
        }
        ServerPool pool = new ServerPool(server);
        server.pool(pool);
        pools.add(pool);
        return pool;
    }

    /** Closes the idle connections past the idle timeout, and those whose session ended while they sat idle. */
    void evict() {
        long now = System.nanoTime();
        long timeout = options.idleTimeout().toNanos();
        List<WireConnection> evicted = new ArrayList<>();
        boolean alone;
        lock.lock();
        try {
            drain();
            alone = rules.alone();
            for (ServerPool pool : List.copyOf(pools)) {
                for (Member member : List.copyOf(pool.idle)) {
                    boolean expired = timeout > 0 && now - member.idleSince >= timeout;
                    if (expired || !member.connection.reusable()) {
                        remove(member);
                        evicted.add(member.connection);
                    }
                }
            }
        } finally {
            lock.unlock();
        }
        // Closing waits for the connection's reader, which the timers of several servers cannot.
        evicted.forEach(alone ? WireConnection::close : this::closeLater);
    }

    // The rules

    /** The time of the rules in milliseconds, which never goes back. */
    private long now() {
        return at(System.nanoTime());
    }

    private long at(long nanoTime) {
        return Math.floorDiv(nanoTime - origin, 1_000_000L);
    }

    /** Runs what tells the rules of an event, under the lock, and does what they decide. */
    private <T extends @Nullable Object> T tell(Function<Long, T> event) {
        lock.lock();
        try {
            drain();
            T result = event.apply(now());
            decide();
            return result;
        } finally {
            lock.unlock();
        }
    }

    /** Notes what an answer told of positions, which takes no lock, since the connection's own is held. */
    private void note(WireConnection.Answered answered) {
        noted.add(answered);
        if (notedSize.incrementAndGet() == NOTED) {
            try {
                scheduler.execute(() -> tell(now -> null));
            } catch (RejectedExecutionException closing) {
                // A pool that closes reads nothing any more.
            }
        }
    }

    /** Tells the rules the positions noted since the last time. Called under the lock. */
    private void drain() {
        for (WireConnection.Answered next = noted.poll(); next != null; next = noted.poll()) {
            notedSize.decrementAndGet();
            if (next.position() < 0) {
                rules.positionLost(at(next.at()), url.boundDatabase(), next.at() - origin);
            } else {
                rules.positioned(
                        at(next.at()), url.boundDatabase(), next.position(), next.current(), next.sentAt() - origin);
            }
        }
    }

    /** Does what the rules decided. Nothing here waits: what does runs on a thread of its own. Called under the lock. */
    private void decide() {
        GroupRules.Decisions decisions = rules.decisions();
        boolean follows = !settings.direct() && rules.toldGroup() != null;
        if (follows && !following) {
            pools.forEach(pool -> pool.members.forEach(member -> member.connection.followServers()));
        }
        following = follows;
        noteWritable();
        for (GroupRules.Check check : decisions.checks()) {
            Watch watch = new Watch(check);
            watches.put(check.number(), watch);
            watch.start(rules.trusts(check.server()));
        }
        for (Long number : decisions.closeWatches()) {
            Watch watch = watches.get(number);
            if (watch != null) {
                watch.stop();
            }
        }
        Duration time = Duration.ofMillis(timers.pongMs());
        for (GroupServer server : decisions.pings()) {
            watchesOf(server).forEach(watch -> watch.ping(time));
            leasedAt(server).forEach(member -> member.probe(time));
        }
        for (GroupServer server : decisions.probes()) {
            leasedAt(server).forEach(member -> member.probe(time));
        }
        for (GroupServer server : decisions.shortProbes()) {
            watchesOf(server).forEach(Watch::pingShort);
            leasedAt(server).forEach(Member::probeShort);
        }
        if (!rules.alone()) {
            pools.stream()
                    .filter(pool -> !pool.openings.isEmpty() && pool.server.state() != GroupServer.State.UP)
                    .forEach(this::endOpenings);
        }
        decisions.closeIdle().forEach(server -> closeIdle(server, false));
        decisions.forgotten().forEach(server -> closeIdle(server, false));
        decisions.closeThrough().forEach(server -> closeIdle(server, true));
        for (GroupCall call : decisions.given()) {
            ((Caller) call).changed.signal();
        }
        if (decisions.changed()) {
            changed();
        }
        schedule();
    }

    private List<Watch> watchesOf(GroupServer server) {
        return watches.values().stream()
                .filter(watch -> watch.server.equals(server))
                .toList();
    }

    private List<Member> leasedAt(GroupServer server) {
        return server.pool() instanceof ServerPool pool
                ? pool.members.stream().filter(leased::contains).toList()
                : List.of();
    }

    private void closeIdle(GroupServer server, boolean onlyThrough) {
        if (server.pool() instanceof ServerPool pool) {
            for (Member member : List.copyOf(pool.idle)) {
                if (!onlyThrough || member.through) {
                    drop(member);
                }
            }
            if (pool.open == 0 && server.gone()) {
                pools.remove(pool);
            }
        }
    }

    /** Sets the one timer to the next moment the rules have something to do. Called under the lock. */
    private void schedule() {
        long due = closed ? GroupRules.NEVER : rules.nextDue();
        if (due == timerDue) {
            return;
        }
        timerDue = due;
        ScheduledFuture<?> before = timer;
        if (before != null) {
            before.cancel(false);
        }
        timer = null;
        if (due != GroupRules.NEVER) {
            long wait = Math.max(0, origin + due * 1_000_000L - System.nanoTime());
            try {
                timer = scheduler.schedule(() -> onTime(due), wait, TimeUnit.NANOSECONDS);
            } catch (RejectedExecutionException closing) {
                timer = null;
            }
        }
    }

    private void onTime(long due) {
        tell(now -> {
            if (timerDue == due) {
                timerDue = GroupRules.NEVER;
                timer = null;
            }
            rules.advance(now);
            return null;
        });
    }

    // What the application sees

    private List<PoolServer> view() {
        long now = now();
        List<PoolServer> view = new ArrayList<>();
        for (GroupRules.Seen seen : rules.view()) {
            GroupServer server = seen.server();
            Throwable failure = server.lastFailure();
            boolean told = seen.epoch() >= 0;
            view.add(new PoolServer(
                    seen.id(),
                    seen.address().text(),
                    PoolServer.State.valueOf(seen.state().name()),
                    seen.takesWrites(),
                    told ? seen.epoch() : null,
                    !told || seen.stalenessMs() == ServerReport.STALENESS_UNKNOWN
                            ? null
                            : Duration.ofMillis(seen.stalenessMs()),
                    seen.reason().isEmpty() ? null : seen.reason(),
                    Double.isNaN(server.roundTripMs()) ? null : Duration.ofNanos((long) (server.roundTripMs() * 1e6)),
                    failure == null
                            ? null
                            : Objects.requireNonNullElse(
                                    failure.getMessage(), failure.getClass().getSimpleName()),
                    failure == null ? null : Duration.ofMillis(Math.max(0, now - server.lastFailureAt()))));
        }
        return List.copyOf(view);
    }

    /** The servers changed: the application is told on a thread of its own, one call at a time. Called under the lock. */
    private void changed() {
        Consumer<? super List<PoolServer>> listener = options.onServersChanged().orElse(null);
        if (listener == null || closed) {
            return;
        }
        untold = view();
        if (!telling) {
            telling = true;
            start("mnemic-servers-changed", false, () -> tellListener(listener));
        }
    }

    private void tellListener(Consumer<? super List<PoolServer>> listener) {
        while (true) {
            List<PoolServer> next;
            lock.lock();
            try {
                next = untold;
                untold = null;
                if (next == null || closed) {
                    telling = false;
                    return;
                }
            } finally {
                lock.unlock();
            }
            try {
                listener.accept(next);
            } catch (Throwable dropped) {
                // Whatever a listener throws, an error or what Kotlin throws unchecked too, ends neither the thread
                // that
                // calls it nor the views that follow.
            }
        }
    }

    // Threads and closing

    /** The threads that run for the pool now, for tests. */
    int running() {
        lock.lock();
        try {
            return threads.size();
        } finally {
            lock.unlock();
        }
    }

    private Thread background(String name, Address address, Runnable task) {
        return start(name + address.text(), true, task);
    }

    /** Starts a virtual thread that closing the pool waits for. Called under the lock. */
    private Thread start(String name, boolean interrupted, Runnable task) {
        Thread thread = Thread.ofVirtual().name(name).unstarted(() -> {
            try {
                task.run();
            } finally {
                lock.lock();
                try {
                    threads.remove(Thread.currentThread());
                } finally {
                    lock.unlock();
                }
            }
        });
        lock.lock();
        try {
            threads.put(thread, interrupted);
        } finally {
            lock.unlock();
        }
        thread.start();
        return thread;
    }

    /** Closes a connection on a thread of its own, since closing waits for the thread that reads it. */
    private void closeLater(WireConnection connection) {
        start("mnemic-closing", false, connection::close);
    }

    /** Whether the pool was closed. */
    boolean isClosed() {
        lock.lock();
        try {
            return closed;
        } finally {
            lock.unlock();
        }
    }

    /** Ends a connection that only asks a question, on a thread of its own, since the pool closed. */
    void endQuestion(WireConnection connection) {
        start(
                "mnemic-closing",
                false,
                () -> connection.giveUp(new IllegalStateException("The pool closed while a question was under way.")));
    }

    /** Runs something short once the pool closes, or at once when it did, until what this returns takes it back. */
    Runnable onClose(Runnable what) {
        Object key = new Object();
        lock.lock();
        try {
            if (closed) {
                what.run();
            } else {
                onClose.put(key, what);
            }
        } finally {
            lock.unlock();
        }
        return () -> {
            lock.lock();
            try {
                onClose.remove(key);
            } finally {
                lock.unlock();
            }
        };
    }

    /**
     * Refuses the waiting and later callers, closes the watches and the idle connections, waits for every lease to come
     * back, and once the timeout passed closes the connections still leased; no connection and no thread is left behind.
     */
    void close(Duration timeout) {
        closeConnections(timeout);
        instruments.values().forEach(Instrumentation.PoolInstruments::close);
    }

    private void closeConnections(Duration timeout) {
        List<WireConnection> closing = new ArrayList<>();
        lock.lock();
        try {
            if (!closed) {
                rules.close(now());
                for (Watch watch : List.copyOf(watches.values())) {
                    watch.stop();
                }
                decide();
                closed = true;
                schedule();
                waiting.forEach(call -> call.changed.signal());
                onClose.values().forEach(Runnable::run);
                for (ServerPool pool : List.copyOf(pools)) {
                    for (Member member : List.copyOf(pool.idle)) {
                        remove(member);
                        closing.add(member.connection);
                    }
                }
                threads.forEach((thread, interrupted) -> {
                    if (interrupted) {
                        thread.interrupt();
                    }
                });
            }
        } finally {
            lock.unlock();
        }
        closing.forEach(WireConnection::close);
        List<Member> stillLeased;
        lock.lock();
        try {
            long deadline = System.nanoTime() + timeout.toNanos();
            while (!leased.isEmpty()) {
                long remaining = deadline - System.nanoTime();
                if (remaining <= 0) {
                    break;
                }
                try {
                    returned.awaitNanos(remaining);
                } catch (InterruptedException interruption) {
                    Thread.currentThread().interrupt();
                    break;
                }
            }
            stillLeased = List.copyOf(leased);
        } finally {
            lock.unlock();
        }
        for (Member member : stillLeased) {
            member.connection.close();
        }
        List<Thread> running;
        lock.lock();
        try {
            running = List.copyOf(threads.keySet());
        } finally {
            lock.unlock();
        }
        WireConnection.withInterruptSetAside(() -> {
            long deadline = System.nanoTime() + ENDING.toNanos();
            for (Thread thread : running) {
                if (thread != Thread.currentThread()) {
                    join(thread, deadline);
                }
            }
            return null;
        });
    }

    private static void join(Thread thread, long deadline) {
        try {
            thread.join(Duration.ofNanos(Math.max(1, deadline - System.nanoTime())));
        } catch (InterruptedException interruption) {
            Thread.currentThread().interrupt();
        }
    }
}
