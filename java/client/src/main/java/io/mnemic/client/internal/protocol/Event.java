// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client.internal.protocol;

import io.mnemic.client.ErrorClass;
import io.mnemic.client.MnemicException;
import io.mnemic.client.MqlType;
import io.mnemic.client.SessionState;
import io.mnemic.client.SubscriptionKind;
import io.mnemic.client.schema.ResultSchema;
import java.util.Map;
import java.util.UUID;
import org.jspecify.annotations.Nullable;

/**
 * What the core turns the server's bytes into. An {@link Answer} carries the identifier of the request it answers; the
 * pushes are the frames the server sent on its own; {@link RouteClosed} says the core stopped routing a subscription
 * without a SubscriptionEnded, and {@link ConnectionClosed} that the connection is over and its transport closes the
 * socket.
 */
public sealed interface Event {
    /** An event that answers one request. */
    sealed interface Answer extends Event {
        /** The request answered. */
        long requestId();
    }

    /** A request's last event: after it, no event of the request follows. */
    sealed interface Terminal extends Answer {}

    /** A frame the server sent without a request. */
    sealed interface Push extends Event {}

    /** The Connect-Ok that answers a Connect. */
    record ConnectOk(long requestId, int schemaLevel, int protocolVersion, String serverVersion) implements Terminal {}

    /** The Reset-Ok that answers a ResetSession. */
    record ResetOk(long requestId, int schemaLevel) implements Terminal {}

    /** The ResultSchema that opens an answer with rows. */
    record SchemaReceived(long requestId, ResultSchema schema) implements Answer {}

    /** One row of an answer, decoded by its schema. */
    record RowReceived(long requestId, DecodedRow row, int size) implements Answer {}

    /** The ResultEnd that ends an answer with rows. */
    record ResultEnd(long requestId, SessionState sessionState, boolean statementOutcome, long totalCount)
            implements Terminal {}

    /** The MqlOk that answers a statement without rows. */
    record MqlOk(
            long requestId,
            SessionState sessionState,
            int resultKind,
            long affectedCount,
            String message,
            @Nullable UUID txId,
            @Nullable String subscriptionId,
            @Nullable SubscriptionKind subscriptionKind)
            implements Terminal {
        /** An affected count, the outcome of a statement that counts the documents it changed. */
        public static final int AFFECTED_COUNT = 1;

        /** Done, with no count. */
        public static final int DONE = 2;
    }

    /** The Error that ends the answer to a request that failed or was refused. */
    record ErrorFrame(long requestId, SessionState sessionState, String message, ErrorClass errorClass, String code)
            implements Terminal {}

    /**
     * A request that will get no answer: its connection faulted, ended, was terminated or was closed.
     *
     * @param written whether the request reached the stream; one that did not never ran
     */
    record RequestFailed(long requestId, MnemicException error, boolean written) implements Terminal {}

    /** The Pong that answers the oldest Ping awaiting one. */
    @SuppressWarnings("ArrayRecordComponent") // An event of the core, read once by its transport.
    record Pong(byte[] echo) implements Push {}

    /** A committed change to a document a change or dependency subscription watches. */
    record ChangeNotification(
            String subscriptionId,
            String collection,
            MqlType keyType,
            Object key,
            String changeType,
            long timestamp,
            @Nullable String sourceCollection,
            @Nullable MqlType sourceKeyType,
            @Nullable Object sourceKey)
            implements Push {}

    /** An event a plugin emitted on a channel a plugin subscription watches. */
    @SuppressWarnings("ArrayRecordComponent") // An event of the core, read once by its transport.
    record PluginNotification(String subscriptionId, UUID pluginId, String channel, byte[] payload) implements Push {}

    /** The server ended a change subscription on its own. */
    record SubscriptionEnded(String subscriptionId, String message, ErrorClass errorClass, String code)
            implements Push {}

    /** The bound database's schema level rose. */
    record SchemaChanged(int schemaLevel) implements Push {}

    /** The server ended the session; every request awaiting its answer failed with it. */
    record SessionTerminated(String message, ErrorClass errorClass, String code) implements Push {}

    /**
     * The core stopped routing a subscription: a reset, a rebinding Connect, or the end of the connection.
     *
     * @param error why, when the connection ended on a failure; {@code null} when the application ended it
     */
    record RouteClosed(String subscriptionId, @Nullable MnemicException error) implements Event {}

    /**
     * The connection is over.
     *
     * @param error why, when it did not end cleanly
     */
    record ConnectionClosed(@Nullable MnemicException error) implements Event {}

    /**
     * A row's values in column order, and for a polymorphic collection's row its subtype's own fields.
     *
     * @param values the values, each as its column's MQL type decodes, or {@code null}
     * @param extension the subtype's extension fields read from the envelope, or {@code null}
     */
    @SuppressWarnings("ArrayRecordComponent") // An event of the core, read once by its transport.
    record DecodedRow(@Nullable Object[] values, @Nullable Map<String, @Nullable Object> extension) {}
}
