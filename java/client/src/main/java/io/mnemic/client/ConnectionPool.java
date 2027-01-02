// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import io.mnemic.client.internal.groups.SentAgain;
import io.mnemic.client.internal.transport.ConnectionUrl;
import io.mnemic.client.internal.transport.Tls;
import java.time.Duration;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.Optional;
import java.util.UUID;
import java.util.concurrent.RejectedExecutionException;
import java.util.concurrent.ScheduledThreadPoolExecutor;
import java.util.concurrent.TimeUnit;
import java.util.function.Supplier;
import org.jspecify.annotations.Nullable;

/**
 * Connections to one server, or to each of several that hold the same data, as one database, user and set of options,
 * leased one holder at a time. {@link #acquire()}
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
 *
 * <p>With several servers, one takes writes and the others only read. The pool learns which from the servers themselves,
 * sends each call to one that fits its {@link Reads}, and goes on with another when one is gone. It sends work again only
 * when it knows that the first had no effect, asks what became of a transaction function's {@code COMMIT} whose answer
 * was lost, and fails with a {@link NoServerException} when no server fits in time. A lease and a subscription stay on
 * the server they began on. {@link #servers()} says what the pool knows of each.
 */
public final class ConnectionPool implements AutoCloseable {
    private final ConnectionUrl url;
    private final PoolOptions options;
    private final String server;
    private final ServerConnections connections;
    private final ScheduledThreadPoolExecutor evictor;
    private final java.util.concurrent.ScheduledFuture<?> evictions;

    private ConnectionPool(ConnectionUrl url, PoolOptions options, ServerConnections.Settings settings) {
        this.url = url;
        this.options = options;
        this.server = url.authority() + "/" + url.boundDatabase();
        this.evictor = new ScheduledThreadPoolExecutor(
                1, Thread.ofVirtual().name("mnemic-pool-" + server).factory());
        this.evictor.setRemoveOnCancelPolicy(true);
        this.connections = new ServerConnections(
                url,
                options,
                settings,
                evictor,
                options.connection().instrumentation().orElse(null));
        long interval = options.evictionInterval().toNanos();
        this.evictions =
                this.evictor.scheduleWithFixedDelay(connections::evict, interval, interval, TimeUnit.NANOSECONDS);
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
            Tls.fingerprints(parsed, options.connection().tls());
        }
        return new ConnectionPool(parsed, options, ServerConnections.Settings.of(parsed, options));
    }

    /** A pool with the default options. */
    public static ConnectionPool open(String url) {
        return open(url, PoolOptions.defaults());
    }

    /** The pool's connections, to every server it knows, and the callers that wait now. */
    public PoolStatistics statistics() {
        return connections.statistics();
    }

    /**
     * The servers the pool knows now: those of its server group once one told of it, and until then those at the addresses
     * it was given. {@link PoolOptions.Builder#onServersChanged} tells of changes.
     */
    public List<PoolServer> servers() {
        return connections.servers();
    }

    /**
     * Which writes a read has to see to see all this pool made, as far as any answer told, when its servers belong to a
     * server group: give it to {@link RequestOptions.Builder#after(String)} of a pool in another process.
     */
    public Optional<String> position() {
        return Optional.ofNullable(connections.position()).map(Object::toString);
    }

    /**
     * Asks the server that takes writes what became of a transaction, as after a
     * {@link TransactionOutcomeUnknownException}, whose {@link TransactionOutcomeUnknownException#transactionId()} names it.
     *
     * @param transaction the transaction's id
     * @param age how long ago the transaction began, never less than it was: given too little, a server that forgot the
     *     transaction may answer that it did not commit; {@code null} when it is not known, and then a transaction no server
     *     has a trace of is {@link PoolTransactionOutcome.State#UNKNOWN}
     * @throws ServerException when the server refuses the question, as one that belongs to no server group does
     * @throws TransactionOutcomeUnknownException with this transaction's id, when no server answered the question within the
     *     {@link PoolOptions.Builder#settleTimeout settling time}
     * @throws NoServerException when no server took writes in time
     */
    public PoolTransactionOutcome transactionOutcome(UUID transaction, @Nullable Duration age) {
        if (age != null && age.isNegative()) {
            throw new IllegalArgumentException("The age of a transaction is not negative.");
        }
        return PoolCall.outcome(this, Objects.requireNonNull(transaction, "transaction"), age);
    }

    /** The options. */
    PoolOptions options() {
        return options;
    }

    /** The database every connection holds. */
    String database() {
        return url.boundDatabase();
    }

    ServerConnections connections() {
        return connections;
    }

    // Leasing

    /**
     * Leases a connection to the caller until it closes it: an idle one, checked first, a new one while the pool has
     * room, or else the first one given back, waiting in arrival order up to the acquire timeout. Of several servers it
     * leads to the one that takes writes.
     *
     * @throws PoolExhaustedException when every connection stayed leased for the acquire timeout
     * @throws ConnectionException or {@link ServerException} when opening a connection failed
     * @throws NoServerException when none of several servers took writes in time
     * @throws IllegalStateException when the pool is closed
     */
    public Connection acquire() {
        return PoolCall.writing(this, SentAgain.Work.PINNED, ServerConnections.Limits.NONE)
                .lease();
    }

    /**
     * Leases a connection as {@link #acquire()} does, to a server that fits the options' {@link RequestOptions#reads()}, or
     * else the pool's, whose statements are then declared reads with the options' staleness and position. The options'
     * timeout and cancel handle end the wait for a server.
     *
     * @throws PoolExhaustedException when every connection stayed leased for the acquire timeout
     * @throws ConnectionException or {@link ServerException} when opening a connection failed
     * @throws NoServerException when none of several servers fitted in time
     * @throws IllegalStateException when the pool is closed
     */
    public Connection acquireRead(RequestOptions requestOptions) {
        return PoolCall.reading(this, requestOptions, true).lease();
    }

    // Statements on a lease of their own

    /**
     * Leases a connection for a call that runs the operation given. When none is leased, as when the pool is exhausted,
     * a connection fails to open or the waiting thread is interrupted, the operation is reported to telemetry as one
     * that failed, as a connection reports a statement it refuses, and the failure is thrown.
     */
    private Lease leaseFor(PoolCall call, Supplier<Instrumentation.OperationInfo> operation) {
        try {
            return call.lease();
        } catch (RuntimeException failure) {
            reportUnleased(operation, failure);
            throw failure;
        }
    }

    /** Decides what follows an attempt that failed, and counts the call when it ends in an unknown outcome. */
    private void counted(Runnable decision) {
        try {
            decision.run();
        } catch (TransactionOutcomeUnknownException unknown) {
            noteOutcome(unknown);
            throw unknown;
        }
    }

    private void noteOutcome(@Nullable RuntimeException failure) {
        if (failure instanceof TransactionOutcomeUnknownException) {
            connections.outcomeUnknown();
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

    /**
     * Runs a statement on a leased connection and streams its rows; the lease goes back when the rows end or close. Of
     * several servers it goes where the options' {@link RequestOptions#reads()} say, or else the pool's, and is sent again
     * after a failure that left nothing behind, as long as no row was read.
     */
    public Rows query(Statement statement, RequestOptions requestOptions) {
        PoolCall call = PoolCall.reading(this, requestOptions, true);
        while (true) {
            Lease lease = leaseFor(call, () -> WireConnection.statementOperation(url, statement.text()));
            WireConnection.Delivery delivery = call.delivery();
            RuntimeException failed;
            try {
                Rows rows = lease.query(statement, call.remaining(requestOptions), delivery);
                if (call.following()) {
                    rows.first();
                }
                return rows.onEnd(failure -> {
                    noteOutcome(failure);
                    lease.close();
                });
            } catch (RuntimeException failure) {
                failed = failure;
            }
            PoolCall.noteEnd(lease.member());
            lease.close();
            counted(() -> call.failed(failed, lease.member(), delivery));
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

    /**
     * Runs a statement on a connection leased for the call and returns its whole answer. Of several servers it goes to the
     * one that takes writes, unless its options' {@link RequestOptions#reads()} say otherwise, and is sent again only after
     * a failure that left nothing behind.
     */
    public Outcome execute(Statement statement, RequestOptions requestOptions) {
        PoolCall call = PoolCall.reading(this, requestOptions, false);
        while (true) {
            Lease lease = leaseFor(call, () -> WireConnection.statementOperation(url, statement.text()));
            WireConnection.Delivery delivery = call.delivery();
            RuntimeException failed;
            try (lease) {
                return lease.execute(statement, call.remaining(requestOptions), delivery);
            } catch (RuntimeException failure) {
                failed = failure;
            }
            counted(() -> call.failed(failed, lease.member(), delivery));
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
     * reports its {@code BEGIN} as an operation that failed, as a statement of the pool's does. Of several servers each
     * attempt runs on the one that takes writes then, and a {@code COMMIT} whose answer was lost is asked about, so the
     * work's value is returned when it committed and the work runs again when it did not. The retry policy's attempts and
     * waits then hold for errors of the classes {@code Conflict} and {@code ResourcePressure}. After any other end, as when
     * the server went away or no longer takes writes, the work runs again for as long as a call may wait for a server
     * ({@link PoolOptions.Builder#selectTimeout}). A policy of one attempt never runs the work twice.
     */
    public <T extends @Nullable Object> T runTransaction(
            TransactionOptions transactionOptions, TransactionWork<T> work) {
        PoolCall call = PoolCall.writing(this, SentAgain.Work.TRANSACTION, ServerConnections.Limits.NONE);
        Transactions.Source leases = new Transactions.Source() {
            @Override
            public Transactions.Held acquire() {
                return leaseFor(call, () -> WireConnection.statementOperation(url, transactionOptions.beginText()));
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
        try {
            return Transactions.run(leases, transactionOptions, work, call);
        } catch (TransactionOutcomeUnknownException unknown) {
            noteOutcome(unknown);
            throw unknown;
        }
    }

    /** Runs work in a transaction with the default retry policy. */
    public <T extends @Nullable Object> T runTransaction(TransactionWork<T> work) {
        return runTransaction(TransactionOptions.defaults(), work);
    }

    /**
     * Runs statements as one atomic batch on a connection leased for the call. An empty batch sends nothing, so it
     * leases no connection: it returns the empty list, reported as a batch of size 0, also on a pool the application
     * closed or one whose every connection is leased. Of several servers it goes to the one that takes writes, and is sent
     * again when it failed before its {@code COMMIT} was written and trying again helps. That holds when each
     * of its statements begins with {@code FROM}, {@code WITH}, {@code INSERT}, {@code UPDATE}, {@code REPLACE},
     * {@code DELETE}, {@code SEAL} or {@code UNSEAL}. Any other, such as a {@code COMMIT} or a {@code GRANT}, may commit by
     * itself, and the batch is then sent again only when nothing of it was written.
     */
    public List<Outcome> batch(List<Statement> statements, BatchOptions batchOptions) {
        // Another attempt sends what the first one did, whatever the caller does with its list.
        List<Statement> kept = List.copyOf(statements);
        if (kept.isEmpty()) {
            reportUnleased(() -> WireConnection.batchOperation(url, kept), null);
            return List.of();
        }
        PoolCall call = PoolCall.writing(
                this,
                SentAgain.Work.STATEMENT,
                ServerConnections.Limits.of(
                        batchOptions.timeout().orElse(null),
                        batchOptions.cancelHandle().orElse(null)));
        while (true) {
            Lease lease = leaseFor(call, () -> WireConnection.batchOperation(url, kept));
            RuntimeException failed;
            try (lease) {
                return lease.batch(kept, call.remaining(batchOptions));
            } catch (RuntimeException failure) {
                failed = failure;
            }
            counted(() -> call.batchFailed(failed, lease.member(), kept));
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
        ServerConnections.Limits limits = ServerConnections.Limits.of(
                requestOptions.timeout().orElse(null),
                requestOptions.cancelHandle().orElse(null));
        Lease lease = leaseFor(PoolCall.writing(this, SentAgain.Work.PINNED, limits), operation);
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
     * Closes the pool: refuses the waiting and later acquires, closes the idle connections and those that watch a server,
     * waits for every lease to be given back, closing its connection, and once the timeout passed closes the connections
     * still leased. No connection, timer or thread of the pool is left behind.
     */
    public void close(Duration timeout) {
        connections.close(timeout);
        evictions.cancel(false);
        evictor.shutdownNow();
    }

    @Override
    public String toString() {
        return "ConnectionPool[" + server + ", " + statistics() + "]";
    }

    /** Runs a task on the pool's scheduler, for tests of eviction. */
    void evictNow() {
        try {
            evictor.submit(connections::evict).get();
        } catch (InterruptedException interruption) {
            Thread.currentThread().interrupt();
        } catch (RejectedExecutionException | java.util.concurrent.ExecutionException ignored) {
            // A closed pool evicts nothing.
        }
    }
}
