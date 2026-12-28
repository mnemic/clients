// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import io.mnemic.client.internal.groups.Position;
import io.mnemic.client.internal.transport.ConnectionUrl;
import java.time.Duration;
import java.util.Objects;
import java.util.Optional;
import java.util.OptionalInt;
import java.util.UUID;
import org.jspecify.annotations.Nullable;

/**
 * The options of one request: its timeout and cancel handle, and the delivery options the protocol carries beside the
 * statement (the total count, read sources and a page), none of which changes what the statement computes.
 */
public final class RequestOptions {
    private static final RequestOptions NONE = new Builder().build();

    private final @Nullable Duration timeout;
    private final @Nullable CancelHandle cancelHandle;
    private final boolean includeTotalCount;
    private final boolean readSources;
    private final @Nullable Integer pageOffset;
    private final @Nullable Integer pageLimit;
    private final boolean reportCommitOutcome;
    private final @Nullable UUID transactionId;
    private final @Nullable Reads reads;
    private final @Nullable Duration staleness;
    private final @Nullable String after;

    private RequestOptions(Builder builder) {
        this.timeout = builder.timeout;
        this.cancelHandle = builder.cancelHandle;
        this.includeTotalCount = builder.includeTotalCount;
        this.readSources = builder.readSources;
        this.pageOffset = builder.pageOffset;
        this.pageLimit = builder.pageLimit;
        this.reportCommitOutcome = builder.reportCommitOutcome;
        this.transactionId = builder.transactionId;
        this.reads = builder.reads;
        this.staleness = builder.staleness;
        this.after = builder.after;
    }

    /** No option: no timeout, no cancel handle, no delivery option. */
    public static RequestOptions none() {
        return NONE;
    }

    /** Options to build. */
    public static Builder builder() {
        return new Builder();
    }

    /** A builder holding these options, to change some of them. */
    public Builder toBuilder() {
        Builder builder = new Builder();
        builder.timeout = timeout;
        builder.cancelHandle = cancelHandle;
        builder.includeTotalCount = includeTotalCount;
        builder.readSources = readSources;
        builder.pageOffset = pageOffset;
        builder.pageLimit = pageLimit;
        builder.reportCommitOutcome = reportCommitOutcome;
        builder.transactionId = transactionId;
        builder.reads = reads;
        builder.staleness = staleness;
        builder.after = after;
        return builder;
    }

    /** How long the request may take before it is cancelled. */
    public Optional<Duration> timeout() {
        return Optional.ofNullable(timeout);
    }

    /** The handle that cancels the request from another thread. */
    public Optional<CancelHandle> cancelHandle() {
        return Optional.ofNullable(cancelHandle);
    }

    /** Whether the answer carries the number of rows the statement returns. */
    public boolean includeTotalCount() {
        return includeTotalCount;
    }

    /** Whether the result schema carries the read sources of its columns. */
    public boolean readSources() {
        return readSources;
    }

    /** The offset of the page's first row, when the answer carries one page of the statement's rows. */
    public OptionalInt pageOffset() {
        return pageOffset == null ? OptionalInt.empty() : OptionalInt.of(pageOffset);
    }

    /** The number of rows in the page, when the answer carries one page of the statement's rows. */
    public OptionalInt pageLimit() {
        return pageLimit == null ? OptionalInt.empty() : OptionalInt.of(pageLimit);
    }

    /** Whether an error answering the statement says if its failure left a commit in doubt. */
    public boolean reportCommitOutcome() {
        return reportCommitOutcome;
    }

    /** The transaction the statement commits in on its own. */
    public Optional<UUID> transactionId() {
        return Optional.ofNullable(transactionId);
    }

    /** Which server the statement goes to as a declared read; none given goes by the pool's own option. */
    public Optional<Reads> reads() {
        return Optional.ofNullable(reads);
    }

    /** How old the data of the declared read may be; none given goes by the pool's own option. */
    public Optional<Duration> staleness() {
        return Optional.ofNullable(staleness);
    }

    /** The position up to which the declared read shows every write. */
    public Optional<String> after() {
        return Optional.ofNullable(after);
    }

    /** The age a declared read may allow, 1 ms to 1 h in whole milliseconds. */
    static Duration checkedStaleness(Duration age) {
        if (age.compareTo(Duration.ofMillis(1)) < 0
                || age.compareTo(ConnectionUrl.MAX_STALENESS) > 0
                || age.toNanosPart() % 1_000_000 != 0) {
            throw new IllegalArgumentException("A staleness is 1 ms to 1 h in whole milliseconds, not " + age
                    + "; leave it out to read current data.");
        }
        return age;
    }

    @Override
    public String toString() {
        return "RequestOptions[timeout=" + timeout + ", cancelHandle=" + (cancelHandle != null) + ", includeTotalCount="
                + includeTotalCount + ", readSources=" + readSources + ", page=" + pageOffset + "+" + pageLimit
                + ", reportCommitOutcome=" + reportCommitOutcome + ", transactionId=" + transactionId
                + (reads == null ? "" : ", reads=" + reads) + (staleness == null ? "" : ", staleness=" + staleness)
                + (after == null ? "" : ", after=" + after) + "]";
    }

    /** Builds {@link RequestOptions}. */
    public static final class Builder {
        private @Nullable Duration timeout;
        private @Nullable CancelHandle cancelHandle;
        private boolean includeTotalCount;
        private boolean readSources;
        private @Nullable Integer pageOffset;
        private @Nullable Integer pageLimit;
        private boolean reportCommitOutcome;
        private @Nullable UUID transactionId;
        private @Nullable Reads reads;
        private @Nullable Duration staleness;
        private @Nullable String after;

        private Builder() {}

        /**
         * Cancels the request once this long passed without its answer's end. As for every cancellation, a statement
         * that completed first is reported with its result; one that did not fails with a
         * {@link RequestTimeoutException}.
         */
        public Builder timeout(Duration timeout) {
            if (timeout.isNegative() || timeout.isZero()) {
                throw new IllegalArgumentException("A timeout is positive, not " + timeout + ".");
            }
            this.timeout = timeout;
            return this;
        }

        /** Lets another thread cancel the request through the handle. */
        public Builder cancelHandle(CancelHandle handle) {
            this.cancelHandle = Objects.requireNonNull(handle, "handle");
            return this;
        }

        /** Asks for the number of rows the statement returns, with a page the number of which the page is part. */
        public Builder includeTotalCount() {
            this.includeTotalCount = true;
            return this;
        }

        /** Asks for the read sources of the result's columns. */
        public Builder readSources() {
            this.readSources = true;
            return this;
        }

        /**
         * Asks for only rows {@code [offset, offset + limit)} of the statement's result.
         *
         * @param offset the first row, 0 or more
         * @param limit the rows of the page, 1 or more
         */
        public Builder page(int offset, int limit) {
            if (offset < 0 || limit < 1) {
                throw new IllegalArgumentException(
                        "A page's offset is 0 or more and its limit 1 or more, not " + offset + " and " + limit + ".");
            }
            this.pageOffset = offset;
            this.pageLimit = limit;
            return this;
        }

        /**
         * Asks an error answering the statement to say whether its failure left a commit in doubt, which then throws a
         * {@link TransactionOutcomeUnknownException} naming the transaction. A server of the 1.0 releases refuses the
         * statement with {@code MALFORMED_REQUEST}.
         */
        public Builder reportCommitOutcome() {
            this.reportCommitOutcome = true;
            return this;
        }

        /**
         * Names the transaction the statement commits in on its own, so the program knows it before the commit. The
         * server refuses it, and ends what the session holds, inside a transaction or a migration, and a server of the
         * 1.0 releases refuses it with {@code MALFORMED_REQUEST}. It identifies the commit and deduplicates nothing.
         */
        public Builder transactionId(UUID transaction) {
            if (transaction.getMostSignificantBits() == 0 && transaction.getLeastSignificantBits() == 0) {
                throw new IllegalArgumentException("The transaction a statement names is not the all-zero GUID.");
            }
            this.transactionId = transaction;
            return this;
        }

        /**
         * Sends the statement as a declared read to such a server, rather than where the pool's own option says. The
         * server refuses one that writes before it runs. {@link Reads#WRITABLE} declares none: the statement goes to the
         * server that takes writes.
         */
        public Builder reads(Reads where) {
            this.reads = Objects.requireNonNull(where, "where");
            return this;
        }

        /** Lets the declared read show data up to this old, 1 ms to 1 h, rather than what the pool's own option says. */
        public Builder staleness(Duration age) {
            this.staleness = checkedStaleness(age);
            return this;
        }

        /**
         * Lets the declared read show every write up to a position another program passed on, which
         * {@link ConnectionPool#position()} gave it.
         *
         * @throws IllegalArgumentException for text that is no position; one of another server group or database is refused
         *     as the statement is about to run
         */
        public Builder after(String position) {
            if (Position.ofText(position) == null) {
                throw new IllegalArgumentException(
                        "That is no position: give the text the position() of a pool returned, unchanged.");
            }
            this.after = position;
            return this;
        }

        /** The options. */
        public RequestOptions build() {
            return new RequestOptions(this);
        }
    }
}
