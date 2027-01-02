// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import java.util.Map;
import java.util.Optional;
import java.util.UUID;

/**
 * An open transaction and the statements of it, on the connection that began it: {@link Connection#begin()} returns one
 * to commit by hand, and {@link Connection#runTransaction(TransactionWork)} hands one to its work.
 *
 * <p>The handle records the first of its statements that failed, caught by the application or not. A transaction one of
 * whose statements failed is never committed: {@link #commit()} rolls it back and throws that failure, because the
 * requests page sends {@code COMMIT} only after a successful answer to every statement, and a client cannot tell a
 * failed read from a failed write. {@link #close()} rolls back a transaction that is still open, which makes a
 * try-with-resources block commit only what it commits explicitly.
 */
public interface Transaction extends AutoCloseable {
    /** The transaction's identity, which {@code JOIN TRANSACTION} names. */
    UUID id();

    /**
     * Runs a statement of the transaction and streams its rows; the rows must be closed, and stay readable once the
     * transaction ended.
     */
    Rows query(Statement statement, RequestOptions options);

    /** Runs a statement of the transaction and streams its rows. */
    default Rows query(Statement statement) {
        return query(statement, RequestOptions.none());
    }

    /** Runs MQL text of the transaction and streams its rows. */
    default Rows query(String mql) {
        return query(Statement.of(mql), RequestOptions.none());
    }

    /** Runs MQL text with its parameters in the transaction and streams its rows. */
    default Rows query(String mql, Map<String, ?> parameters) {
        return query(Statement.of(mql, parameters), RequestOptions.none());
    }

    /** Runs a statement of the transaction and returns its whole answer. */
    Outcome execute(Statement statement, RequestOptions options);

    /** Runs a statement of the transaction and returns its whole answer. */
    default Outcome execute(Statement statement) {
        return execute(statement, RequestOptions.none());
    }

    /** Runs MQL text of the transaction and returns its whole answer. */
    default Outcome execute(String mql) {
        return execute(Statement.of(mql), RequestOptions.none());
    }

    /** Runs MQL text with its parameters in the transaction and returns its whole answer. */
    default Outcome execute(String mql, Map<String, ?> parameters) {
        return execute(Statement.of(mql, parameters), RequestOptions.none());
    }

    /** The first statement of the transaction that failed, caught by the application or not. */
    Optional<MnemicException> failure();

    /** Whether the transaction is open: begun, and neither committed nor rolled back. */
    boolean isOpen();

    /**
     * Commits: waits for the answer of every statement started, then sends {@code COMMIT} when all of them succeeded,
     * and otherwise rolls back and throws the first failure. When statements of the transaction ended it and began another,
     * the {@code COMMIT} is that one's, and an outcome that is unknown names it.
     *
     * @throws ServerException when the server refused the {@code COMMIT}, which then committed nothing
     * @throws ConnectionException when the connection failed; with {@link RequestOutcome#UNKNOWN} the {@code COMMIT} was
     *     written and may have committed
     */
    void commit();

    /** Rolls back; rolling back a transaction that ended does nothing. */
    void rollback();

    /** Rolls back when the transaction is still open. */
    @Override
    void close();
}
