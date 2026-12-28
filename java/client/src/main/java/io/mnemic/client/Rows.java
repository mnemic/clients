// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import io.mnemic.client.schema.ResultSchema;
import java.util.ArrayList;
import java.util.Collections;
import java.util.Iterator;
import java.util.List;
import java.util.NoSuchElementException;
import java.util.Objects;
import java.util.Optional;
import java.util.OptionalLong;
import java.util.Spliterator;
import java.util.Spliterators;
import java.util.function.Consumer;
import java.util.stream.Stream;
import java.util.stream.StreamSupport;
import org.jspecify.annotations.Nullable;

/**
 * The rows of one statement's answer, streamed as the server sends them: iterate them once, as an {@link Iterator}, a
 * {@link Stream} or {@link #toList()}, and close them, best in a try-with-resources block. The connection holds a
 * bounded buffer of rows read but not iterated yet; once it is full, it stops reading the socket, so the server waits
 * rather than the application's memory filling. Closing the rows before they ran out cancels the rest of the answer.
 *
 * <p>An error that ends the answer after some rows is thrown where the next row is read, and the rows before it are no
 * result. A statement answered without rows, such as a write, gives rows with no columns that carry its
 * {@link #outcome()}.
 */
public final class Rows implements Iterable<Row>, AutoCloseable {
    /** Where the rows come from: a request's answer on a connection. */
    interface Source {
        /** The next row, waiting for it; {@code null} at the end of the answer. */
        @Nullable
        Row next();

        /** The answer's end, once {@link #next()} returned {@code null}. */
        End end();

        /** Cancels the request, from any thread. */
        void cancel();

        /** Gives the answer up: cancels it when it has not ended and drops the rows not read yet. */
        void close();

        /**
         * Waits for the answer's end without taking its rows, which stay readable, lifting the buffer's bound so the
         * answers behind it are read; the failure that ended the answer, or {@code null}.
         */
        @Nullable
        MnemicException settle();
    }

    /** The end of an answer with rows. */
    record End(
            SessionState sessionState,
            boolean statementOutcome,
            long totalCount,
            @Nullable String position) {}

    private final ResultSchema schema;
    private final @Nullable Source source;
    private final @Nullable Outcome outcome;
    private @Nullable Row peeked;
    private @Nullable End end;
    private boolean iterated;
    private boolean closed;
    private @Nullable Consumer<@Nullable RuntimeException> onEnd;

    Rows(ResultSchema schema, Source source) {
        this.schema = schema;
        this.source = source;
        this.outcome = null;
    }

    Rows(Outcome outcome) {
        this.schema = new ResultSchema(0, 0, List.of(), null, null);
        this.source = null;
        this.outcome = outcome;
        this.closed = true;
    }

    /** The result's schema: its columns; none for a statement answered without rows. */
    public ResultSchema schema() {
        return schema;
    }

    /** The column names, in column order. */
    public List<String> columns() {
        return schema.columnNames();
    }

    /** The outcome of a statement answered without rows, such as a write's affected count. */
    public Optional<Outcome> outcome() {
        return Optional.ofNullable(outcome);
    }

    private boolean advance() {
        if (peeked != null) {
            return true;
        }
        if (closed || source == null) {
            return false;
        }
        Row row;
        try {
            row = source.next();
        } catch (RuntimeException failure) {
            closed = true;
            runOnEnd(failure);
            throw failure;
        }
        if (row == null) {
            end = source.end();
            closed = true;
            runOnEnd(null);
            return false;
        }
        peeked = row;
        return true;
    }

    /**
     * The rows, once: a second call refuses.
     *
     * @throws IllegalStateException when the rows were iterated before
     */
    @Override
    public Iterator<Row> iterator() {
        if (iterated) {
            throw new IllegalStateException("The rows stream once; they were iterated already.");
        }
        iterated = true;
        return new Iterator<>() {
            @Override
            public boolean hasNext() {
                return advance();
            }

            @Override
            public Row next() {
                if (!advance()) {
                    throw new NoSuchElementException("The rows ran out.");
                }
                Row row = peeked;
                peeked = null;
                if (row == null) {
                    throw new NoSuchElementException("The rows ran out.");
                }
                return row;
            }
        };
    }

    @Override
    public Spliterator<Row> spliterator() {
        return Spliterators.spliteratorUnknownSize(iterator(), Spliterator.ORDERED | Spliterator.NONNULL);
    }

    /** The rows as a stream, once; closing the stream closes the rows. */
    public Stream<Row> stream() {
        return StreamSupport.stream(spliterator(), false).onClose(this::close);
    }

    /** Reads every row not read yet into a list, and closes the rows. */
    public List<Row> toList() {
        List<Row> rows = new ArrayList<>();
        try {
            for (Row row : this) {
                rows.add(row);
            }
        } finally {
            close();
        }
        return List.copyOf(rows);
    }

    /**
     * The rows decoded by a decoder as a stream, once; closing the stream closes the rows.
     *
     * @throws ShapeException where a row of another shape is read
     */
    public <T> Stream<T> stream(RowDecoder<T> decoder) {
        Objects.requireNonNull(decoder, "decoder");
        return stream().map(decoder::decode);
    }

    /**
     * Decodes every row not read yet into a list, and closes the rows.
     *
     * @throws ShapeException at the first row of another shape, once the rows are closed
     */
    public <T> List<T> toList(RowDecoder<T> decoder) {
        Objects.requireNonNull(decoder, "decoder");
        List<T> decoded = new ArrayList<>();
        try {
            for (Row row : this) {
                decoded.add(decoder.decode(row));
            }
        } finally {
            close();
        }
        return Collections.unmodifiableList(decoded);
    }

    private End ended() {
        End value = end;
        if (value == null) {
            throw new IllegalStateException("The answer has not ended: read its rows to the end first.");
        }
        return value;
    }

    /**
     * The number of rows the statement returns, when the request asked for it, once the rows ran out.
     *
     * @throws IllegalStateException before the end of the rows
     */
    public OptionalLong totalCount() {
        if (outcome != null) {
            return outcome.totalCount();
        }
        long total = ended().totalCount();
        return total < 0 ? OptionalLong.empty() : OptionalLong.of(total);
    }

    /**
     * Whether the rows were the outcome of a statement that ran to completion, such as a write's {@code RETURNING},
     * once the rows ran out.
     *
     * @throws IllegalStateException before the end of the rows
     */
    public boolean statementOutcome() {
        return outcome == null && ended().statementOutcome();
    }

    /**
     * What the session holds once the statement settled, once the rows ran out.
     *
     * @throws IllegalStateException before the end of the rows
     */
    public SessionState sessionState() {
        return outcome != null ? outcome.sessionState() : ended().sessionState();
    }

    /**
     * Which writes the server's data holds at least after this answer, as {@link Outcome#position()}, once the rows ran out.
     *
     * @throws IllegalStateException before the end of the rows
     */
    public Optional<String> position() {
        return outcome != null ? outcome.position() : Optional.ofNullable(ended().position());
    }

    /**
     * Cancels the statement from any thread. Its own answer settles it: rows of a query end with a
     * {@link CancelledException}, while the rows of a statement that ran to completion are still read.
     */
    public void cancel() {
        if (source != null) {
            source.cancel();
        }
    }

    /** Waits for the first row or the end of the answer, whose failure it throws; the row stays the first one read. */
    void first() {
        advance();
    }

    /** Waits for the answer's end, the rows kept; the failure that ended it, or {@code null}. */
    @Nullable
    MnemicException settle() {
        return source == null || (closed && end != null) ? null : source.settle();
    }

    /** Closes the rows; before they ran out, this cancels the rest of the answer and drops the rows not read. */
    @Override
    public void close() {
        peeked = null;
        try {
            if (source != null && !closed) {
                closed = true;
                source.close();
            }
            closed = true;
        } finally {
            runOnEnd(null);
        }
    }

    /** Runs {@code action} once the rows end, fail, with the failure, or are closed: a pooled query's lease going back. */
    Rows onEnd(Consumer<@Nullable RuntimeException> action) {
        onEnd = action;
        if (closed) {
            runOnEnd(null);
        }
        return this;
    }

    private void runOnEnd(@Nullable RuntimeException failure) {
        Consumer<@Nullable RuntimeException> action = onEnd;
        onEnd = null;
        if (action != null) {
            action.accept(failure);
        }
    }
}
