// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import io.mnemic.client.internal.protocol.Event;
import io.mnemic.client.schema.ResultSchema;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.Objects;
import java.util.Optional;
import java.util.OptionalLong;
import java.util.UUID;
import org.jspecify.annotations.Nullable;

/**
 * The whole answer to a statement: its kind, the exact affected count, the transaction or subscription it names, any
 * rows, and what the session holds once it settled.
 */
public final class Outcome {
    /** What a statement answered with. */
    public enum Kind {
        /** An affected count, the outcome of a statement that counts the documents it changed, zero included. */
        AFFECTED,
        /** Done, with no count. */
        DONE,
        /** Rows: a query's, or those of a statement whose outcome is rows, such as a write's {@code RETURNING}. */
        ROWS
    }

    private final Kind kind;
    private final long affectedCount;
    private final String message;
    private final @Nullable UUID transactionId;
    private final @Nullable String subscriptionId;
    private final @Nullable SubscriptionKind subscriptionKind;
    private final @Nullable ResultSchema schema;
    private final List<Row> rows;
    private final long totalCount;
    private final boolean statementOutcome;
    private final SessionState sessionState;
    private final @Nullable String position;

    private Outcome(
            Kind kind,
            long affectedCount,
            String message,
            @Nullable UUID transactionId,
            @Nullable String subscriptionId,
            @Nullable SubscriptionKind subscriptionKind,
            @Nullable ResultSchema schema,
            List<Row> rows,
            long totalCount,
            boolean statementOutcome,
            SessionState sessionState,
            @Nullable String position) {
        this.kind = kind;
        this.affectedCount = affectedCount;
        this.message = message;
        this.transactionId = transactionId;
        this.subscriptionId = subscriptionId;
        this.subscriptionKind = subscriptionKind;
        this.schema = schema;
        this.rows = rows;
        this.totalCount = totalCount;
        this.statementOutcome = statementOutcome;
        this.sessionState = sessionState;
        this.position = position;
    }

    static Outcome of(Event.MqlOk ok, @Nullable String position) {
        return new Outcome(
                ok.resultKind() == Event.MqlOk.AFFECTED_COUNT ? Kind.AFFECTED : Kind.DONE,
                ok.affectedCount(),
                ok.message(),
                ok.txId(),
                ok.subscriptionId(),
                ok.subscriptionKind(),
                null,
                List.of(),
                -1,
                false,
                ok.sessionState(),
                position);
    }

    static Outcome of(ResultSchema schema, List<Row> rows, Event.ResultEnd end, @Nullable String position) {
        return new Outcome(
                Kind.ROWS,
                0,
                "",
                null,
                null,
                null,
                schema,
                List.copyOf(rows),
                end.totalCount(),
                end.statementOutcome(),
                end.sessionState(),
                position);
    }

    /** What the statement answered with. */
    public Kind kind() {
        return kind;
    }

    /** The documents the statement changed, for {@link Kind#AFFECTED}; 0 for every other kind. */
    public long affectedCount() {
        return affectedCount;
    }

    /** The server's message, for people; never parse it. */
    public String message() {
        return message;
    }

    /**
     * Which writes the server's data holds at least after this answer, when it belongs to a server group and says so: give
     * it to {@link RequestOptions.Builder#after(String)}, also in another process, to read data that has them.
     */
    public Optional<String> position() {
        return Optional.ofNullable(position);
    }

    /** The transaction {@code BEGIN TRANSACTION} began or {@code JOIN TRANSACTION} joined. */
    public Optional<UUID> transactionId() {
        return Optional.ofNullable(transactionId);
    }

    /** The subscription {@code SUBSCRIBE} created, as its pushes name it. */
    public Optional<String> subscriptionId() {
        return Optional.ofNullable(subscriptionId);
    }

    /** The kind of the subscription {@code SUBSCRIBE} created, which decides the pushes it receives. */
    public Optional<SubscriptionKind> subscriptionKind() {
        return Optional.ofNullable(subscriptionKind);
    }

    /** The schema of the rows, for {@link Kind#ROWS}. */
    public Optional<ResultSchema> schema() {
        return Optional.ofNullable(schema);
    }

    /** The rows, for {@link Kind#ROWS}; empty for every other kind. */
    public List<Row> rows() {
        return rows;
    }

    /**
     * The rows decoded by a decoder, for {@link Kind#ROWS}; empty for every other kind.
     *
     * @throws ShapeException at the first row of another shape
     */
    public <T> List<T> rows(RowDecoder<T> decoder) {
        Objects.requireNonNull(decoder, "decoder");
        List<T> decoded = new ArrayList<>(rows.size());
        for (Row row : rows) {
            decoded.add(decoder.decode(row));
        }
        return Collections.unmodifiableList(decoded);
    }

    /** The number of rows the statement returns, when the request asked for it and the statement reports one. */
    public OptionalLong totalCount() {
        return totalCount < 0 ? OptionalLong.empty() : OptionalLong.of(totalCount);
    }

    /**
     * Whether the rows are the outcome of a statement that ran to completion, such as a write's {@code RETURNING}, rather
     * than a query's.
     */
    public boolean statementOutcome() {
        return statementOutcome;
    }

    /** What the session holds now that the statement settled. */
    public SessionState sessionState() {
        return sessionState;
    }

    @Override
    public String toString() {
        return switch (kind) {
            case AFFECTED -> "Outcome[affected " + affectedCount + "]";
            case DONE -> "Outcome[done" + (message.isEmpty() ? "" : ": " + message) + "]";
            case ROWS -> "Outcome[" + rows.size() + " rows]";
        };
    }
}
