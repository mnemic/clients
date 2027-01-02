// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import java.time.Duration;
import java.util.Objects;
import java.util.function.Supplier;
import org.jspecify.annotations.Nullable;

/**
 * Observes what the client does, for telemetry: each operation (a statement, or a batch as one operation) as it starts
 * and ends, and each pool's connections. The artifact {@code io.mnemic:mnemic-client-opentelemetry} implements it with
 * the names the conventions page lists; a connection or pool without one costs one {@code null} check per operation.
 *
 * <p>An operation starts on the thread that runs it, so an implementation may read that thread's context, such as the
 * active span, as the operation's parent. It may end on another thread: a query ends when its rows end, close or fail,
 * which the connection's reader may see first, so an implementation keeps what it needs in its {@link Operation}. An
 * implementation must not throw: what it throws reaches the application.
 */
public interface Instrumentation {
    /** An operation starts: a statement, or a batch as one operation. */
    Operation startOperation(OperationInfo operation);

    /**
     * A pool was created, or a pool with several servers opened its first connection to another of them; the instruments it
     * reports that server's connections to until it closes them.
     */
    PoolInstruments startPool(PoolInfo pool);

    /**
     * A pool was created; what observes the choice of a server for each of its calls. Only a pool that follows several
     * servers reports anything to it. By default nothing observes that.
     */
    default @Nullable ServerGroupInstruments startServerGroup() {
        return null;
    }

    /** An operation in progress. */
    interface Operation {
        /**
         * The operation ended: with its answer, or with the failure the application receives.
         *
         * @param failure the failure, or {@code null} when it succeeded
         */
        void end(@Nullable Throwable failure);
    }

    /**
     * An operation, as telemetry names it.
     *
     * @param name the statement's leading keyword as it writes it, such as {@code FROM} or {@code insert}, or
     *     {@code null} for text that begins with no keyword; for a batch of two or more statements {@code BATCH} and the
     *     keyword every one begins with, such as {@code BATCH INSERT}, or {@code BATCH} alone when their keywords differ,
     *     in case too, or one has none; {@code BATCH} for an empty batch. A batch of one statement is that statement's
     *     operation
     * @param database the database the connection is bound to, empty on a server-level connection
     * @param serverAddress the URL's host
     * @param serverPort the URL's port
     * @param text the statement's text; a batch's is the text all its statements have, or their texts joined by
     *     {@code ; }, and an empty batch's {@code null}; only an implementation the application asked to record records
     *     it
     * @param batchSize the statements of a batch of two or more, 0 for an empty batch, {@code null} for a statement
     */
    record OperationInfo(
            @Nullable String name,
            String database,
            String serverAddress,
            int serverPort,
            @Nullable String text,
            @Nullable Integer batchSize) {
        /** Checks the names are present. */
        public OperationInfo {
            Objects.requireNonNull(database, "database");
            Objects.requireNonNull(serverAddress, "serverAddress");
        }
    }

    /**
     * A pool, as telemetry names it.
     *
     * @param name the pool's name, {@code db.client.connection.pool.name}
     * @param serverAddress the host of the server its connections go to; a pool with several servers is one for each
     * @param serverPort that server's port
     * @param database the database the pool's connections are bound to, empty for server-level connections
     * @param maxSize the most connections the pool holds
     * @param counts the pool's connections and waiting acquires now, read when the instruments are observed
     */
    record PoolInfo(
            String name,
            String serverAddress,
            int serverPort,
            String database,
            int maxSize,
            Supplier<PoolStatistics> counts) {
        /** Checks the names are present. */
        public PoolInfo {
            Objects.requireNonNull(name, "name");
            Objects.requireNonNull(serverAddress, "serverAddress");
            Objects.requireNonNull(database, "database");
            Objects.requireNonNull(counts, "counts");
        }
    }

    /** The instruments of one pool. */
    interface PoolInstruments extends AutoCloseable {
        /** A connection was opened, taking this long. */
        void connectionCreated(Duration time);

        /** An acquire waited this long for a connection, and got one. */
        void acquireWaited(Duration time);

        /** A lease held its connection this long before it was given back. */
        void connectionUsed(Duration time);

        /** An acquire waited its whole timeout and got no connection. */
        void acquireTimedOut();

        /** The pool closed; its instruments observe nothing more. */
        @Override
        void close();
    }

    /**
     * What a pool that follows several servers tells of its calls. No server is named, since a group's servers come and go.
     * It is called on the threads of the calls and of the pool, several at a time.
     */
    interface ServerGroupInstruments {
        /**
         * An attempt of a call waited this long until a server fitted it, without opening the connection.
         *
         * @param read whether the call is a declared read
         * @param found whether a server fitted in time
         */
        void serverWaited(Duration time, boolean read, boolean found);

        /** A call went on at another server than its attempt before. */
        void callMoved();

        /** The pool saw another server take over the writes. */
        void writableServerChanged();

        /** A call failed without anybody knowing whether its work took effect. */
        void outcomeUnknown();
    }
}
