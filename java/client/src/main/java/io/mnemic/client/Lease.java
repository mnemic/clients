// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import java.io.Serial;
import java.time.Duration;
import java.util.List;
import java.util.concurrent.atomic.AtomicBoolean;
import org.jspecify.annotations.Nullable;

/**
 * A pooled connection leased to one holder until it is closed, which gives it back: reset first when its session
 * reported state, closed instead when a request on it still awaits its answer or it can serve no more. It gives out no
 * handle to its connection: everything the holder does with the connection it does through the lease, which runs its
 * statements, pings and resets it and reports its session, the database, the schema level and the server's release. A
 * lease refuses every call once given back, with an {@link IllegalStateException}, but {@link #isOpen()}, which is then
 * {@code false}, and reports each statement it refuses so to the connection's telemetry as an operation that failed.
 * Its transaction function shares its session and so runs no attempt on another connection. The transactions, transaction functions and batches it ran end with it, since its
 * connection may already be the next holder's: they send nothing more, refusing what they would send next the same
 * way, and leave their {@code ROLLBACK} to the pool's reset.
 */
final class Lease implements Connection, Transactions.Held {
    private final ConnectionPool pool;
    private final ServerConnections.Member member;
    private final WireConnection connection;

    /** The call it was leased for, whose reads its statements are where they do not say it themselves. */
    private final PoolCall call;

    private final long since = System.nanoTime();
    private final AtomicBoolean released = new AtomicBoolean();

    private Lease(ConnectionPool pool, ServerConnections.Member member, PoolCall call) {
        this.pool = pool;
        this.member = member;
        this.connection = member.connection;
        this.call = call;
    }

    /** Leases a connection the pool took for a call. */
    static Lease of(ConnectionPool pool, ServerConnections.Member member, PoolCall call) {
        Lease lease = new Lease(pool, member, call);
        member.connection.lease(lease);
        return lease;
    }

    /** The connection, as the pool keeps it. */
    ServerConnections.Member member() {
        return member;
    }

    private WireConnection live() {
        if (released.get()) {
            throw givenBack();
        }
        return connection;
    }

    /**
     * The refusal of a call on a lease given back, or on a transaction, a batch or a subscription it made: an
     * {@link IllegalStateException} to the application, of a type of its own so the client tells it from every other.
     */
    static final class GivenBack extends IllegalStateException {
        @Serial
        private static final long serialVersionUID = 1L;

        GivenBack() {
            super("The lease was given back; acquire another connection.");
        }
    }

    /** The connection, or a refusal of the statement reported as its operation when the lease was given back. */
    private WireConnection live(String text) {
        if (released.get()) {
            throw connection.refused(text, givenBack());
        }
        return connection;
    }

    /** Whether the lease was given back. */
    boolean released() {
        return released.get();
    }

    /** The refusal of a call on a lease given back, or on a transaction, a batch or a subscription it made. */
    static GivenBack givenBack() {
        return new GivenBack();
    }

    @Override
    public WireConnection connection() {
        return live();
    }

    /** The connection, given back or not. */
    WireConnection underlying() {
        return connection;
    }

    @Override
    public void release() {
        close();
    }

    @Override
    public Rows query(Statement statement, RequestOptions options) {
        return query(statement, options, delivery(options));
    }

    /** Runs a statement, recording what became of its request. */
    Rows query(Statement statement, RequestOptions options, WireConnection.Delivery delivery) {
        return live(statement.text()).query(statement, options, delivery, this);
    }

    @Override
    public Outcome execute(Statement statement, RequestOptions options) {
        return execute(statement, options, delivery(options));
    }

    /** Runs a statement, recording what became of its request. */
    Outcome execute(Statement statement, RequestOptions options, WireConnection.Delivery delivery) {
        return live(statement.text()).execute(statement, options, delivery, this);
    }

    /**
     * What a statement is sent with: the bounds of a declared read where its own options say so, or the lease was acquired
     * for reads and no transaction is open.
     */
    private WireConnection.Delivery delivery(RequestOptions options) {
        if (options.reads().isPresent() || options.transactionId().isPresent()) {
            return PoolCall.reading(pool, options, false).delivery();
        }
        return !released.get() && connection.sessionState().holdsTransaction()
                ? WireConnection.Delivery.ofStatement(null)
                : call.delivery();
    }

    @Override
    public Subscription subscribe(Statement statement, RequestOptions options) {
        return live(statement.text()).subscribe(statement, options, () -> {}, this);
    }

    /** Begins a transaction on the leased connection, which giving the lease back ends. */
    @Override
    public Transaction begin(TransactionOptions options) {
        return TransactionHandle.begin(
                live(options.beginText()), options.beginText(), false, this, new WireConnection.Delivery());
    }

    /** Runs a transaction function on the leased connection, every attempt on it, which giving the lease back ends. */
    @Override
    public <T extends @Nullable Object> T runTransaction(TransactionOptions options, TransactionWork<T> work) {
        return Transactions.run(Transactions.on(live(options.beginText()), this), options, work);
    }

    @Override
    public List<Outcome> batch(List<Statement> statements, BatchOptions options) {
        if (released.get()) {
            throw connection.refusedBatch(statements, givenBack());
        }
        return Batches.run(connection, statements, options, this);
    }

    @Override
    public Duration ping() {
        return live().ping(this);
    }

    @Override
    public void reset() {
        live().reset(this);
    }

    @Override
    public String serverVersion() {
        return live().serverVersion();
    }

    @Override
    public int schemaLevel() {
        return live().schemaLevel();
    }

    @Override
    public String database() {
        return live().database();
    }

    @Override
    public SessionState sessionState() {
        return live().sessionState();
    }

    @Override
    public boolean holdsSessionState() {
        return live().holdsSessionState();
    }

    @Override
    public boolean isOpen() {
        return !released.get() && connection.isOpen();
    }

    /**
     * Gives the connection back to its pool; closing a lease again does nothing. A statement another thread sends through
     * the lease, or through a transaction, a transaction function, a batch or a subscription it made, while the lease is
     * given back either reached the connection before the return took it, and is then this holder's, which the pool sees
     * awaiting its answer, or is refused unsent; the return waits for no statement's answer.
     */
    @Override
    public void close() {
        if (released.compareAndSet(false, true)) {
            connection.revoke(this);
            pool.connections().giveBack(member, since);
        }
    }

    @Override
    public String toString() {
        return "Lease[" + connection + (released.get() ? ", given back" : "") + "]";
    }
}
