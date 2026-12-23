// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import io.mnemic.client.internal.transport.ConnectionUrl;
import io.mnemic.client.internal.transport.Tls;
import java.time.Duration;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.RejectedExecutionException;
import java.util.concurrent.ScheduledThreadPoolExecutor;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.locks.Condition;
import java.util.concurrent.locks.ReentrantLock;
import java.util.function.Supplier;
import org.jspecify.annotations.Nullable;

/**
 * Connections to one server, as one database, user and set of options, leased one holder at a time. {@link #acquire()}
 * leases one until it is closed; {@link #query}, {@link #execute}, {@link #runTransaction}, {@link #batch} and
 * {@link #subscribe} lease one for their call, a query until its rows end or close and a subscription until it ends.
 *
 * <p>Every lease has the conventions page's guarantees: a connection whose answers reported session state since its
 * last Connect or reset is reset before it serves again, and closed at once when the reset fails or is late; one given
 * back while a request on it still awaits its answer is closed, so nothing one holder sent reaches the next; one reused
 * after reading nothing from its server for the health-check bypass is probed with a Ping and replaced when its Pong is
 * late; and one that faulted, read SessionTerminated or the end of its stream, or used up its request identifiers is
 * never leased again. An acquire that finds every connection leased waits, in arrival order, up to the acquire timeout,
 * then fails with a {@link PoolExhaustedException}. Idle connections close after the idle timeout, and those whose
 * session ended while they sat idle at the next eviction pass.
 */
public final class ConnectionPool implements AutoCloseable {
    private final ConnectionUrl url;
    private final PoolOptions options;
    private final String server;
    private final ReentrantLock lock = new ReentrantLock();
    private final Condition returned = lock.newCondition();
    private final ArrayDeque<Idle> idle = new ArrayDeque<>();
    private final ArrayDeque<Waiter> waiters = new ArrayDeque<>();
    private final Set<Lease> leases = new HashSet<>();
    private final ScheduledThreadPoolExecutor evictor;
    private final Instrumentation.@Nullable PoolInstruments instruments;
    private final java.util.concurrent.ScheduledFuture<?> evictions;
    private int open;

    /** The connections being opened, counted among {@link #open} but in neither state until they are open. */
    private int opening;

    private boolean closed;

    private record Idle(WireConnection connection, long since) {}

    /** An acquire waiting for a connection: handed one a holder gave back, or allowed to open one. */
    private static final class Waiter {
        final Condition changed;

        @Nullable
        WireConnection handed;

        boolean mayOpen;

        Waiter(Condition changed) {
            this.changed = changed;
        }
    }

    private ConnectionPool(ConnectionUrl url, PoolOptions options) {
        this.url = url;
        this.options = options;
        this.server = url.authority() + "/" + url.boundDatabase();
        this.evictor = new ScheduledThreadPoolExecutor(
                1, Thread.ofVirtual().name("mnemic-pool-" + server).factory());
        this.evictor.setRemoveOnCancelPolicy(true);
        Instrumentation instrumentation = options.connection().instrumentation().orElse(null);
        this.instruments = instrumentation == null
                ? null
                : instrumentation.startPool(new Instrumentation.PoolInfo(
                        options.name().orElse(server),
                        url.host(),
                        url.port(),
                        url.boundDatabase(),
                        options.maxSize(),
                        this::statistics));
        long interval = options.evictionInterval().toNanos();
        this.evictions = this.evictor.scheduleWithFixedDelay(this::evict, interval, interval, TimeUnit.NANOSECONDS);
    }

    /**
     * A pool of connections to the server a URL names; it opens none until an acquire needs one.
     *
     * @throws IllegalArgumentException for a URL the grammar refuses, and for a URL's fingerprint that the options'
     *     fingerprint, trust store or authorities contradict, and for session parameters the URL and the options
     *     cannot both give
     */
    public static ConnectionPool open(String url, PoolOptions options) {
        ConnectionUrl parsed = ConnectionUrl.parse(url);
        options.connection().refuseTlsOptionsWithoutTls(parsed);
        options.connection().connectRequest(parsed);
        if (parsed.tls()) {
            // Every connection the pool opens trusts its server alike, so a contradiction is refused before the first.
            Tls.fingerprint(parsed, options.connection().tls());
        }
        return new ConnectionPool(parsed, options);
    }

    /** A pool with the default options. */
    public static ConnectionPool open(String url) {
        return open(url, PoolOptions.defaults());
    }

    /** The pool's connections and waiting acquires now. */
    public PoolStatistics statistics() {
        lock.lock();
        try {
            return new PoolStatistics(idle.size(), open - idle.size() - opening, waiters.size(), options.maxSize());
        } finally {
            lock.unlock();
        }
    }

    // Leasing

    /**
     * Leases a connection to the caller until it closes it: an idle one, checked first, a new one while the pool has
     * room, or else the first one given back, waiting in arrival order up to the acquire timeout.
     *
     * @throws PoolExhaustedException when every connection stayed leased for the acquire timeout
     * @throws ConnectionException or {@link ServerException} when opening a connection failed
     * @throws IllegalStateException when the pool is closed
     */
    public Connection acquire() {
        long started = System.nanoTime();
        long deadline = started + options.acquireTimeout().toNanos();
        while (true) {
            WireConnection candidate = null;
            boolean handed = false;
            boolean openNew = false;
            lock.lock();
            try {
                if (closed) {
                    throw new IllegalStateException("The pool is closed.");
                }
                Idle ready = idle.pollFirst();
                if (ready != null) {
                    candidate = ready.connection();
                } else if (open < options.maxSize()) {
                    open++;
                    opening++;
                    openNew = true;
                } else {
                    Waiter waiter = new Waiter(lock.newCondition());
                    waiters.addLast(waiter);
                    awaitTurn(waiter, started, deadline);
                    if (waiter.handed != null) {
                        candidate = waiter.handed;
                        handed = true;
                    } else {
                        openNew = true;
                    }
                }
            } finally {
                lock.unlock();
            }
            if (openNew) {
                return lease(openConnection(), started);
            }
            WireConnection connection = java.util.Objects.requireNonNull(candidate);
            if (!connection.reusable()) {
                discard(connection);
                continue;
            }
            // A connection handed straight from a holder was just used; one taken idle is probed unless it read lately.
            boolean recent = System.nanoTime() - connection.lastRead()
                    < options.healthCheckBypass().toNanos();
            if (!handed && !recent && !connection.healthy(options.healthCheckTimeout())) {
                discard(connection);
                continue;
            }
            return lease(connection, started);
        }
    }

    /** Waits, under {@link #lock}, until the waiter is handed a connection or allowed to open one. */
    private void awaitTurn(Waiter waiter, long started, long deadline) {
        while (waiter.handed == null && !waiter.mayOpen) {
            if (closed) {
                waiters.remove(waiter);
                throw new IllegalStateException("The pool closed while the acquire waited.");
            }
            long remaining = deadline - System.nanoTime();
            if (remaining <= 0) {
                waiters.remove(waiter);
                if (instruments != null) {
                    instruments.acquireTimedOut();
                }
                throw new PoolExhaustedException(
                        server, options.maxSize(), Duration.ofNanos(System.nanoTime() - started));
            }
            try {
                waiter.changed.awaitNanos(remaining);
            } catch (InterruptedException interruption) {
                waiters.remove(waiter);
                giveTurnOn(waiter);
                Thread.currentThread().interrupt();
                throw new CancelledException("The acquire was interrupted while it waited.", null, interruption);
            }
        }
    }

    /** A waiter that leaves after it was handed a connection or a turn passes it to the next one. */
    private void giveTurnOn(Waiter waiter) {
        WireConnection connection = waiter.handed;
        if (connection != null) {
            Waiter next = waiters.pollFirst();
            if (next != null) {
                next.handed = connection;
                next.changed.signal();
            } else {
                idle.addFirst(new Idle(connection, System.nanoTime()));
            }
        } else if (waiter.mayOpen) {
            open--;
            opening--;
            grantNext();
        }
    }

    private WireConnection openConnection() {
        long started = System.nanoTime();
        try {
            WireConnection connection = WireConnection.open(url, options.connection());
            lock.lock();
            try {
                opening--;
            } finally {
                lock.unlock();
            }
            if (instruments != null) {
                instruments.connectionCreated(Duration.ofNanos(System.nanoTime() - started));
            }
            return connection;
        } catch (RuntimeException failure) {
            lock.lock();
            try {
                open--;
                opening--;
                grantNext();
            } finally {
                lock.unlock();
            }
            throw failure;
        }
    }

    private Lease lease(WireConnection connection, long started) {
        Lease lease = new Lease(this, connection);
        connection.lease(lease);
        boolean refused;
        lock.lock();
        try {
            refused = closed;
            if (refused) {
                open--;
            } else {
                leases.add(lease);
            }
        } finally {
            lock.unlock();
        }
        if (refused) {
            connection.close();
            throw new IllegalStateException("The pool closed while the acquire waited.");
        }
        if (instruments != null) {
            instruments.acquireWaited(Duration.ofNanos(System.nanoTime() - started));
        }
        return lease;
    }

    /** Lets the first waiter open a connection, when the pool has room. Called under {@link #lock}. */
    private void grantNext() {
        if (open < options.maxSize()) {
            Waiter next = waiters.pollFirst();
            if (next != null) {
                open++;
                opening++;
                next.mayOpen = true;
                next.changed.signal();
            }
        }
    }

    private void discard(WireConnection connection) {
        connection.close();
        lock.lock();
        try {
            open--;
            grantNext();
            returned.signalAll();
        } finally {
            lock.unlock();
        }
    }

    /** A lease came back: its connection goes to the first waiter, the idle set, or is closed. */
    void giveBack(Lease lease) {
        WireConnection connection = lease.underlying();
        if (instruments != null) {
            instruments.connectionUsed(Duration.ofNanos(System.nanoTime() - lease.since()));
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
            leases.remove(lease);
            if (keep && !closed) {
                Waiter next = waiters.pollFirst();
                if (next != null) {
                    next.handed = connection;
                    next.changed.signal();
                } else {
                    idle.addFirst(new Idle(connection, System.nanoTime()));
                }
            } else {
                close = true;
                open--;
                grantNext();
            }
            returned.signalAll();
        } finally {
            lock.unlock();
        }
        if (close) {
            connection.close();
        }
    }

    /** Closes idle connections past the idle timeout, and those whose session ended while they sat idle. */
    private void evict() {
        List<WireConnection> evicted = new ArrayList<>();
        long now = System.nanoTime();
        long timeout = options.idleTimeout().toNanos();
        lock.lock();
        try {
            idle.removeIf(entry -> {
                boolean expired = timeout > 0 && now - entry.since() >= timeout;
                if (expired || !entry.connection().reusable()) {
                    evicted.add(entry.connection());
                    open--;
                    return true;
                }
                return false;
            });
            for (int index = 0; index < evicted.size(); index++) {
                grantNext();
            }
        } finally {
            lock.unlock();
        }
        for (WireConnection connection : evicted) {
            connection.close();
        }
    }

    // Statements on a lease of their own

    /**
     * Leases a connection for a call that runs the operation given. When none is leased, as when the pool is exhausted,
     * a connection fails to open or the waiting thread is interrupted, the operation is reported to telemetry as one
     * that failed, as a connection reports a statement it refuses, and the failure is thrown.
     */
    private Lease leaseFor(Supplier<Instrumentation.OperationInfo> operation) {
        try {
            return (Lease) acquire();
        } catch (RuntimeException failure) {
            reportUnleased(operation, failure);
            throw failure;
        }
    }

    /**
     * Reports an operation that ended without a connection leased for it, on the thread that ran it: one that failed
     * before a lease, with its failure, or an empty batch, which needs none, without.
     */
    private void reportUnleased(Supplier<Instrumentation.OperationInfo> operation, @Nullable Throwable failure) {
        Instrumentation observer = options.connection().instrumentation().orElse(null);
        if (observer != null) {
            observer.startOperation(operation.get()).end(failure);
        }
    }

    /** Runs a statement on a leased connection and streams its rows; the lease goes back when the rows end or close. */
    public Rows query(Statement statement, RequestOptions requestOptions) {
        Connection lease = leaseFor(() -> WireConnection.statementOperation(url, statement.text()));
        try {
            return lease.query(statement, requestOptions).onEnd(lease::close);
        } catch (RuntimeException failure) {
            lease.close();
            throw failure;
        }
    }

    /** Runs a statement on a leased connection and streams its rows. */
    public Rows query(Statement statement) {
        return query(statement, RequestOptions.none());
    }

    /** Runs MQL text on a leased connection and streams its rows. */
    public Rows query(String mql) {
        return query(Statement.of(mql), RequestOptions.none());
    }

    /** Runs MQL text with its parameters on a leased connection and streams its rows. */
    public Rows query(String mql, Map<String, ?> parameters) {
        return query(Statement.of(mql, parameters), RequestOptions.none());
    }

    /** Runs a statement on a connection leased for the call and returns its whole answer. */
    public Outcome execute(Statement statement, RequestOptions requestOptions) {
        try (Connection lease = leaseFor(() -> WireConnection.statementOperation(url, statement.text()))) {
            return lease.execute(statement, requestOptions);
        }
    }

    /** Runs a statement on a connection leased for the call. */
    public Outcome execute(Statement statement) {
        return execute(statement, RequestOptions.none());
    }

    /** Runs MQL text on a connection leased for the call. */
    public Outcome execute(String mql) {
        return execute(Statement.of(mql), RequestOptions.none());
    }

    /** Runs MQL text with its parameters on a connection leased for the call. */
    public Outcome execute(String mql, Map<String, ?> parameters) {
        return execute(Statement.of(mql, parameters), RequestOptions.none());
    }

    /**
     * Runs work in a transaction on a leased connection and commits it, as {@link Connection#runTransaction} does,
     * keeping the lease for every attempt while its connection lives, and runs it again on a new lease where the failure
     * that decides an attempt is the end of the session before its {@code COMMIT} was written, since a session that
     * ends rolls its transaction back, or a retryable error the connection ended behind. An attempt that gets no lease
     * reports its {@code BEGIN} as an operation that failed, as a statement of the pool's does.
     */
    public <T extends @Nullable Object> T runTransaction(
            TransactionOptions transactionOptions, TransactionWork<T> work) {
        Transactions.Source leases = new Transactions.Source() {
            @Override
            public Transactions.Held acquire() {
                return leaseFor(() -> WireConnection.statementOperation(url, transactionOptions.beginText()));
            }

            @Override
            public boolean reconnects() {
                return true;
            }

            @Override
            public @Nullable Lease lease() {
                return null;
            }
        };
        return Transactions.run(leases, transactionOptions, work);
    }

    /** Runs work in a transaction with the default retry policy. */
    public <T extends @Nullable Object> T runTransaction(TransactionWork<T> work) {
        return runTransaction(TransactionOptions.defaults(), work);
    }

    /**
     * Runs statements as one atomic batch on a connection leased for the call. An empty batch sends nothing, so it
     * leases no connection: it returns the empty list, reported as a batch of size 0, also on a pool the application
     * closed or one whose every connection is leased.
     */
    public List<Outcome> batch(List<Statement> statements, BatchOptions batchOptions) {
        if (statements.isEmpty()) {
            reportUnleased(() -> WireConnection.batchOperation(url, statements), null);
            return List.of();
        }
        try (Connection lease = leaseFor(() -> WireConnection.batchOperation(url, statements))) {
            return lease.batch(statements, batchOptions);
        }
    }

    /** Runs statements as one atomic batch on a connection leased for the call. */
    public List<Outcome> batch(List<Statement> statements) {
        return batch(statements, BatchOptions.none());
    }

    /**
     * Runs a {@code SUBSCRIBE} statement on a leased connection, which the subscription holds until it is closed or its
     * end was read; the lease is then given back and its session reset. A statement that is no {@code SUBSCRIBE} is
     * refused before a connection is leased, so it neither waits for one nor fails as an exhausted pool.
     *
     * @throws IllegalArgumentException for a statement whose leading word is not {@code SUBSCRIBE}
     */
    public Subscription subscribe(Statement statement, RequestOptions requestOptions) {
        Supplier<Instrumentation.OperationInfo> operation =
                () -> WireConnection.statementOperation(url, statement.text());
        try {
            WireConnection.requireSubscribe(statement);
        } catch (IllegalArgumentException refused) {
            reportUnleased(operation, refused);
            throw refused;
        }
        Lease lease = leaseFor(operation);
        try {
            return lease.underlying().subscribe(statement, requestOptions, lease::close, lease);
        } catch (RuntimeException failure) {
            lease.close();
            throw failure;
        }
    }

    /** Runs a {@code SUBSCRIBE} statement on a leased connection. */
    public Subscription subscribe(Statement statement) {
        return subscribe(statement, RequestOptions.none());
    }

    /** Runs {@code SUBSCRIBE} text on a leased connection. */
    public Subscription subscribe(String mql) {
        return subscribe(Statement.of(mql), RequestOptions.none());
    }

    // Closing

    /** Closes the pool, waiting the close timeout for leases to come back. */
    @Override
    public void close() {
        close(options.closeTimeout());
    }

    /**
     * Closes the pool: refuses the waiting and later acquires, closes the idle connections, waits for every lease to be
     * given back, closing its connection, and once the timeout passed closes the connections still leased.
     */
    public void close(Duration timeout) {
        List<WireConnection> closing = new ArrayList<>();
        lock.lock();
        try {
            if (!closed) {
                closed = true;
                for (Waiter waiter : waiters) {
                    waiter.changed.signal();
                }
                for (Idle entry : idle) {
                    closing.add(entry.connection());
                    open--;
                }
                idle.clear();
            }
        } finally {
            lock.unlock();
        }
        for (WireConnection connection : closing) {
            connection.close();
        }
        List<Lease> stillLeased;
        lock.lock();
        try {
            long deadline = System.nanoTime() + timeout.toNanos();
            while (!leases.isEmpty()) {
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
            stillLeased = new ArrayList<>(leases);
        } finally {
            lock.unlock();
        }
        for (Lease lease : stillLeased) {
            lease.underlying().close();
        }
        evictions.cancel(false);
        evictor.shutdownNow();
        if (instruments != null) {
            instruments.close();
        }
    }

    @Override
    public String toString() {
        return "ConnectionPool[" + server + ", " + statistics() + "]";
    }

    /** Runs a task on the pool's scheduler, for tests of eviction. */
    void evictNow() {
        try {
            evictor.submit(this::evict).get();
        } catch (InterruptedException interruption) {
            Thread.currentThread().interrupt();
        } catch (RejectedExecutionException | java.util.concurrent.ExecutionException ignored) {
            // A closed pool evicts nothing.
        }
    }
}
