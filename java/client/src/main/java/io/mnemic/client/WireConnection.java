// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import io.mnemic.client.internal.groups.Position;
import io.mnemic.client.internal.protocol.ClientProtocol;
import io.mnemic.client.internal.protocol.ConnectRequest;
import io.mnemic.client.internal.protocol.Event;
import io.mnemic.client.internal.protocol.Frames;
import io.mnemic.client.internal.protocol.ServerReport;
import io.mnemic.client.internal.protocol.Values;
import io.mnemic.client.internal.transport.ConnectionUrl;
import io.mnemic.client.internal.transport.Sockets;
import io.mnemic.client.internal.transport.Tls;
import io.mnemic.client.schema.ResultSchema;
import java.io.IOException;
import java.io.InputStream;
import java.io.InterruptedIOException;
import java.io.OutputStream;
import java.net.Socket;
import java.net.SocketException;
import java.net.SocketTimeoutException;
import java.security.GeneralSecurityException;
import java.time.Duration;
import java.time.ZoneOffset;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.UUID;
import java.util.concurrent.RejectedExecutionException;
import java.util.concurrent.ScheduledFuture;
import java.util.concurrent.ScheduledThreadPoolExecutor;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.TimeoutException;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.locks.Condition;
import java.util.concurrent.locks.ReentrantLock;
import java.util.function.BooleanSupplier;
import java.util.function.Consumer;
import java.util.function.LongSupplier;
import java.util.function.Supplier;
import org.jspecify.annotations.Nullable;

/**
 * A {@link Connection} over a blocking socket, plain or inside TLS, made for virtual threads: no lock is held across
 * I/O, every lock is a {@link ReentrantLock}, and every thread it starts is virtual.
 *
 * <p>The protocol core decides everything the protocol pages decide; this class moves bytes and waits. One reader
 * thread reads the socket, feeds the core under {@link #lock} and hands each event to the request it answers; it stops
 * reading while a result's unread rows fill their buffer. A caller writes what the core queued under
 * {@link #writeLock}, draining the core under {@link #lock} so bytes leave in the core's order; a thread that must not
 * block on a write, the reader or a timer, hands the write to a new virtual thread. One scheduler thread runs the
 * request timeouts, the cancellation grace and the heartbeat. Locks are taken in the order {@link #writeLock}, then
 * {@link #lock}, then a {@link CancelHandle}'s own.
 */
final class WireConnection implements Connection {
    private enum Reason {
        CANCEL,
        TIMEOUT,
        INTERRUPT,
        CLOSE
    }

    private final ConnectionUrl url;
    private final ConnectionOptions options;
    private final Socket socket;
    private final InputStream in;
    private final OutputStream out;
    private final ReentrantLock lock = new ReentrantLock();
    private final Condition readable = lock.newCondition();

    /**
     * What the reader read last while the handler of statement answers runs, which no caller sees before it returned, unless
     * its caller stops waiting or the connection ends; guarded by {@link #lock}.
     */
    private List<Event> held = List.of();

    private final ReentrantLock writeLock = new ReentrantLock();
    private final ClientProtocol core = new ClientProtocol();
    private final Map<Long, Pending> pending = new HashMap<>();
    /** How much is written at once, so that what leaves of a long statement is seen to. */
    private static final int PART = 64 * 1024;

    /** The most the system is asked to hold of what is written, once the silence of the server counts. */
    private static final int SEND_BUFFER = 128 * 1024;

    private final ArrayDeque<PingWaiter> pings = new ArrayDeque<>();
    private final ScheduledThreadPoolExecutor timers;
    private final AtomicBoolean socketClosed = new AtomicBoolean();
    private @Nullable Thread reader;
    private volatile long lastWrite = System.nanoTime();

    /** When the socket last took a part of what is written, which may be long before all of it is. */
    private volatile long lastLeft = System.nanoTime();

    private volatile @Nullable ScheduledFuture<?> heartbeatTask;
    private boolean closed;
    private int maxBufferedRows;
    private final @Nullable Instrumentation instrumentation;
    private final @Nullable Consumer<? super StatementAnswer> onStatementAnswered;
    private final Map<String, Feed> feeds = new HashMap<>();
    private volatile long lastRead = System.nanoTime();

    /** Whether the reader waits for the application to take rows or notifications, so that nothing it is sent is read. */
    private volatile boolean paused;

    /** Whether each statement asks what a failure left of its commit, and a lone one names its transaction. */
    private volatile boolean asks;

    /** Whether the pool that opened the connection works with several servers. */
    private volatile boolean severalServers;

    /** What a query is sent with that says nothing of its own, where the connection was opened to read; none otherwise. */
    private volatile Frames.@Nullable ReadBounds declared;

    private volatile @Nullable Listener listener;
    private final AtomicBoolean endTold = new AtomicBoolean();

    /**
     * The lease the connection is leased to, none while it is not leased; guarded by {@link #lock}. A request made
     * through a lease is handed to the core only while that lease holds the connection, which {@link #admit} decides
     * under the lock it is handed over under, and the lease's return revokes it under that lock before the pool looks at
     * the connection: a request racing the return is either the returning holder's, which the pool sees awaiting its
     * answer, or refused unsent.
     */
    private @Nullable Lease holder;

    /** The transaction of the session's own that the answers read so far named last. */
    private @Nullable UUID ownTransaction;

    private WireConnection(ConnectionUrl url, ConnectionOptions options, Socket socket) throws IOException {
        this.url = url;
        this.options = options;
        this.socket = socket;
        this.in = socket.getInputStream();
        this.out = socket.getOutputStream();
        this.instrumentation = options.instrumentation().orElse(null);
        this.onStatementAnswered = options.onStatementAnswered().orElse(null);
        this.asks = options.reportUnknownCommitOutcomes();
        this.timers = new ScheduledThreadPoolExecutor(
                1, Thread.ofVirtual().name("mnemic-timers-" + url.authority()).factory());
        this.timers.setRemoveOnCancelPolicy(true);
        this.timers.setExecuteExistingDelayedTasksAfterShutdownPolicy(false);
    }

    /**
     * Opens a connection: the TCP connection to the first address that accepts within the connect timeout, TLS for
     * {@code tcps://} within the handshake timeout, the server certificate's revocation check included, and the Connect
     * within the Connect answer timeout. What the URL and the options give together, a fingerprint, session parameters and
     * a Connect that fits its frame, is checked before any socket opens.
     */
    static WireConnection open(ConnectionUrl url, ConnectionOptions options) {
        return open(url, options, Opening.PLAIN);
    }

    /**
     * What a pool opens a connection with beside its options.
     *
     * @param features the features it asks for beside those every connection does
     * @param fingerprint the fingerprint its group tells for the server, trusted beside the application's own where that
     *     trusts by fingerprints; none
     * @param writtenWithin how long it has until its Connect is written, all together, where the options' times do not hold
     */
    record Opening(
            int features,
            @Nullable String fingerprint,
            @Nullable Duration writtenWithin) {
        static final Opening PLAIN = new Opening(0, null, null);
    }

    /** Opens a connection as {@link #open(ConnectionUrl, ConnectionOptions)} does, as a pool asks. */
    static WireConnection open(ConnectionUrl url, ConnectionOptions options, Opening opening) {
        ConnectRequest connect = options.connectRequest(url);
        if (opening.features() != 0) {
            connect = connect.withFeatures(connect.features() | opening.features());
        }
        long started = System.nanoTime();
        Duration within = opening.writtenWithin();
        long deadline = started + (within == null ? options.connectTimeout() : within).toNanos();
        options.refuseTlsOptionsWithoutTls(url);
        Tls.Trust trust = null;
        if (url.tls()) {
            try {
                trust = Tls.trust(url, options.tls(), opening.fingerprint());
            } catch (GeneralSecurityException failure) {
                throw new IllegalArgumentException("The TLS options cannot be used: " + failure.getMessage(), failure);
            }
        }
        Socket socket;
        try {
            socket = Sockets.connect(url.host(), url.port(), deadline);
        } catch (IOException failure) {
            if (failure instanceof InterruptedIOException
                    && !(failure instanceof SocketTimeoutException)
                    && Thread.currentThread().isInterrupted()) {
                throw new CancelledException(
                        "Opening the connection to " + url.authority() + " was interrupted; nothing was sent.",
                        null,
                        failure);
            }
            throw new ConnectionException(
                    "Could not connect to " + url.authority()
                            + (failure instanceof SocketTimeoutException
                                    ? " within " + (within == null ? options.connectTimeout() : within)
                                    : "")
                            + ": " + failure.getMessage(),
                    RequestOutcome.NOT_SENT,
                    failure);
        }
        if (trust != null) {
            try {
                socket = Tls.handshake(
                        socket,
                        url,
                        trust,
                        within == null
                                ? System.nanoTime() + options.handshakeTimeout().toNanos()
                                : deadline);
            } catch (IOException failure) {
                Sockets.closeQuietly(socket);
                if (failure instanceof SocketTimeoutException late) {
                    throw new ConnectionException(
                            "The TLS handshake with " + url.authority() + " did not end within "
                                    + (within == null ? options.handshakeTimeout() : within)
                                    + ", so the connection is closed.",
                            RequestOutcome.NOT_SENT,
                            late);
                }
                if (failure instanceof InterruptedIOException
                        && Thread.currentThread().isInterrupted()) {
                    throw new CancelledException(
                            "Opening the connection to " + url.authority()
                                    + " was interrupted during its TLS handshake; no request was sent.",
                            null,
                            failure);
                }
                throw new ConnectionException(
                        "The TLS handshake with " + url.authority() + " failed: " + failure.getMessage(),
                        RequestOutcome.NOT_SENT,
                        failure);
            }
        }
        WireConnection connection;
        try {
            connection = new WireConnection(url, options, socket);
        } catch (IOException failure) {
            Sockets.closeQuietly(socket);
            throw new ConnectionException(
                    "Could not use the connection to " + url.authority() + ": " + failure.getMessage(),
                    RequestOutcome.NOT_SENT,
                    failure);
        }
        connection.start();
        try {
            connection.authenticate(
                    connect, System.nanoTime() + options.connectAnswerTimeout().toNanos());
        } catch (RuntimeException failure) {
            connection.close();
            throw failure;
        }
        return connection;
    }

    // Heard by a pool

    /**
     * A pool that hears of what its connection reads. Every call but {@link #answered} comes without a lock held, on the
     * thread that found it out.
     */
    interface Listener {
        /** The server pushed a report, told before the answers that arrived with it are delivered. */
        void told(ServerReport report);

        /** The connection ended, whatever ended it; told once. */
        void ended();

        /** What an answer says of positions; called under the connection's lock, so it only notes it. */
        void answered(Answered answered);
    }

    /**
     * What the answer to a statement says of the writes the database holds.
     *
     * @param position the position it names, or -1 when that of a write is unknown
     * @param current whether the position covers every write acknowledged before the answer
     * @param sentAt when the statement was sent, as {@link System#nanoTime()}, exactly
     * @param at when that was found out
     */
    record Answered(long position, boolean current, long sentAt, long at) {}

    /** Tells a pool of the connection's reports, end and positions from now on, and returns the report read last. */
    @Nullable
    ServerReport listen(Listener pool) {
        lock.lock();
        try {
            listener = pool;
            return core.serverReport();
        } finally {
            lock.unlock();
        }
    }

    /**
     * From now on each statement asks what a failure left of its commit and a lone one names its transaction, since the
     * pool works with several servers, and the system holds little of what is written, since the pool counts the silence of
     * its servers from the Ping behind it.
     */
    void followServers() {
        asks = true;
        severalServers = true;
        try {
            socket.setSendBufferSize(SEND_BUFFER);
        } catch (SocketException ended) {
            // The reader finds that out.
        }
    }

    /** Leaves the pool that opened it: the connection stands for itself from now on. */
    void leavePool() {
        listener = null;
        asks = options.reportUnknownCommitOutcomes();
        severalServers = false;
    }

    /** What the server told of its group last, or {@code null}. */
    @Nullable
    ServerReport report() {
        lock.lock();
        try {
            return core.serverReport();
        } finally {
            lock.unlock();
        }
    }

    /** Sends queries as declared reads with these bounds from now on, where their options say nothing of it. */
    void declare(Frames.ReadBounds bounds) {
        declared = bounds;
    }

    /** What a statement made on the connection itself is sent with, or {@code null} for one that is no declared read. */
    private @Nullable Delivery delivery(RequestOptions requestOptions, boolean query) {
        Reads reads = requestOptions.reads().orElse(null);
        if (requestOptions.transactionId().isPresent() || reads == Reads.WRITABLE) {
            return null;
        }
        if (reads == null) {
            Frames.ReadBounds bounds = declared;
            return query && bounds != null && !sessionState().holdsTransaction() ? Delivery.ofStatement(bounds) : null;
        }
        ServerReport report = report();
        Position after = requestOptions.after().map(Position::ofText).orElse(null);
        if (after != null
                && (report == null
                        || !after.group().equals(report.groupId())
                        || !Position.key(after.database()).equals(Position.key(url.boundDatabase())))) {
            throw new IllegalArgumentException("The position to read after belongs to another server group or database"
                    + " than this connection, or its server belongs to no group; nothing was sent.");
        }
        if (report == null) {
            return null;
        }
        long stalenessMs = requestOptions.staleness().map(Duration::toMillis).orElse(0L);
        return Delivery.ofStatement(
                stalenessMs == 0
                        ? Frames.ReadBounds.CURRENT
                        : new Frames.ReadBounds(stalenessMs, after == null ? -1 : after.value()));
    }

    /** Whether the server ended the session with a word of its own. */
    boolean endedByServer() {
        lock.lock();
        try {
            return core.error() instanceof SessionTerminatedException || core.error() instanceof SessionEndedException;
        } finally {
            lock.unlock();
        }
    }

    /** What ended the connection, or {@code null} while it lives and after the client's own close. */
    @Nullable
    MnemicException endedBy() {
        lock.lock();
        try {
            return core.error();
        } finally {
            lock.unlock();
        }
    }

    /** Ends the connection because the pool found out that its server is gone. */
    void giveUp(Throwable cause) {
        abort(cause);
    }

    /** The position an answer names, as the text another process reads after, or {@code null}. */
    private @Nullable String position(Pending request) {
        ServerReport report = core.serverReport();
        return report != null
                        && !url.serverLevel()
                        && request.annotations.get("mnemic.position") instanceof Long position
                        && position >= 0
                ? new Position(report.groupId(), position, url.boundDatabase()).toString()
                : null;
    }

    /** Tells the pool that the connection ended, once, and never under the connection's lock. */
    private void tellEnd() {
        Listener pool = listener;
        if (pool != null && !lock.isHeldByCurrentThread() && endTold.compareAndSet(false, true)) {
            pool.ended();
        }
    }

    /**
     * The round trip of a Ping in nanoseconds; -1 when the connection ended first, or the server sent nothing at all for the
     * time given while the connection read ({@link Silence}). The Ping waits behind what is being sent, so the time begins
     * when it was written, and until then what leaves is a sign of life too.
     */
    long probe(Duration timeout) {
        return probe(timeout, System::nanoTime);
    }

    /** Gives each {@link #probe} that waits this time from now on in place of its own. Whether any does. */
    boolean hurry(Duration timeout) {
        lock.lock();
        try {
            boolean any = false;
            for (PingWaiter waiter : pings) {
                if (waiter.probes) {
                    waiter.hurried = timeout;
                    Objects.requireNonNull(waiter.changed).signal();
                    any = true;
                }
            }
            return any;
        } finally {
            lock.unlock();
        }
    }

    /** {@link #probe(Duration)} by a clock that a test may let jump. */
    long probe(Duration timeout, LongSupplier clock) {
        long started = clock.getAsLong();
        PingWaiter waiter;
        lock.lock();
        try {
            if (closed || core.state() != ClientProtocol.State.OPEN) {
                return -1;
            }
            core.ping(payload(started));
            waiter = new PingWaiter(lock.newCondition());
            waiter.probes = true;
            pings.addLast(waiter);
        } finally {
            lock.unlock();
        }
        // The peer may take nothing any more, and then the write would not return.
        flushLater();
        Silence silence = new Silence(timeout.toNanos(), started);
        lock.lock();
        try {
            while (waiter.answeredAt < 0 && !waiter.failed) {
                Duration hurried = waiter.hurried;
                if (hurried != null) {
                    waiter.hurried = null;
                    silence = new Silence(hurried.toNanos(), clock.getAsLong());
                }
                long left = waiter.written ? waiter.writtenAt : lastLeft;
                long alive = lastRead - left > 0 ? lastRead : left;
                if (silence.lasted(clock.getAsLong(), alive, !paused)) {
                    return -1;
                }
                try {
                    Objects.requireNonNull(waiter.changed).awaitNanos(silence.next());
                } catch (InterruptedException interruption) {
                    Thread.currentThread().interrupt();
                    return -1;
                }
            }
            return waiter.failed ? -1 : Math.max(0, waiter.answeredAt - started);
        } finally {
            lock.unlock();
        }
    }

    /**
     * Notes what an answer says of positions, for the pool. Inside a transaction only the answer to its {@code COMMIT}
     * counts, and a lost one or one in doubt to what may commit beside it. A declared read and the client's own question
     * write nothing. A position in an answer that is in doubt or broke off is not the write's. Called under {@link #lock}.
     */
    private void notePosition(Pending request, Event.Terminal terminal) {
        Listener pool = listener;
        String mql = request.mql;
        if (pool == null || mql == null) {
            return;
        }
        long now = System.nanoTime();
        boolean told = false;
        if (request.annotations.get("mnemic.position") instanceof Long position && position >= 0) {
            boolean current = Boolean.TRUE.equals(request.annotations.get("mnemic.current"));
            pool.answered(new Answered(position, current, request.sentAt, now));
            told = true;
        }
        Delivery delivery = request.delivery;
        if (request.read != null) {
            return;
        }
        if (delivery != null && delivery.settled && (delivery.commits == null || !(terminal instanceof Event.MqlOk))) {
            return;
        }
        boolean lost = switch (terminal) {
            case Event.MqlOk ok -> !told && !ok.sessionState().holdsTransaction() && !isRollback(mql);
            case Event.ResultEnd end -> !told && !end.sessionState().holdsTransaction();
            case Event.ErrorFrame error ->
                error.txId() != null
                        || error.code().equals(Event.ErrorFrame.COMMIT_OUTCOME_UNKNOWN)
                        || Boolean.TRUE.equals(error.outcomeUnknown())
                        || (request.reason != null && error.outcomeUnknown() == null && !request.inside);
            case Event.RequestFailed failed ->
                failed.written() && failed.error() instanceof ConnectionException && !request.inside;
            default -> false;
        };
        if (lost) {
            pool.answered(new Answered(-1, false, request.sentAt, now));
        }
    }

    /**
     * Notes for the pool that the caller stopped waiting for a statement that may write, whose answer comes later or never.
     * Called under {@link #lock}.
     */
    private void noteUnheard(Pending request) {
        Listener pool = listener;
        Delivery delivery = request.delivery;
        if (pool != null
                && request.mql != null
                && request.read == null
                && !request.inside
                && (delivery == null || !delivery.settled)) {
            pool.answered(new Answered(-1, false, request.sentAt, System.nanoTime()));
        }
    }

    private void start() {
        reader = Thread.ofVirtual().name("mnemic-reader-" + url.authority()).start(this::readLoop);
        long interval = options.heartbeatInterval().toNanos();
        if (interval > 0) {
            heartbeatTask = schedule(this::heartbeat, interval);
        }
    }

    private void authenticate(ConnectRequest connect, long deadline) {
        Pending request;
        lock.lock();
        try {
            request = register(core.connect(connect), true);
        } finally {
            lock.unlock();
        }
        flush();
        boolean answered = awaitUntil(request, deadline);
        if (!answered && Thread.currentThread().isInterrupted()) {
            abort(new InterruptedException("The thread opening the connection was interrupted."));
            throw new CancelledException(
                    "Opening the connection to " + url.authority()
                            + " was interrupted before the server answered the Connect; the connection is closed.",
                    null,
                    null);
        }
        if (!answered) {
            TimeoutException late = new TimeoutException("The server did not answer the Connect in time.");
            abort(late);
            throw new ConnectionException(
                    "The server at " + url.authority() + " did not answer the Connect within "
                            + options.connectAnswerTimeout() + ", so the connection is closed.",
                    RequestOutcome.UNKNOWN,
                    late);
        }
        Event.Terminal terminal = Objects.requireNonNull(request.terminal);
        switch (terminal) {
            case Event.ConnectOk ok -> {}
            case Event.ErrorFrame error -> throw serverException(error);
            case Event.RequestFailed failed -> throw forCaller(failed.error());
            default -> throw new IllegalStateException("A Connect answered with " + terminal);
        }
    }

    /** The owed cleanups a thread runs, nested, and whether an interrupt reached it meanwhile. */
    private static final class Cleanups {
        int depth;
        boolean interrupted;
    }

    private static final ThreadLocal<Cleanups> CLEANUPS = ThreadLocal.withInitial(Cleanups::new);

    /**
     * Runs a cleanup the client owes the server, a rollback, a reset or an {@code UNSUBSCRIBE}, with the thread's interrupt
     * set aside and set again afterwards: an interrupt cancels what a thread waits for, never the cleanup that keeps its
     * connection usable. An interrupt that reaches the thread while the cleanup runs, as one another thread sends can, is
     * set aside too: the cleanup's requests are sent and waited for to their end, and the interrupt is set again once the
     * outermost cleanup ended.
     */
    static <T> T withInterruptSetAside(Supplier<T> cleanup) {
        Cleanups cleanups = CLEANUPS.get();
        if (Thread.interrupted()) {
            cleanups.interrupted = true;
        }
        cleanups.depth++;
        try {
            return cleanup.get();
        } finally {
            cleanups.depth--;
            if (Thread.interrupted()) {
                cleanups.interrupted = true;
            }
            if (cleanups.depth == 0 && cleanups.interrupted) {
                cleanups.interrupted = false;
                Thread.currentThread().interrupt();
            }
        }
    }

    /**
     * Whether the thread runs an owed cleanup, during which an interrupt cancels nothing: a wait it ends goes on, and
     * the interrupt is set again once the cleanup ended.
     */
    private static boolean inCleanup() {
        return CLEANUPS.get().depth > 0;
    }

    /** Waits for a request's terminal answer until a deadline, without cancelling it; whether it arrived. */
    private boolean awaitUntil(Pending request, long deadline) {
        boolean interrupted = false;
        lock.lock();
        try {
            while (request.terminal == null) {
                long remaining = deadline - System.nanoTime();
                if (remaining <= 0) {
                    return false;
                }
                try {
                    request.changed.awaitNanos(remaining);
                } catch (InterruptedException interruption) {
                    interrupted = true;
                    if (!inCleanup()) {
                        return false;
                    }
                }
            }
            return true;
        } finally {
            lock.unlock();
            if (interrupted) {
                Thread.currentThread().interrupt();
            }
        }
    }

    // Requests

    /**
     * A request a transaction or a batch sends of its own, which so names no transaction to commit in, and what became
     * of it, which decides how its failure counts: whether the connection refused it, or dropped it before writing it,
     * because the session had already ended, with the error of the notice that ended it or as a closed connection. Such
     * a request never reached the session; its failure only reports the end.
     */
    static final class Delivery {
        /** The transaction a {@code COMMIT} commits, which its {@code BEGIN TRANSACTION} named; none for any other. */
        final @Nullable UUID commits;

        /** Whether the request commits on its own, so that it names a transaction as one without a delivery does. */
        private boolean alone;

        /** Whether its sender finds out what became of its writes, so that the pool notes no position as lost. */
        private boolean settled;

        /** The bounds it is sent with as a declared read; none for any other statement. */
        private Frames.@Nullable ReadBounds read;

        private volatile Event.@Nullable Terminal terminal;

        private volatile boolean refusedOnEnd;
        private volatile boolean cancelled;
        private volatile boolean leftNoTransaction;

        Delivery() {
            this(null);
        }

        Delivery(@Nullable UUID commits) {
            this.commits = commits;
        }

        /** A statement of its own, or one of a lease: a declared read with these bounds, or none. */
        static Delivery ofStatement(Frames.@Nullable ReadBounds read) {
            Delivery delivery = new Delivery();
            delivery.alone = true;
            delivery.read = read;
            return delivery;
        }

        /** What its sender settles itself: a question of the client's own, or a {@code COMMIT} it asks about when lost. */
        static Delivery settled(@Nullable UUID commits) {
            Delivery delivery = new Delivery(commits);
            delivery.settled = true;
            return delivery;
        }

        /** What ended the request; none while it runs, and for one that was refused before it was sent. */
        Event.@Nullable Terminal terminal() {
            return terminal;
        }

        /** Whether the connection refused or dropped the request unwritten because its session had already ended. */
        boolean refusedOnEnd() {
            return refusedOnEnd;
        }

        /** Whether its caller had cancelled the request, by its timeout, its handle, an interrupt or closing its rows. */
        boolean cancelled() {
            return cancelled;
        }

        /** Whether the request succeeded and its answer reported a session that holds no transaction. */
        boolean leftNoTransaction() {
            return leftNoTransaction;
        }
    }

    /** Whether a failure is the end of the session: the connection's, or the server's SessionTerminated notice. */
    static boolean endsSession(Throwable failure) {
        return failure instanceof ConnectionException
                || failure instanceof SessionTerminatedException
                || failure instanceof SessionEndedException;
    }

    /** Makes a lease the connection's holder, as the pool leases it. */
    void lease(Lease lease) {
        lock.lock();
        try {
            holder = lease;
        } finally {
            lock.unlock();
        }
    }

    /**
     * Ends a lease's hold on the connection, as its return does: from then on no request made through it is handed to
     * the core, and every one handed over before is pending, so the pool that takes the connection back sees each.
     */
    void revoke(Lease lease) {
        lock.lock();
        try {
            if (holder == lease) {
                holder = null;
            }
        } finally {
            lock.unlock();
        }
    }

    /**
     * Refuses a request made through a lease that no longer holds the connection, with {@link Lease#givenBack()}; a
     * request made through none is the connection's own. Called under {@link #lock}, which the request is then handed
     * to the core under.
     */
    private void admit(@Nullable Lease via) {
        if (Thread.currentThread() == reader) {
            throw new IllegalStateException(
                    "The handler of statement answers cannot use the connection that calls it: note"
                            + " what the answer says, return, and use the connection afterwards.");
        }
        if (via != null && holder != via) {
            throw Lease.givenBack();
        }
    }

    /** Whether a request made through a lease, or through none, would be admitted now. Called under {@link #lock}. */
    private boolean admits(@Nullable Lease via) {
        return via == null || holder == via;
    }

    private Pending register(long requestId, boolean collect) {
        Pending request = new Pending(requestId, collect);
        pending.put(requestId, request);
        // A reader paused on a full subscription reads on while a request awaits its answer.
        readable.signalAll();
        return request;
    }

    /**
     * Whether a statement sent now commits in a transaction of its own: the session holds no transaction, joined
     * transaction or migration, as the answer read last reports it, and no request awaits its answer, which could change
     * what the session holds before the statement runs. A named statement the session runs inside a transaction is
     * refused and ends it, and a statement's text never decides. Called under {@link #lock}.
     */
    private boolean commitsAlone() {
        SessionState held = core.sessionState();
        return pending.isEmpty()
                && !held.holdsTransaction()
                && !held.holdsJoinedTransaction()
                && !held.holdsMigration();
    }

    private static boolean isRollback(String mql) {
        return "ROLLBACK".equalsIgnoreCase(MqlLexer.leadingKeyword(mql));
    }

    /**
     * Whether a statement sent now surely runs inside a transaction: the session holds one, and nothing that may end it is on
     * its way. Called under {@link #lock}.
     */
    private boolean staysInside(SessionState held) {
        if (!held.holdsTransaction() && !held.holdsJoinedTransaction() && !held.holdsMigration()) {
            return false;
        }
        for (Pending before : pending.values()) {
            String keyword = before.mql == null ? null : MqlLexer.leadingKeyword(before.mql);
            if ("COMMIT".equalsIgnoreCase(keyword) || "ROLLBACK".equalsIgnoreCase(keyword)) {
                return false;
            }
        }
        return true;
    }

    private Pending submit(
            Statement statement,
            RequestOptions requestOptions,
            boolean collect,
            boolean subscribe,
            @Nullable Delivery delivery,
            @Nullable Lease via) {
        if (Thread.currentThread().isInterrupted() && !inCleanup()) {
            throw new CancelledException(
                    "The thread was interrupted before the request was sent; nothing was sent.",
                    null,
                    new InterruptedException());
        }
        CancelHandle handle = requestOptions.cancelHandle().orElse(null);
        if (handle != null && handle.isCancelled()) {
            throw new CancelledException(
                    "The cancel handle was cancelled before the request was sent; nothing was sent.", null, null);
        }
        boolean asks = this.asks;
        UUID named = requestOptions.transactionId().orElse(null);
        boolean alone = delivery == null || delivery.alone;
        Pending request;
        lock.lock();
        try {
            admit(via);
            SessionState holds = core.sessionState();
            boolean inside = staysInside(holds)
                    && (isRollback(statement.text()) || Batches.leavesNothingBehind(List.of(statement)));
            // Inside a transaction the server that runs it has every write it reads, and refuses a declared read.
            Frames.ReadBounds read = delivery == null || holds.holdsTransaction() ? null : delivery.read;
            if (asks && named == null && alone && read == null && commitsAlone()) {
                named = UUID.randomUUID();
            }
            Frames.ExecuteOptions executeOptions = new Frames.ExecuteOptions(
                    requestOptions.includeTotalCount(),
                    requestOptions.readSources(),
                    requestOptions.pageOffset().isPresent()
                            ? requestOptions.pageOffset().getAsInt()
                            : null,
                    requestOptions.pageLimit().isPresent()
                            ? requestOptions.pageLimit().getAsInt()
                            : null,
                    asks || requestOptions.reportCommitOutcome(),
                    named,
                    read);
            long requestId;
            try {
                requestId = core.execute(statement.text(), statement.parameters(), executeOptions);
            } catch (ConnectionException | SessionTerminatedException | SessionEndedException ended) {
                // Once the session ended the core refuses, unwritten, every request whose text and values it can carry.
                if (delivery != null) {
                    delivery.refusedOnEnd = true;
                }
                throw ended;
            }
            request = register(requestId, collect);
            request.mql = statement.text();
            request.read = read;
            request.inside = inside;
            if (asks) {
                request.commits = delivery != null && delivery.commits != null ? delivery.commits : named;
            }
            request.subscribe = subscribe;
            request.delivery = delivery;
            Duration timeout = requestOptions.timeout().orElse(null);
            if (timeout != null) {
                request.timeoutAfter = timeout;
                request.timeout = schedule(() -> cancel(request, Reason.TIMEOUT), timeout.toNanos());
            }
        } finally {
            lock.unlock();
        }
        if (handle != null) {
            Runnable detach = handle.attach(() -> cancel(request, Reason.CANCEL));
            lock.lock();
            try {
                if (request.terminal == null) {
                    request.detach = detach;
                } else {
                    detach.run();
                }
            } finally {
                lock.unlock();
            }
        }
        flush();
        return request;
    }

    @Override
    public Rows query(Statement statement, RequestOptions requestOptions) {
        return query(statement, requestOptions, delivery(requestOptions, true), null);
    }

    /**
     * Runs a statement as {@link #query(Statement, RequestOptions)} does, made through a lease or none, recording what
     * became of its request.
     */
    Rows query(Statement statement, RequestOptions requestOptions, @Nullable Delivery delivery, @Nullable Lease via) {
        Instrumentation.Operation operation = startOperation(statement.text());
        boolean streaming = false;
        try {
            Pending request = submit(statement, requestOptions, false, false, delivery, via);
            lock.lock();
            try {
                request.await(() -> request.schema != null || request.terminal != null);
                ResultSchema schema = request.schema;
                if (schema != null) {
                    // The operation ends with the rows: at their end, at the failure that ends them, or when closed.
                    request.operation = operation;
                    request.streamed = true;
                    streaming = true;
                    return new Rows(schema, request);
                }
                return new Rows(resolve(request));
            } finally {
                lock.unlock();
                request.restoreInterrupt();
            }
        } catch (RuntimeException failure) {
            endOperation(operation, failure);
            streaming = true;
            throw failure;
        } finally {
            if (!streaming) {
                endOperation(operation, null);
            }
        }
    }

    @Override
    public Outcome execute(Statement statement, RequestOptions requestOptions) {
        return execute(statement, requestOptions, delivery(requestOptions, false), null);
    }

    /**
     * Runs a statement as {@link #execute(Statement, RequestOptions)} does, made through a lease or none, recording what
     * became of its request.
     */
    Outcome execute(
            Statement statement, RequestOptions requestOptions, @Nullable Delivery delivery, @Nullable Lease via) {
        Instrumentation.Operation operation = startOperation(statement.text());
        try {
            Pending request = submit(statement, requestOptions, true, false, delivery, via);
            Outcome outcome = awaitOutcome(request);
            endOperation(operation, null);
            return outcome;
        } catch (RuntimeException failure) {
            endOperation(operation, failure);
            throw failure;
        }
    }

    /**
     * Runs a statement as {@link #execute} does, made through a lease or none, as no operation of its own: a statement of
     * a batch, or a subscription's {@code UNSUBSCRIBE}, which gives no delivery.
     */
    Outcome executeUntraced(
            Statement statement, RequestOptions requestOptions, @Nullable Delivery delivery, @Nullable Lease via) {
        Pending request = submit(statement, requestOptions, true, false, delivery, via);
        return awaitOutcome(request);
    }

    private Outcome awaitOutcome(Pending request) {
        lock.lock();
        try {
            request.await(() -> request.terminal != null);
            return resolve(request);
        } finally {
            lock.unlock();
            request.restoreInterrupt();
        }
    }

    private Instrumentation.@Nullable Operation startOperation(String text) {
        Instrumentation observer = instrumentation;
        if (observer == null) {
            return null;
        }
        return observer.startOperation(statementOperation(url, text));
    }

    private static void endOperation(Instrumentation.@Nullable Operation operation, @Nullable Throwable failure) {
        if (operation != null) {
            operation.end(failure);
        }
    }

    /**
     * Reports a statement refused before this connection was asked to run it, on a handle the application finished,
     * such as a lease given back or a transaction that ended, as an operation of its own that failed with the refusal,
     * and returns the refusal to throw.
     */
    <E extends RuntimeException> E refused(String text, E refusal) {
        endOperation(startOperation(text), refusal);
        return refusal;
    }

    /** Reports a batch refused before this connection was asked to run it, as {@link #refused} reports a statement. */
    <E extends RuntimeException> E refusedBatch(List<Statement> statements, E refusal) {
        endOperation(startBatch(statements), refusal);
        return refusal;
    }

    @Override
    public Subscription subscribe(Statement statement, RequestOptions requestOptions) {
        return subscribe(statement, requestOptions, () -> {}, null);
    }

    /**
     * Refuses a statement a subscription cannot run, before anything is sent or leased: one whose leading word, as MQL
     * reads it past white space and comments, is not {@code SUBSCRIBE} in some case, as {@code SUBSCRIBED},
     * {@code SUBSCRIBE1} and {@code UNSUBSCRIBE} are not.
     *
     * @throws IllegalArgumentException for such a statement
     */
    static void requireSubscribe(Statement statement) {
        if (!"SUBSCRIBE".equals(MqlLexer.leadingKeyword(statement.text()))) {
            throw new IllegalArgumentException("A subscription runs a SUBSCRIBE statement, not '" + statement.text()
                    + "'; run other statements with query or execute.");
        }
    }

    /**
     * Subscribes through a lease or none, running {@code onEnd} once the subscription ended and the application read its
     * end or closed it; a subscription made through a lease sends no {@code UNSUBSCRIBE} once the lease no longer holds
     * the connection, whose return ended it.
     */
    Subscription subscribe(Statement statement, RequestOptions requestOptions, Runnable onEnd, @Nullable Lease via) {
        Instrumentation.Operation operation = startOperation(statement.text());
        Outcome outcome;
        Pending request;
        try {
            requireSubscribe(statement);
            request = submit(statement, requestOptions, true, true, null, via);
            outcome = awaitOutcome(request);
            endOperation(operation, null);
        } catch (RuntimeException failure) {
            endOperation(operation, failure);
            throw failure;
        }
        String id = outcome.subscriptionId()
                .orElseThrow(
                        () -> new IllegalStateException("The server answered a SUBSCRIBE naming no subscription."));
        SubscriptionKind kind = outcome.subscriptionKind().orElseThrow();
        Feed feed;
        lock.lock();
        try {
            feed = feeds.get(id);
            if (feed == null) {
                // The subscription ended already, as when the connection failed right behind its answer.
                feed = new Feed(id);
                feed.end(core.error());
            }
            feed.via = via;
        } finally {
            lock.unlock();
        }
        Subscription subscription = new Subscription(id, kind, feed, onEnd);
        if (request.reason != null) {
            // A SUBSCRIBE cancelled whose subscription the server made all the same is ended before the call fails.
            subscription.close();
            throw request.cancelled(outcome.sessionState(), null);
        }
        return subscription;
    }

    @Override
    public Transaction begin(TransactionOptions transactionOptions) {
        return TransactionHandle.begin(this, transactionOptions.beginText(), false);
    }

    @Override
    public <T extends @Nullable Object> T runTransaction(
            TransactionOptions transactionOptions, TransactionWork<T> work) {
        return Transactions.run(Transactions.on(this), transactionOptions, work);
    }

    @Override
    public List<Outcome> batch(List<Statement> statements, BatchOptions batchOptions) {
        return Batches.run(this, statements, batchOptions);
    }

    /**
     * Submits a statement of a batch, made through a lease or none, without waiting for its answer, which
     * {@link #outcomeOf} waits for.
     */
    Object submitUntraced(Statement statement, Delivery delivery, @Nullable Lease via) {
        return submit(statement, RequestOptions.none(), true, false, delivery, via);
    }

    /** The outcome of a statement {@link #submitUntraced} submitted, waited for. */
    Outcome outcomeOf(Object submitted) {
        return awaitOutcome((Pending) submitted);
    }

    /**
     * Cancels statements {@link #submitUntraced} submitted, under one hold of the lock, the newest first: those not
     * written yet are withdrawn before an answer can free the window for them, and those written get a CancelRequest.
     */
    void cancelSubmitted(List<Object> submitted) {
        lock.lock();
        try {
            for (int index = submitted.size() - 1; index >= 0; index--) {
                cancel((Pending) submitted.get(index), Reason.CANCEL);
            }
        } finally {
            lock.unlock();
        }
    }

    /** Waits for a statement {@link #submitUntraced} submitted to settle, whatever its answer. */
    void awaitSettled(Object submitted) {
        Pending request = (Pending) submitted;
        lock.lock();
        try {
            request.await(() -> request.terminal != null);
        } finally {
            lock.unlock();
            request.restoreInterrupt();
        }
    }

    /** Starts a batch's one operation, named as {@link #batchOperation} names it. */
    Instrumentation.@Nullable Operation startBatch(List<Statement> statements) {
        Instrumentation observer = instrumentation;
        if (observer == null) {
            return null;
        }
        return observer.startOperation(batchOperation(url, statements));
    }

    /** A statement's operation on a connection to the URL's server and database, as telemetry names it. */
    static Instrumentation.OperationInfo statementOperation(ConnectionUrl url, String text) {
        return new Instrumentation.OperationInfo(
                MqlLexer.operationName(text), url.boundDatabase(), url.host(), url.port(), text, null);
    }

    /**
     * A batch's one operation on a connection to the URL's server and database. A batch of one statement is that
     * statement's operation; a batch of two or more, or none, is {@code BATCH}, with the keyword its statements share
     * and the text they share.
     */
    static Instrumentation.OperationInfo batchOperation(ConnectionUrl url, List<Statement> statements) {
        if (statements.size() == 1) {
            return statementOperation(url, statements.get(0).text());
        }
        String keyword = null;
        boolean sameKeyword = !statements.isEmpty();
        boolean sameText = true;
        StringBuilder joined = new StringBuilder();
        String first = statements.isEmpty() ? null : statements.get(0).text();
        for (int index = 0; index < statements.size(); index++) {
            String text = statements.get(index).text();
            String name = MqlLexer.operationName(text);
            if (index == 0) {
                keyword = name;
            } else {
                joined.append("; ");
            }
            joined.append(text);
            sameKeyword = sameKeyword && name != null && name.equals(keyword);
            sameText = sameText && text.equals(first);
        }
        String name = sameKeyword ? "BATCH " + keyword : "BATCH";
        String text = first == null ? null : sameText ? first : joined.toString();
        return new Instrumentation.OperationInfo(
                name, url.boundDatabase(), url.host(), url.port(), text, statements.size());
    }

    // What a pool reads of its connections

    /** Whether any answer since the last Connect or reset reported a nonzero session state. */
    boolean sessionDirty() {
        lock.lock();
        try {
            return core.sessionDirty();
        } finally {
            lock.unlock();
        }
    }

    /** Whether the connection can take a further request: open, with request identifiers left. */
    boolean reusable() {
        lock.lock();
        try {
            return !closed && core.state() == ClientProtocol.State.OPEN && !core.exhausted();
        } finally {
            lock.unlock();
        }
    }

    /** Whether a request still awaits its terminal answer. */
    boolean answering() {
        lock.lock();
        try {
            return !pending.isEmpty() || core.pendingRequests() > 0;
        } finally {
            lock.unlock();
        }
    }

    /** When the connection last read bytes from its server, as {@link System#nanoTime()}. */
    long lastRead() {
        return lastRead;
    }

    /** The URL the connection opened. */
    ConnectionUrl url() {
        return url;
    }

    /** Whether a Ping is answered within a time; a connection whose Pong is late is not healthy. */
    boolean healthy(Duration timeout) {
        long started = System.nanoTime();
        PingWaiter waiter;
        lock.lock();
        try {
            if (closed || core.state() != ClientProtocol.State.OPEN) {
                return false;
            }
            core.ping(payload(started));
            waiter = new PingWaiter(lock.newCondition());
            pings.addLast(waiter);
        } finally {
            lock.unlock();
        }
        flush();
        long deadline = started + timeout.toNanos();
        lock.lock();
        try {
            while (waiter.answeredAt < 0 && !waiter.failed) {
                long remaining = deadline - System.nanoTime();
                if (remaining <= 0) {
                    return false;
                }
                try {
                    Objects.requireNonNull(waiter.changed).awaitNanos(remaining);
                } catch (InterruptedException interruption) {
                    Thread.currentThread().interrupt();
                    return false;
                }
            }
            return !waiter.failed;
        } finally {
            lock.unlock();
        }
    }

    /** Resets the session within a time; whether it succeeded. A reset that fails or is late closes the connection. */
    boolean resetWithin(Duration timeout) {
        Pending request;
        lock.lock();
        try {
            if (closed || core.state() != ClientProtocol.State.OPEN) {
                return false;
            }
            request = register(core.resetSession(), true);
        } finally {
            lock.unlock();
        }
        flush();
        if (!awaitUntil(request, System.nanoTime() + timeout.toNanos())) {
            abort(new TimeoutException("The server did not answer the reset in time."));
            return false;
        }
        return request.terminal instanceof Event.ResetOk;
    }

    /** The outcome a settled request reports, by the requests page's cancellation table. */
    private Outcome resolve(Pending request) {
        Event.Terminal terminal = Objects.requireNonNull(request.terminal);
        return switch (terminal) {
            case Event.MqlOk ok -> Outcome.of(ok, position(request));
            case Event.ResultEnd end -> {
                if (request.reason != null && !end.statementOutcome()) {
                    request.rows.clear();
                    throw request.cancelled(end.sessionState(), null);
                }
                ResultSchema schema = Objects.requireNonNull(request.schema);
                List<Row> rows = new ArrayList<>(request.rows);
                request.rows.clear();
                yield Outcome.of(schema, rows, end, position(request));
            }
            case Event.ErrorFrame error -> throw request.failure(error);
            case Event.RequestFailed failed -> {
                Delivery delivery = request.delivery;
                if (delivery != null && !failed.written() && endsSession(failed.error())) {
                    // Dropped before it was written, because the session ended while the request waited its turn.
                    delivery.refusedOnEnd = true;
                }
                throw request.failure(failed);
            }
            default -> throw new IllegalStateException("A statement answered with " + terminal);
        };
    }

    @Override
    public Duration ping() {
        return ping(null);
    }

    /** Pings as {@link #ping()} does, made through a lease or none. */
    Duration ping(@Nullable Lease via) {
        long started = System.nanoTime();
        PingWaiter waiter;
        lock.lock();
        try {
            admit(via);
            core.ping(payload(started));
            waiter = new PingWaiter(lock.newCondition());
            pings.addLast(waiter);
        } finally {
            lock.unlock();
        }
        flush();
        boolean interrupted = false;
        lock.lock();
        try {
            while (waiter.answeredAt < 0 && !waiter.failed) {
                Condition changed = Objects.requireNonNull(waiter.changed);
                try {
                    changed.await();
                } catch (InterruptedException interruption) {
                    interrupted = true;
                    throw new CancelledException(
                            "The ping was interrupted before its Pong arrived.", null, interruption);
                }
            }
            if (waiter.failed) {
                throw closedFailure("The connection closed before the Pong arrived.");
            }
            return Duration.ofNanos(waiter.answeredAt - started);
        } finally {
            lock.unlock();
            if (interrupted) {
                Thread.currentThread().interrupt();
            }
        }
    }

    private static byte[] payload(long clock) {
        byte[] payload = new byte[8];
        for (int index = 0; index < 8; index++) {
            payload[index] = (byte) (clock >>> (56 - 8 * index));
        }
        return payload;
    }

    @Override
    public void reset() {
        reset(null);
    }

    /** Resets as {@link #reset()} does, made through a lease or none. */
    void reset(@Nullable Lease via) {
        Pending request;
        lock.lock();
        try {
            admit(via);
            request = register(core.resetSession(), true);
        } finally {
            lock.unlock();
        }
        flush();
        if (!awaitUntil(request, System.nanoTime() + options.connectTimeout().toNanos())) {
            abort(new TimeoutException("The server did not answer the reset in time."));
            throw new ConnectionException(
                    "The server did not answer the reset within " + options.connectTimeout()
                            + ", so the connection is closed.",
                    RequestOutcome.UNKNOWN,
                    null);
        }
        Event.Terminal terminal = Objects.requireNonNull(request.terminal);
        switch (terminal) {
            case Event.ResetOk ok -> {}
            case Event.ErrorFrame error -> throw serverException(error);
            case Event.RequestFailed failed -> throw forCaller(failed.error());
            default -> throw new IllegalStateException("A ResetSession answered with " + terminal);
        }
    }

    // State

    @Override
    public boolean holdsSessionState() {
        return sessionDirty();
    }

    @Override
    public String serverVersion() {
        lock.lock();
        try {
            return Objects.requireNonNullElse(core.serverVersion(), "");
        } finally {
            lock.unlock();
        }
    }

    @Override
    public int schemaLevel() {
        lock.lock();
        try {
            return core.schemaLevel();
        } finally {
            lock.unlock();
        }
    }

    @Override
    public String database() {
        return url.boundDatabase();
    }

    /**
     * The transaction the session holds, one it began, as the answers read so far name it; {@code null} when it holds none,
     * also when it only joined one. A {@code COMMIT} sent now, with no request unanswered, ends that one.
     */
    @Nullable
    UUID heldTransaction() {
        lock.lock();
        try {
            return core.sessionState().holdsTransaction() ? ownTransaction : null;
        } finally {
            lock.unlock();
        }
    }

    @Override
    public SessionState sessionState() {
        lock.lock();
        try {
            return core.sessionState();
        } finally {
            lock.unlock();
        }
    }

    @Override
    public boolean isOpen() {
        lock.lock();
        try {
            return !closed && core.state() == ClientProtocol.State.OPEN;
        } finally {
            lock.unlock();
        }
    }

    /** The most rows one result held unread at once, for tests of the buffer's bound. */
    int maxBufferedRows() {
        lock.lock();
        try {
            return maxBufferedRows;
        } finally {
            lock.unlock();
        }
    }

    @Override
    public void close() {
        lock.lock();
        try {
            if (!closed) {
                // An end the client chose says nothing about the server.
                endTold.set(true);
            }
            dispatch(core.close());
            closed = true;
            readable.signalAll();
        } finally {
            lock.unlock();
        }
        closeSocket();
        ScheduledFuture<?> heartbeat = heartbeatTask;
        if (heartbeat != null) {
            heartbeat.cancel(false);
        }
        timers.shutdownNow();
        Thread thread = reader;
        if (thread != null && thread != Thread.currentThread()) {
            try {
                thread.join(Duration.ofSeconds(2));
            } catch (InterruptedException interruption) {
                Thread.currentThread().interrupt();
            }
        }
    }

    @Override
    public String toString() {
        return "Connection[" + url + "]";
    }

    // Cancellation

    private void cancel(Pending request, Reason reason) {
        boolean write = false;
        lock.lock();
        try {
            if (!held.isEmpty()) {
                dispatch(List.of());
            }
            if (request.terminal != null || request.reason != null || closed) {
                return;
            }
            request.reason = reason;
            if (core.state() != ClientProtocol.State.OPEN) {
                return;
            }
            if (core.withdraw(request.id)) {
                pending.remove(request.id);
                settle(request, new Event.RequestFailed(request.id, request.cancelled(null, null), false));
                return;
            }
            if (core.cancel(request.id)) {
                write = core.hasDataToSend();
                request.grace = schedule(
                        () -> graceExpired(request), options.cancellationGrace().toNanos());
                if (request.streamed && reason != Reason.CLOSE) {
                    noteUnheard(request);
                }
            }
            request.changed.signalAll();
            readable.signalAll();
        } finally {
            lock.unlock();
        }
        if (write) {
            flushLater();
        }
    }

    private void graceExpired(Pending request) {
        lock.lock();
        try {
            if (request.terminal != null) {
                return;
            }
        } finally {
            lock.unlock();
        }
        abort(new TimeoutException("A cancelled request's answer did not arrive within the cancellation grace of "
                + options.cancellationGrace() + ", so what it did is unknown and the connection is closed."));
    }

    /** Gives a result up: drops its unread rows and cancels it when its answer has not ended. */
    private void giveUp(Pending request) {
        boolean answering;
        lock.lock();
        try {
            request.rows.clear();
            request.bytes = 0;
            answering = request.terminal == null;
            if (answering) {
                request.discarding = true;
                noteUnheard(request);
            }
            readable.signalAll();
        } finally {
            lock.unlock();
        }
        if (answering) {
            cancel(request, Reason.CLOSE);
        }
    }

    // I/O

    private void flush() {
        writeLock.lock();
        try {
            while (true) {
                byte[] bytes;
                List<PingWaiter> carried;
                lock.lock();
                try {
                    if (socketClosed.get() || !core.hasDataToSend()) {
                        return;
                    }
                    bytes = core.dataToSend();
                    carried = pings.stream().filter(PingWaiter::take).toList();
                } finally {
                    lock.unlock();
                }
                for (int at = 0; at < bytes.length; at += PART) {
                    out.write(bytes, at, Math.min(PART, bytes.length - at));
                    lastLeft = System.nanoTime();
                }
                out.flush();
                long written = System.nanoTime();
                lastWrite = written;
                carried.forEach(ping -> ping.written(written));
            }
        } catch (IOException failure) {
            abort(failure);
        } finally {
            writeLock.unlock();
        }
    }

    /** Writes what the core queued from a thread of its own, for a thread that must never block on the socket. */
    private void flushLater() {
        Thread.ofVirtual().name("mnemic-writer-" + url.authority()).start(this::flush);
    }

    private void readLoop() {
        byte[] buffer = new byte[64 * 1024];
        while (true) {
            int count;
            try {
                count = in.read(buffer);
            } catch (IOException failure) {
                abort(failure);
                return;
            }
            if (count > 0) {
                lastRead = System.nanoTime();
            }
            boolean ended;
            boolean write;
            List<Event> events;
            List<StatementAnswer> answers;
            ServerReport told = null;
            Listener pool;
            lock.lock();
            try {
                events = count < 0 ? core.receiveEof() : core.receiveData(buffer, 0, count);
                answers = answers(events);
                pool = listener;
                for (Event event : events) {
                    if (event instanceof Event.ServerGroup push) {
                        told = push.report();
                    }
                }
                if (!answers.isEmpty() || (told != null && pool != null)) {
                    held = events;
                    events = List.of();
                }
            } finally {
                lock.unlock();
            }
            if (told != null && pool != null) {
                pool.told(told);
            }
            report(answers);
            lock.lock();
            try {
                ended = dispatch(events);
                write = core.hasDataToSend();
                if (write) {
                    flushLater();
                }
                while (!closed && mustPause()) {
                    paused = true;
                    readable.awaitUninterruptibly();
                }
                paused = false;
                ended |= closed;
            } finally {
                lock.unlock();
            }
            if (ended || count < 0) {
                closeSocket();
                tellEnd();
                return;
            }
        }
    }

    /**
     * Whether a result's unread rows fill their buffer, or a subscription's unread notifications fill theirs while no
     * request awaits its answer, so the reader stops reading until they are taken. While a request awaits its answer
     * the reader reads on past a subscription's bound, since stopping would hold the answer behind the notifications;
     * the server's own bound on unread pushes protects the connection meanwhile.
     */
    private boolean mustPause() {
        for (Pending request : pending.values()) {
            if (!request.collect
                    && !request.discarding
                    && request.reason == null
                    && (request.rows.size() >= options.rowBuffer() || request.bytes >= options.rowBufferBytes())) {
                return true;
            }
        }
        if (!pending.isEmpty()) {
            return false;
        }
        for (Feed feed : feeds.values()) {
            if (!feed.closing && feed.queue.size() >= options.notificationBuffer()) {
                return true;
            }
        }
        return false;
    }

    /** Hands each event to the request it answers; whether the connection ended. Called under {@link #lock}. */
    private boolean dispatch(List<Event> events) {
        if (held.isEmpty()) {
            return deliver(events);
        }
        // What waits for the handler of statement answers goes first, whoever comes: a caller that stops waiting, or
        // the
        // connection's end, never waits for a handler that does not return.
        List<Event> all = new ArrayList<>(held);
        all.addAll(events);
        held = List.of();
        return deliver(all);
    }

    private boolean deliver(List<Event> events) {
        boolean ended = false;
        Pending overflow = null;
        for (Event event : events) {
            switch (event) {
                case Event.ConnectRepeated repeated -> {
                    // The Connect went again without what its server does not know: its answer is the second one's.
                    Pending request = pending.remove(repeated.requestId());
                    if (request != null) {
                        request.id = repeated.repeatedAs();
                        pending.put(request.id, request);
                    }
                }
                case Event.SchemaReceived received -> {
                    Pending request = pending.get(received.requestId());
                    if (request != null) {
                        request.schema = received.schema();
                        request.shape = new Row.Shape(received.schema());
                        request.changed.signalAll();
                    }
                }
                case Event.RowReceived received -> {
                    Pending request = pending.get(received.requestId());
                    Row.Shape shape = request == null ? null : request.shape;
                    if (request != null && shape != null && !request.discarding) {
                        request.rows.addLast(new Row(shape, received.row(), received.size()));
                        request.bytes += received.size();
                        maxBufferedRows = Math.max(maxBufferedRows, request.rows.size());
                        // After a cancel, the rows received and not yet delivered are held until the terminal frame,
                        // up to their bound.
                        if (request.reason != null && request.bytes > options.cancelledRowLimit()) {
                            overflow = request;
                        }
                        request.changed.signalAll();
                    }
                }
                case Event.StatementAnnotations annotated -> {
                    Pending request = pending.get(annotated.requestId());
                    if (request != null) {
                        request.annotations = annotated.values();
                    }
                }
                case Event.Terminal terminal -> {
                    Pending request = pending.remove(terminal.requestId());
                    // A request whose rows passed their bound in this read is settled as unknown below, even when
                    // its terminal frame arrived in the same read.
                    if (request != null && request != overflow) {
                        if (request.subscribe
                                && terminal instanceof Event.MqlOk ok
                                && ok.subscriptionId() != null
                                && ok.subscriptionKind() != null) {
                            // The feed opens before the next event: the first push can follow the answer at once.
                            feeds.put(ok.subscriptionId(), new Feed(ok.subscriptionId()));
                        }
                        settle(request, terminal);
                    }
                }
                case Event.ChangeNotification notification -> {
                    Feed feed = feeds.get(notification.subscriptionId());
                    if (feed != null) {
                        feed.add(new ChangeNotification(
                                notification.subscriptionId(),
                                notification.collection(),
                                notification.keyType(),
                                notification.key(),
                                Objects.requireNonNull(ChangeType.ofWireName(notification.changeType())),
                                Values.instantOf(notification.timestamp()).atOffset(ZoneOffset.UTC),
                                notification.sourceCollection(),
                                notification.sourceKeyType(),
                                notification.sourceKey()));
                    }
                }
                case Event.PluginNotification notification -> {
                    Feed feed = feeds.get(notification.subscriptionId());
                    if (feed != null) {
                        feed.add(new PluginNotification(
                                notification.subscriptionId(),
                                notification.pluginId(),
                                notification.channel(),
                                notification.payload()));
                    }
                }
                case Event.SubscriptionEnded subscriptionEnded -> {
                    Feed feed = feeds.remove(subscriptionEnded.subscriptionId());
                    if (feed != null) {
                        feed.end(new ServerException(
                                subscriptionEnded.errorClass(),
                                subscriptionEnded.code(),
                                subscriptionEnded.message(),
                                null));
                    }
                }
                case Event.RouteClosed routeClosed -> {
                    Feed feed = feeds.remove(routeClosed.subscriptionId());
                    if (feed != null) {
                        feed.end(routeClosed.error());
                    }
                }
                case Event.Pong pong -> {
                    PingWaiter waiter = pings.pollFirst();
                    if (waiter != null) {
                        waiter.answer(System.nanoTime());
                    }
                }
                case Event.ConnectionClosed connectionClosed -> {
                    closed = true;
                    ended = true;
                    for (Feed feed : feeds.values()) {
                        feed.end(connectionClosed.error());
                    }
                    feeds.clear();
                    for (PingWaiter waiter : pings) {
                        waiter.fail();
                    }
                    pings.clear();
                    readable.signalAll();
                }
                default -> {
                    // A push to a subscription no feed reads, made by SUBSCRIBE text run without subscribe, is dropped.
                }
            }
        }
        if (overflow != null) {
            // The rows a cancelled request sent before its terminal frame passed their bound: the connection closes,
            // and what the request did is unknown.
            IOException passed = new IOException("A cancelled request's undelivered rows passed "
                    + options.cancelledRowLimit() + " bytes before its terminal frame, so the connection is closed.");
            abort(passed);
            if (overflow.terminal == null) {
                pending.remove(overflow.id);
                settle(
                        overflow,
                        new Event.RequestFailed(
                                overflow.id,
                                new ConnectionException(
                                        "The connection to " + url.authority() + " closed: " + passed.getMessage(),
                                        RequestOutcome.UNKNOWN,
                                        passed),
                                true));
            }
            ended = true;
        }
        return ended;
    }

    /**
     * The answers of statements that end within the events, for the handler: none without one, and none for a Connect, a
     * reset, or a request that got no answer. Called under {@link #lock}.
     */
    private List<StatementAnswer> answers(List<Event> events) {
        if (onStatementAnswered == null) {
            return List.of();
        }
        List<StatementAnswer> answers = new ArrayList<>();
        for (Event event : events) {
            if (event instanceof Event.StatementAnnotations annotated) {
                Pending request = pending.get(annotated.requestId());
                if (request != null) {
                    request.annotations = annotated.values();
                }
            } else if (event instanceof Event.Terminal terminal && !(terminal instanceof Event.RequestFailed)) {
                Pending request = pending.get(terminal.requestId());
                if (request == null) {
                    continue;
                }
                String mql = request.mql;
                if (mql != null) {
                    answers.add(new StatementAnswer(mql, !(terminal instanceof Event.ErrorFrame), request.annotations));
                }
            }
        }
        return answers;
    }

    /**
     * Hands the application the answers of statements, on the thread that reads the connection and without {@link #lock},
     * before their callers see them end ({@link #held}).
     */
    private void report(List<StatementAnswer> answers) {
        Consumer<? super StatementAnswer> handler = onStatementAnswered;
        if (handler == null) {
            return;
        }
        for (StatementAnswer answer : answers) {
            try {
                handler.accept(answer);
            } catch (Throwable dropped) {
                // Nothing a handler throws fails the answer it was told of, or ends the thread that reads the
                // connection: an
                // Error does neither, nor an exception a language without checked exceptions throws here.
            }
        }
    }

    private void settle(Pending request, Event.Terminal terminal) {
        request.terminal = terminal;
        noteTransaction(terminal);
        notePosition(request, terminal);
        Delivery delivery = request.delivery;
        if (delivery != null) {
            delivery.terminal = terminal;
            delivery.cancelled = request.reason != null;
            delivery.leftNoTransaction = switch (terminal) {
                case Event.MqlOk ok -> !ok.sessionState().holdsTransaction();
                case Event.ResultEnd end -> !end.sessionState().holdsTransaction();
                default -> false;
            };
        }
        ScheduledFuture<?> timeout = request.timeout;
        if (timeout != null) {
            timeout.cancel(false);
        }
        ScheduledFuture<?> grace = request.grace;
        if (grace != null) {
            grace.cancel(false);
        }
        Runnable detach = request.detach;
        if (detach != null) {
            detach.run();
        }
        if (request.discarding) {
            request.rows.clear();
            request.bytes = 0;
        }
        request.changed.signalAll();
        readable.signalAll();
    }

    /** Notes which transaction an answer leaves the session with. Called under {@link #lock}. */
    private void noteTransaction(Event.Terminal terminal) {
        SessionState left = switch (terminal) {
            case Event.MqlOk ok -> ok.sessionState();
            case Event.ResultEnd end -> end.sessionState();
            default -> null;
        };
        if (left != null && !left.holdsTransaction()) {
            ownTransaction = null;
        } else if (terminal instanceof Event.MqlOk ok && ok.txId() != null) {
            ownTransaction = ok.txId();
        }
    }

    /** Ends the connection on a failure of its own: the socket, the grace or a deadline. */
    private void abort(Throwable cause) {
        lock.lock();
        try {
            dispatch(core.connectionLost(cause));
            closed = true;
            readable.signalAll();
        } finally {
            lock.unlock();
        }
        closeSocket();
        timers.shutdown();
        tellEnd();
    }

    private void closeSocket() {
        if (socketClosed.compareAndSet(false, true)) {
            Sockets.closeQuietly(socket);
        }
    }

    private @Nullable ScheduledFuture<?> schedule(Runnable task, long delayNanos) {
        try {
            return timers.schedule(task, Math.max(0, delayNanos), TimeUnit.NANOSECONDS);
        } catch (RejectedExecutionException shutDown) {
            return null;
        }
    }

    private void heartbeat() {
        long interval = options.heartbeatInterval().toNanos();
        long idle = System.nanoTime() - lastWrite;
        boolean write = false;
        lock.lock();
        try {
            if (closed || core.state() != ClientProtocol.State.OPEN) {
                return;
            }
            if (idle >= interval) {
                core.ping(payload(System.nanoTime()));
                pings.addLast(new PingWaiter(null));
                write = true;
                idle = 0;
            }
        } finally {
            lock.unlock();
        }
        if (write) {
            flushLater();
        }
        heartbeatTask = schedule(this::heartbeat, interval - idle);
    }

    private MnemicException closedFailure(String message) {
        MnemicException failure = core.error();
        if (failure instanceof ServerException ended) {
            return forCaller(ended);
        }
        return new ConnectionException(message, RequestOutcome.UNKNOWN, failure);
    }

    // Failures

    /** The error of an answer, of unknown outcome when the server marked it with the transaction it left in doubt. */
    private static ServerException serverException(Event.ErrorFrame error) {
        UUID inDoubt = error.txId();
        if (inDoubt != null) {
            return new TransactionOutcomeUnknownException(
                    error.errorClass(), error.code(), error.message(), error.sessionState(), inDoubt, null);
        }
        return new ServerException(error.errorClass(), error.code(), error.message(), error.sessionState());
    }

    /** The failure the reader recorded, thrown again from the caller's own stack, the reader's kept as its cause. */
    static MnemicException forCaller(MnemicException failure) {
        String message = Objects.requireNonNullElse(
                failure.getMessage(), failure.getClass().getSimpleName());
        return switch (failure) {
            case ProtocolException fault -> new ProtocolException(message, fault.category(), fault.outcome(), fault);
            case SessionTerminatedException terminated ->
                new SessionTerminatedException(
                        terminated.errorClass(), terminated.code(), terminated.serverMessage(), terminated);
            case SessionEndedException ended -> new SessionEndedException(ended.reason(), ended.serverMessage(), ended);
            case ConnectionException lost -> new ConnectionException(message, lost.outcome(), lost);
            case RequestTimeoutException timedOut ->
                new RequestTimeoutException(message, timedOut.sessionState().orElse(null), timedOut);
            case CancelledException cancelled ->
                new CancelledException(message, cancelled.sessionState().orElse(null), cancelled);
            default -> failure;
        };
    }

    /** A Ping awaiting its Pong; a heartbeat's has no waiter. */
    private static final class PingWaiter {
        final @Nullable Condition changed;
        long answeredAt = -1;
        boolean failed;
        private boolean taken;
        volatile long writtenAt;
        volatile boolean written;

        /** Whether it asks for a sign of life, and the time it has for one from now on, when that changed. */
        boolean probes;

        @Nullable
        Duration hurried;

        /** Whether the Ping is among the bytes taken to be written now, which it is once. */
        boolean take() {
            boolean first = !taken;
            taken = true;
            return first;
        }

        void written(long at) {
            writtenAt = at;
            written = true;
        }

        PingWaiter(@Nullable Condition changed) {
            this.changed = changed;
        }

        void answer(long at) {
            answeredAt = at;
            if (changed != null) {
                changed.signalAll();
            }
        }

        void fail() {
            failed = true;
            if (changed != null) {
                changed.signalAll();
            }
        }
    }

    /** A request awaiting its terminal answer, and the rows of its answer not read yet. */
    private final class Pending implements Rows.Source {
        long id;
        boolean collect;
        boolean subscribe;
        final Condition changed = lock.newCondition();
        final ArrayDeque<Row> rows = new ArrayDeque<>();
        long bytes;

        /** The statement's text; none for a Connect or a ResetSession. */
        @Nullable
        String mql;

        /**
         * The transaction whose commit is of unknown outcome when the request is written and never answered, on a
         * connection that reports it: the one the statement named, or a {@code COMMIT}'s; none for any other request.
         */
        @Nullable
        UUID commits;

        /** Whether the caller holds the answer's rows, as they arrive. */
        boolean streamed;

        /** The bounds it was sent with as a declared read; none for any other statement. */
        Frames.@Nullable ReadBounds read;

        /** Whether the {@code COMMIT} of the transaction it surely runs in alone makes what it writes last. */
        boolean inside;

        final long sentAt = System.nanoTime();

        /** The values the server's plugins set on the answer, which its terminal frame follows. */
        Map<String, Object> annotations = Map.of();

        @Nullable
        ResultSchema schema;

        Row.@Nullable Shape shape;
        Event.@Nullable Terminal terminal;

        @Nullable
        Reason reason;

        boolean discarding;
        boolean interrupted;

        @Nullable
        Duration timeoutAfter;

        @Nullable
        ScheduledFuture<?> timeout;

        @Nullable
        ScheduledFuture<?> grace;

        @Nullable
        Runnable detach;

        Rows.@Nullable End end;

        Instrumentation.@Nullable Operation operation;

        @Nullable
        Delivery delivery;

        /** The failure the terminal answer reports, once {@link #terminalFailure()} built it. */
        @Nullable
        MnemicException reported;

        Pending(long id, boolean collect) {
            this.id = id;
            this.collect = collect;
        }

        /**
         * Waits under {@link #lock} until the condition holds or the request settled. An interruption cancels the
         * request, except one of an owed cleanup, and the wait goes on for its answer; the thread's interrupt status is
         * restored once the caller is done.
         */
        void await(BooleanSupplier ready) {
            while (!ready.getAsBoolean() && terminal == null) {
                try {
                    changed.await();
                } catch (InterruptedException interruption) {
                    interrupted = true;
                    if (!inCleanup()) {
                        WireConnection.this.cancel(this, Reason.INTERRUPT);
                    }
                }
            }
        }

        void restoreInterrupt() {
            if (interrupted) {
                interrupted = false;
                Thread.currentThread().interrupt();
            }
        }

        CancelledException cancelled(@Nullable SessionState state, @Nullable Throwable cause) {
            Reason why = Objects.requireNonNullElse(reason, Reason.CANCEL);
            return switch (why) {
                case TIMEOUT ->
                    new RequestTimeoutException(
                            "The request timed out after " + timeoutAfter + " and was cancelled.", state, cause);
                case INTERRUPT -> {
                    CancelledException interrupted = new CancelledException(
                            "The request was cancelled because the thread waiting for it was interrupted.",
                            state,
                            new InterruptedException());
                    if (cause != null) {
                        interrupted.addSuppressed(cause);
                    }
                    yield interrupted;
                }
                case CLOSE -> new CancelledException("The rows were closed before they ran out.", state, cause);
                case CANCEL -> new CancelledException("The request was cancelled.", state, cause);
            };
        }

        /** The failure an Error that settled the request reports: cancellation, or the server's error. */
        MnemicException failure(Event.ErrorFrame error) {
            ServerException server = serverException(error);
            if (reason != null && error.answersCancellation()) {
                return cancelled(error.sessionState(), server);
            }
            return server;
        }

        /**
         * The failure of the request, which gets no answer: the connection's, or its cancellation when the notice that ended
         * the session failed a request its caller cancelled, since the session never ran it to an outcome. A commit the
         * connection reports on that was written and never answered is of unknown outcome, cancelled or not, also when some
         * of its rows are already with their caller; the notice that ends a session fails only requests that never ran.
         */
        MnemicException failure(Event.RequestFailed failed) {
            MnemicException failure = forCaller(failed.error());
            UUID transaction = commits;
            if (transaction != null && failed.written() && failure instanceof ConnectionException) {
                return TransactionOutcomeUnknownException.unanswered(transaction, failure);
            }
            return reason != null && failure instanceof ServerException notice ? cancelled(null, notice) : failure;
        }

        /**
         * The failure the rows' settled answer reports, or {@code null} for one that ended them as their outcome: built
         * once, so the reader the rows throw it to and the transaction that settles them hold the very same failure.
         */
        @Nullable
        MnemicException terminalFailure() {
            if (reported == null) {
                reported = switch (Objects.requireNonNull(terminal)) {
                    case Event.ErrorFrame error -> failure(error);
                    case Event.RequestFailed requestFailed -> failure(requestFailed);
                    case Event.ResultEnd resultEnd
                    when reason != null && !resultEnd.statementOutcome() -> cancelled(resultEnd.sessionState(), null);
                    default -> null;
                };
            }
            return reported;
        }

        @Override
        public @Nullable Row next() {
            lock.lock();
            try {
                while (true) {
                    Event.Terminal settled = terminal;
                    MnemicException failure = settled == null ? null : terminalFailure();
                    // Of several servers a failure comes behind the rows read before it, so that work whose rows were
                    // handed over is never sent again.
                    if (failure != null && (rows.isEmpty() || reason != null || !severalServers)) {
                        rows.clear();
                        throw finished(failure);
                    }
                    // Rows that arrive after a cancel wait until the answer says whether they are its outcome.
                    boolean holding = reason != null && settled == null;
                    if (!holding && !rows.isEmpty()) {
                        Row row = rows.pollFirst();
                        bytes -= row.wireSize;
                        readable.signalAll();
                        return row;
                    }
                    if (settled instanceof Event.ResultEnd resultEnd) {
                        end = new Rows.End(
                                resultEnd.sessionState(),
                                resultEnd.statementOutcome(),
                                resultEnd.totalCount(),
                                position(this));
                        finished(null);
                        return null;
                    }
                    if (settled != null) {
                        throw new IllegalStateException("Rows answered with " + settled);
                    }
                    try {
                        changed.await();
                    } catch (InterruptedException interruption) {
                        interrupted = true;
                        if (!inCleanup()) {
                            WireConnection.this.cancel(this, Reason.INTERRUPT);
                        }
                    }
                }
            } finally {
                lock.unlock();
                restoreInterrupt();
            }
        }

        @Override
        public Rows.End end() {
            lock.lock();
            try {
                return Objects.requireNonNull(end, "The answer has not ended.");
            } finally {
                lock.unlock();
            }
        }

        /** Ends the rows' operation, once, and returns the failure that ended them. */
        <E extends @Nullable RuntimeException> E finished(E failure) {
            Instrumentation.Operation ending = operation;
            operation = null;
            endOperation(ending, failure);
            return failure;
        }

        @Override
        public @Nullable MnemicException settle() {
            lock.lock();
            try {
                // Rows nobody reads must not stop the answers behind them; they stay readable after the settle.
                collect = true;
                readable.signalAll();
                await(() -> terminal != null);
                return terminalFailure();
            } finally {
                lock.unlock();
                restoreInterrupt();
            }
        }

        @Override
        public void cancel() {
            WireConnection.this.cancel(this, Reason.CANCEL);
        }

        @Override
        public void close() {
            lock.lock();
            try {
                finished(null);
            } finally {
                lock.unlock();
            }
            giveUp(this);
        }
    }

    /** The routing of one subscription's pushes to its reader: a bounded queue and how the subscription ended. */
    private final class Feed implements Subscription.Source {
        final String id;
        /** The lease the subscription was made through, none for none; set once its SUBSCRIBE was answered. */
        @Nullable
        Lease via;

        final Condition changed = lock.newCondition();
        final ArrayDeque<Notification> queue = new ArrayDeque<>();
        boolean ended;
        boolean closing;

        @Nullable
        MnemicException failure;

        Feed(String id) {
            this.id = id;
        }

        /** A routed push, in arrival order. Called under {@link #lock}. */
        void add(Notification notification) {
            if (!ended && !closing) {
                queue.addLast(notification);
                changed.signalAll();
            }
        }

        /**
         * The end: with a failure the application reads after the notifications before it, or quietly, which drops the
         * notifications not read. Called under {@link #lock}.
         */
        void end(@Nullable MnemicException cause) {
            if (ended) {
                return;
            }
            ended = true;
            failure = cause;
            if (cause == null) {
                queue.clear();
            }
            changed.signalAll();
            readable.signalAll();
        }

        @Override
        public @Nullable Notification take(long timeoutNanos) {
            long deadline = timeoutNanos < 0 ? 0 : System.nanoTime() + timeoutNanos;
            lock.lock();
            try {
                while (true) {
                    Notification next = queue.pollFirst();
                    if (next != null) {
                        if (queue.size() < options.notificationBuffer()) {
                            readable.signalAll();
                        }
                        return next;
                    }
                    if (ended) {
                        MnemicException cause = failure;
                        if (cause != null) {
                            throw forCaller(cause);
                        }
                        return null;
                    }
                    try {
                        if (timeoutNanos < 0) {
                            changed.await();
                        } else {
                            long remaining = deadline - System.nanoTime();
                            if (remaining <= 0) {
                                return null;
                            }
                            changed.awaitNanos(remaining);
                        }
                    } catch (InterruptedException interruption) {
                        // The wait ends; the subscription stays open for its owner to read on or close.
                        Thread.currentThread().interrupt();
                        throw new CancelledException("Waiting for a notification was interrupted.", null, interruption);
                    }
                }
            } finally {
                lock.unlock();
            }
        }

        @Override
        public boolean ended() {
            lock.lock();
            try {
                return ended && queue.isEmpty();
            } finally {
                lock.unlock();
            }
        }

        @Override
        public void close() {
            boolean routed;
            lock.lock();
            try {
                if (closing || ended) {
                    queue.clear();
                    failure = null;
                    ended = true;
                    return;
                }
                closing = true;
                queue.clear();
                readable.signalAll();
                routed = !closed
                        && admits(via)
                        && core.state() == ClientProtocol.State.OPEN
                        && core.subscriptions().containsKey(id);
            } finally {
                lock.unlock();
            }
            try {
                if (routed) {
                    withInterruptSetAside(() -> executeUntraced(
                            Statement.of("UNSUBSCRIBE @id", java.util.Map.of("id", id)),
                            RequestOptions.none(),
                            null,
                            via));
                }
            } catch (Lease.GivenBack ended) {
                // The lease was given back, whose return ended the subscription; the connection is no longer its own.
            } catch (ServerException refused) {
                // A SubscriptionEnded that crossed the UNSUBSCRIBE is answered UNKNOWN_OBJECT: it ended either way.
                if (!refused.code().equals("UNKNOWN_OBJECT")) {
                    throw refused;
                }
            } finally {
                lock.lock();
                try {
                    if (admits(via) && core.state() == ClientProtocol.State.OPEN) {
                        core.releaseSubscription(id);
                    }
                    feeds.remove(id, this);
                    end(null);
                } finally {
                    lock.unlock();
                }
            }
        }
    }
}
