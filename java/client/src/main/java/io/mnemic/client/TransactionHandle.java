// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import java.util.ArrayList;
import java.util.Collections;
import java.util.IdentityHashMap;
import java.util.List;
import java.util.Optional;
import java.util.Set;
import java.util.UUID;
import java.util.concurrent.locks.ReentrantLock;
import org.jspecify.annotations.Nullable;

/**
 * An open transaction on one connection: it runs its statements there, records the first that failed in sending order,
 * caught or not, and commits only when none did, as the requests page sends {@code COMMIT} only after a successful
 * answer to every statement. A statement fails the transaction when it reached the session: an error the server
 * answered, or the end of the session under it, before its answer or while its rows arrived. One the connection refused
 * unwritten because the session had already ended only reports that end, and one the client refused for what it holds
 * aborts nothing. A handle a transaction function owns is committed and rolled back by the function alone. A
 * transaction begun on a lease ends when the lease is given back, whose pool's reset rolls it back: it refuses its
 * statements and its {@code COMMIT} then, and sends no {@code ROLLBACK}, since the connection may already be the next
 * holder's.
 */
final class TransactionHandle implements Transaction {
    private static final Statement COMMIT = Statement.of("COMMIT");
    private static final Statement ROLLBACK = Statement.of("ROLLBACK");

    private record Started(int index, String text, Rows rows, WireConnection.Delivery delivery) {}

    private final WireConnection connection;
    private final UUID id;
    private final boolean managed;
    /** The lease the transaction was begun on, whose release ends it; none on a connection. */
    private final @Nullable Lease lease;

    private final ReentrantLock lock = new ReentrantLock();
    private final List<Started> started = new ArrayList<>();
    private final Set<Throwable> endReports = Collections.newSetFromMap(new IdentityHashMap<>());
    private int sequence;
    private int firstIndex = Integer.MAX_VALUE;
    private @Nullable MnemicException first;
    private boolean stopped;
    /** The first statement that succeeded and left the session without the transaction. */
    private int endedIndex = Integer.MAX_VALUE;

    private boolean open = true;
    private @Nullable MnemicException rollbackFailure;
    private boolean recoveryRequired;

    private TransactionHandle(WireConnection connection, UUID id, boolean managed, @Nullable Lease lease) {
        this.connection = connection;
        this.id = id;
        this.managed = managed;
        this.lease = lease;
    }

    /** Sends the {@code BEGIN TRANSACTION} statement and returns the handle of the transaction it began. */
    static TransactionHandle begin(WireConnection connection, String beginText, boolean managed) {
        return begin(connection, beginText, managed, null, new WireConnection.Delivery());
    }

    /**
     * Sends the {@code BEGIN TRANSACTION} statement on the connection of a lease, or of none, and returns the handle of
     * the transaction it began; on a lease given back, it is refused before it is sent.
     *
     * @param delivery records what became of the request
     */
    static TransactionHandle begin(
            WireConnection connection,
            String beginText,
            boolean managed,
            @Nullable Lease lease,
            WireConnection.Delivery delivery) {
        if (lease != null && lease.released()) {
            throw connection.refused(beginText, Lease.givenBack());
        }
        Outcome begun = connection.execute(Statement.of(beginText), RequestOptions.none(), delivery, lease);
        UUID id = begun.transactionId()
                .orElseThrow(() -> new IllegalStateException("The server began a transaction naming no identity."));
        return new TransactionHandle(connection, id, managed, lease);
    }

    /**
     * Whether the lease the transaction was begun on was given back: the pool's reset rolled the transaction back, and
     * its connection may already be the next holder's.
     */
    private boolean givenBack() {
        return lease != null && lease.released();
    }

    @Override
    public UUID id() {
        return id;
    }

    /**
     * The sending order of a statement of the transaction; a statement of one that ended is refused, an operation of
     * its own that failed for telemetry, as a statement on a finished handle.
     */
    private int nextIndex(Statement statement) {
        if (givenBack()) {
            throw connection.refused(statement.text(), Lease.givenBack());
        }
        lock.lock();
        try {
            if (open) {
                return sequence++;
            }
        } finally {
            lock.unlock();
        }
        throw connection.refused(
                statement.text(),
                new IllegalStateException("The transaction has ended; its handle runs no statement."));
    }

    /**
     * Whether a failure says the database refuses ordinary statements until it is reopened, which stops every retry of
     * the transaction's work: {@code ROLLBACK_CLEANUP_FAILED}.
     */
    static boolean requiresRecovery(Throwable failure) {
        return failure instanceof ServerException server && server.code().equals("ROLLBACK_CLEANUP_FAILED");
    }

    /**
     * Whether a statement's failure reached the session, and so decides the transaction: an error the server answered,
     * a cancellation it answered, or a connection that ended. A cancellation the client settled itself, such as a
     * request withdrawn before it was written, never reached the session and aborted nothing.
     */
    static boolean reachedTheSession(MnemicException failure) {
        return !(failure instanceof CancelledException cancelled)
                || cancelled.serverError().isPresent();
    }

    private void record(int index, String text, MnemicException failure, WireConnection.@Nullable Delivery delivery) {
        if (delivery != null && delivery.refusedOnEnd()) {
            lock.lock();
            try {
                endReports.add(failure);
            } finally {
                lock.unlock();
            }
            return;
        }
        if (!reachedTheSession(failure)) {
            return;
        }
        lock.lock();
        try {
            if (requiresRecovery(failure)) {
                recoveryRequired = true;
            }
            if (index < firstIndex) {
                firstIndex = index;
                first = failure;
                stopped = (delivery != null && delivery.cancelled())
                        || ("COMMIT".equalsIgnoreCase(MqlLexer.leadingKeyword(text))
                                && Transactions.mayHaveCommitted(failure));
            }
        } finally {
            lock.unlock();
        }
    }

    /**
     * Whether a failure is the very one the connection refused a statement of the transaction with, unwritten, because
     * the session had already ended: the client's report of that end, which decides as the end does when the work
     * throws it, though no statement failed under the end.
     */
    boolean reportsEnd(Throwable failure) {
        lock.lock();
        try {
            return endReports.contains(failure);
        } finally {
            lock.unlock();
        }
    }

    @Override
    public Rows query(Statement statement, RequestOptions options) {
        int index = nextIndex(statement);
        WireConnection.Delivery delivery = new WireConnection.Delivery();
        try {
            Rows rows = connection.query(statement, options, delivery, lease);
            lock.lock();
            try {
                started.add(new Started(index, statement.text(), rows, delivery));
            } finally {
                lock.unlock();
            }
            return rows;
        } catch (MnemicException failure) {
            record(index, statement.text(), failure, delivery);
            throw failure;
        }
    }

    @Override
    public Outcome execute(Statement statement, RequestOptions options) {
        int index = nextIndex(statement);
        WireConnection.Delivery delivery = new WireConnection.Delivery();
        try {
            Outcome outcome = connection.execute(statement, options, delivery, lease);
            succeeded(index, delivery);
            return outcome;
        } catch (MnemicException failure) {
            record(index, statement.text(), failure, delivery);
            throw failure;
        }
    }

    /** Notes a statement that succeeded: whether it left the session without the transaction. */
    private void succeeded(int index, WireConnection.Delivery delivery) {
        if (!delivery.leftNoTransaction()) {
            return;
        }
        lock.lock();
        try {
            endedIndex = Math.min(endedIndex, index);
        } finally {
            lock.unlock();
        }
    }

    /**
     * Whether the work ended the transaction itself, by a {@code COMMIT} or a {@code ROLLBACK} it sent as a statement before
     * any statement failed: what it did is done, so the client commits nothing and runs nothing again. A failed statement
     * makes the transaction abort-only, so what ends it after that rolled it back, and the failure decides.
     */
    boolean endedByWork() {
        lock.lock();
        try {
            return endedIndex < firstIndex;
        } finally {
            lock.unlock();
        }
    }

    /**
     * Whether nothing follows the first failure of a statement the client sent: the statement's caller had cancelled it,
     * whatever answered it, or nothing at all, or it is a {@code COMMIT} of the work's own, written and never answered,
     * which may have committed (conventions.md, "Retrying transactions").
     */
    boolean stopped() {
        lock.lock();
        try {
            return stopped;
        } finally {
            lock.unlock();
        }
    }

    @Override
    public Optional<MnemicException> failure() {
        lock.lock();
        try {
            return Optional.ofNullable(first);
        } finally {
            lock.unlock();
        }
    }

    /** Whether the transaction is open: begun, neither committed nor rolled back, and its lease not given back. */
    @Override
    public boolean isOpen() {
        lock.lock();
        try {
            return open && !givenBack();
        } finally {
            lock.unlock();
        }
    }

    /**
     * Waits for every answer of the rows started to end, keeping them readable, and records their failures; the first
     * failure of the transaction's statements, in sending order.
     */
    @Nullable
    MnemicException settle() {
        List<Started> each;
        lock.lock();
        try {
            each = new ArrayList<>(started);
        } finally {
            lock.unlock();
        }
        for (Started statement : each) {
            MnemicException failure = statement.rows().settle();
            if (failure != null) {
                // The rows' request was written, as its schema arrived: their failure is the statement's.
                record(statement.index(), statement.text(), failure, statement.delivery());
            } else {
                succeeded(statement.index(), statement.delivery());
            }
        }
        lock.lock();
        try {
            return first;
        } finally {
            lock.unlock();
        }
    }

    @Override
    public void commit() {
        if (managed) {
            throw new IllegalStateException("A transaction function commits its transaction once its work returned.");
        }
        commitNow(null);
    }

    /**
     * Commits when every statement succeeded; otherwise rolls back and throws the first failure, sending no
     * {@code COMMIT}.
     *
     * @param delivery records what became of the {@code COMMIT} of a transaction function, which commits only the transaction
     *     it began; {@code null} for a transaction begun by hand, whose statements may have ended it and begun another, so
     *     that its {@code COMMIT} is named by the one the session holds then
     */
    void commitNow(WireConnection.@Nullable Delivery delivery) {
        boolean ended;
        lock.lock();
        try {
            ended = !open;
        } finally {
            lock.unlock();
        }
        if (ended) {
            throw connection.refused(COMMIT.text(), new IllegalStateException("The transaction has ended."));
        }
        if (givenBack()) {
            // The pool's reset rolled the transaction back with the session.
            lock.lock();
            try {
                open = false;
            } finally {
                lock.unlock();
            }
            throw connection.refused(COMMIT.text(), Lease.givenBack());
        }
        MnemicException failure = settle();
        if (failure != null) {
            MnemicException failed = rollbackNow();
            if (failed != null) {
                failure.addSuppressed(failed);
            }
            throw failure;
        }
        lock.lock();
        try {
            open = false;
        } finally {
            lock.unlock();
        }
        WireConnection.Delivery sent =
                delivery != null ? delivery : new WireConnection.Delivery(connection.heldTransaction());
        try {
            connection.execute(COMMIT, RequestOptions.none(), sent, lease);
        } catch (MnemicException answered) {
            MnemicException refused = sent.commits == null
                    ? answered
                    : TransactionOutcomeUnknownException.ofCommit(answered, sent.commits);
            if (requiresRecovery(refused)) {
                markRecoveryRequired();
            }
            // A COMMIT that never ran (cancelled before it ran, refused over the budget) leaves the transaction held.
            // Behind one that ended it, another caller of the connection may have begun a transaction, which stays.
            UUID held = connection.heldTransaction();
            if (!givenBack() && connection.isOpen() && held != null && held.equals(sent.commits)) {
                MnemicException failed = rollbackStatement();
                if (failed != null) {
                    refused.addSuppressed(failed);
                }
            }
            throw refused;
        }
    }

    @Override
    public void rollback() {
        if (managed) {
            throw new IllegalStateException("A transaction function rolls its transaction back when its work fails.");
        }
        MnemicException failed = rollbackNow();
        if (failed != null) {
            throw failed;
        }
    }

    /**
     * Rolls back when still open, sending {@code ROLLBACK} only while the session holds the transaction, as the answer
     * read last reports it: a refused {@code COMMIT} ended it, and a session that ended rolled it back. The failure of
     * a {@code ROLLBACK} that was written and then failed, whose connection is then closed; a transaction that ended
     * returns the failure of the rollback that ended it, if any. A transaction whose lease was given back sends nothing:
     * the pool's reset rolled it back.
     */
    @Nullable
    MnemicException rollbackNow() {
        lock.lock();
        try {
            if (!open) {
                return rollbackFailure;
            }
            open = false;
        } finally {
            lock.unlock();
        }
        if (givenBack()) {
            return null;
        }
        // The ROLLBACK is answered behind the rows started; reading them to their end keeps it from waiting on them.
        return WireConnection.withInterruptSetAside(() -> {
            settle();
            if (connection.isOpen() && connection.sessionState().holdsTransaction()) {
                return rollbackStatement();
            }
            return null;
        });
    }

    /**
     * Whether a statement, the {@code COMMIT} or the {@code ROLLBACK} of the transaction failed with
     * {@code ROLLBACK_CLEANUP_FAILED}.
     */
    boolean recoveryRequired() {
        lock.lock();
        try {
            return recoveryRequired;
        } finally {
            lock.unlock();
        }
    }

    private void markRecoveryRequired() {
        lock.lock();
        try {
            recoveryRequired = true;
        } finally {
            lock.unlock();
        }
    }

    /**
     * Sends {@code ROLLBACK}; the failure of one that was written and then failed in any way, answered with an error or
     * cut off by the end of the session, after which nothing can trust the session and its connection is closed, whose
     * end rolls the transaction back. One the connection refused unwritten because the session had already ended is no
     * failed rollback: the session's end rolled the transaction back.
     */
    private @Nullable MnemicException rollbackStatement() {
        WireConnection.Delivery delivery = new WireConnection.Delivery();
        try {
            WireConnection.withInterruptSetAside(
                    () -> connection.execute(ROLLBACK, RequestOptions.none(), delivery, lease));
            return null;
        } catch (Lease.GivenBack refused) {
            // The lease was given back while the ROLLBACK was on its way: the pool's reset rolled the transaction back,
            // and the connection may already be the next holder's, which nothing of this transaction touches.
            return null;
        } catch (MnemicException failed) {
            if (delivery.refusedOnEnd()) {
                return null;
            }
            lock.lock();
            try {
                rollbackFailure = failed;
                if (requiresRecovery(failed)) {
                    recoveryRequired = true;
                }
            } finally {
                lock.unlock();
            }
            // A rollback that fails leaves a session nothing can trust; its connection's end rolls it back.
            connection.close();
            return failed;
        }
    }

    @Override
    public void close() {
        if (!managed) {
            MnemicException failed = rollbackNow();
            if (failed != null) {
                throw failed;
            }
        }
    }

    @Override
    public String toString() {
        return "Transaction[" + id + (isOpen() ? "" : ", ended") + "]";
    }
}
