// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import java.time.Duration;
import java.util.List;
import java.util.Map;
import org.jspecify.annotations.Nullable;

/**
 * A connection to a Mnemic server: one session on one TCP connection, bound to a database or, for a URL without one,
 * to the server itself. {@link Mnemic#connect(String)} opens one; {@link #close()} ends it.
 *
 * <p>Every call blocks the calling thread until its answer arrives, which suits virtual threads: a waiting virtual
 * thread holds no platform thread. A connection is safe to share between threads, but the server runs its requests one
 * at a time, in the order they were sent, each through its whole answer, so a statement waits behind every statement
 * sent before it; parallel work takes several connections.
 *
 * <p>A request is cancelled by its {@linkplain RequestOptions.Builder#timeout(Duration) timeout}, by a
 * {@link CancelHandle} another thread cancels, by interrupting the thread that waits for it, or by closing its rows
 * early. Its own answer settles it: a statement that completed first, a write that committed among them, is reported
 * with its result, and one that did not fails with a {@link CancelledException}. When a cancelled request's answer does
 * not arrive within the {@linkplain ConnectionOptions#cancellationGrace() cancellation grace}, the connection closes,
 * since what the request did is then unknown.
 */
public interface Connection extends AutoCloseable {
    /**
     * Runs a statement and streams its rows, returning once the answer began; the rows must be closed.
     *
     * @throws ServerException when the server refused the statement
     * @throws CancelledException when the request was cancelled before its answer began
     * @throws ConnectionException when the connection failed
     */
    Rows query(Statement statement, RequestOptions options);

    /** Runs a statement and streams its rows; the rows must be closed. */
    default Rows query(Statement statement) {
        return query(statement, RequestOptions.none());
    }

    /** Runs MQL text with no parameters and streams its rows; the rows must be closed. */
    default Rows query(String mql) {
        return query(Statement.of(mql), RequestOptions.none());
    }

    /** Runs MQL text with its {@code @name} parameters and streams its rows; the rows must be closed. */
    default Rows query(String mql, Map<String, ?> parameters) {
        return query(Statement.of(mql, parameters), RequestOptions.none());
    }

    /**
     * Runs a statement and returns its whole answer: its kind, its affected count, the transaction or subscription it
     * names, and all its rows.
     *
     * @throws ServerException when the server refused the statement
     * @throws CancelledException when the request was cancelled and did not complete
     * @throws ConnectionException when the connection failed
     */
    Outcome execute(Statement statement, RequestOptions options);

    /** Runs a statement and returns its whole answer. */
    default Outcome execute(Statement statement) {
        return execute(statement, RequestOptions.none());
    }

    /** Runs MQL text with no parameters and returns its whole answer. */
    default Outcome execute(String mql) {
        return execute(Statement.of(mql), RequestOptions.none());
    }

    /** Runs MQL text with its {@code @name} parameters and returns its whole answer. */
    default Outcome execute(String mql, Map<String, ?> parameters) {
        return execute(Statement.of(mql, parameters), RequestOptions.none());
    }

    /**
     * Runs a {@code SUBSCRIBE} statement and returns its subscription, whose pushes the connection routes from the
     * frame right after the answer; other text is refused before it is sent.
     *
     * @throws IllegalArgumentException for a statement that is no {@code SUBSCRIBE}
     * @throws ServerException when the server refused the statement
     */
    Subscription subscribe(Statement statement, RequestOptions options);

    /** Runs a {@code SUBSCRIBE} statement and returns its subscription. */
    default Subscription subscribe(Statement statement) {
        return subscribe(statement, RequestOptions.none());
    }

    /** Runs {@code SUBSCRIBE} text and returns its subscription. */
    default Subscription subscribe(String mql) {
        return subscribe(Statement.of(mql), RequestOptions.none());
    }

    /** Runs {@code SUBSCRIBE} text with its parameters and returns its subscription. */
    default Subscription subscribe(String mql, Map<String, ?> parameters) {
        return subscribe(Statement.of(mql, parameters), RequestOptions.none());
    }

    /**
     * Begins a transaction and returns its handle, to commit by hand; best in a try-with-resources block, which rolls
     * back what was not committed.
     *
     * @throws ServerException when the server refused {@code BEGIN TRANSACTION}
     */
    Transaction begin(TransactionOptions options);

    /** Begins a transaction of the server's default isolation. */
    default Transaction begin() {
        return begin(TransactionOptions.defaults());
    }

    /**
     * Runs work in a transaction and commits it, running it all again on the same session after an error of a class its
     * retry policy retries: the first failure of a statement of the work, an error the server answered or the end of
     * the session under it, caught by the work or not, decides, and otherwise what the work threw or the
     * {@code COMMIT}'s failure, and a transaction one of whose statements failed is rolled back rather than committed.
     * A statement refused because the session had already ended decides only when the work throws that refusal. A
     * {@code COMMIT} whose outcome is unknown, and a {@code ROLLBACK} the server refused, are never retried. On a
     * connection every attempt shares its session, so a connection that ended fails the function where a pool's
     * function runs the work again on a new connection: after the end of the session before {@code COMMIT} was
     * written, and after a retryable error the connection ended behind.
     *
     * @return what the work returned in the attempt that committed
     * @throws MnemicException the failure of the last attempt, or a {@link RuntimeException} the work threw
     */
    <T extends @Nullable Object> T runTransaction(TransactionOptions options, TransactionWork<T> work);

    /** Runs work in a transaction with the default retry policy. */
    default <T extends @Nullable Object> T runTransaction(TransactionWork<T> work) {
        return runTransaction(TransactionOptions.defaults(), work);
    }

    /**
     * Runs statements as one atomic batch, in about three round trips: {@code BEGIN TRANSACTION} and its answer, every
     * statement sent behind it as the pending-request window has room, the answers read in order, and {@code COMMIT}
     * once all succeeded. At the first failure, or when the options stop it, the statements not written yet are
     * withdrawn, those written and unanswered cancelled and their answers read, and the transaction rolled back.
     *
     * <p>The statements may end that transaction and begin another. One that does, by its first word {@code COMMIT},
     * {@code ROLLBACK}, {@code BEGIN}, {@code JOIN} or {@code ABORT}, is written once every statement before it succeeded,
     * and nothing behind it before it did. While the session holds no transaction it began, the statements go one at a time,
     * and each commits by itself. When the last of those words ended what the session held, nothing is left to commit, and
     * the client sends no {@code COMMIT} of its own.
     *
     * @return each statement's answer, in order
     * @throws BatchException naming the statement that failed, with the answers before it; nothing committed
     *     but what a statement of it commits by itself, such as a {@code COMMIT} or a {@code GRANT}. Once such a
     *     {@code COMMIT}, or a statement outside a transaction, succeeded, it is thrown whatever stopped the batch, and holds
     *     the cancellation or the timeout too, an interrupt's included. A statement outside a transaction that was never
     *     answered may be saved, so then it is thrown with the connection's failure instead
     * @throws CancelledException when the options or an interrupt stopped the batch, its {@code COMMIT} included, and none of
     *     its statements is known to have saved anything
     * @throws ConnectionException when the {@code COMMIT} was written and never answered, so the batch may have committed;
     *     a {@link TransactionOutcomeUnknownException} on a connection that reports unknown commit outcomes. Also when a
     *     {@code COMMIT} among the statements was, on every connection
     */
    List<Outcome> batch(List<Statement> statements, BatchOptions options);

    /** Runs statements as one atomic batch. */
    default List<Outcome> batch(List<Statement> statements) {
        return batch(statements, BatchOptions.none());
    }

    /**
     * Sends a Ping and waits for its Pong, proving the connection alive.
     *
     * @return the round trip
     * @throws ConnectionException when the connection failed before the Pong arrived
     */
    Duration ping();

    /**
     * Returns the session to the state a successful Connect leaves, without authenticating again: its transaction or
     * migration rolled back, its subscriptions ended and its settings cleared, its user and database kept. A reset the
     * server refuses closes the connection.
     *
     * @throws ServerException when the server refused the reset
     * @throws ConnectionException when the connection failed
     */
    void reset();

    /** The server's release, from its answer to the Connect; for diagnostics, never for choosing behaviour. */
    String serverVersion();

    /** The bound database's schema level, raised by every migration the server reports; 0 on a server-level connection. */
    int schemaLevel();

    /** The bound database's name, empty on a server-level connection. */
    String database();

    /** What the session holds, as the last answer reported. */
    SessionState sessionState();

    /**
     * Whether an answer since the session's Connect or last reset reported a session state, which a pool resets before
     * the connection serves another lease.
     */
    boolean holdsSessionState();

    /** Whether the connection can still send requests. */
    boolean isOpen();

    /**
     * Closes the connection. Every request still awaiting its answer fails, with an unknown outcome when it was sent; the
     * server rolls back the session's open transaction or migration.
     */
    @Override
    void close();
}
