// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import java.time.Duration;
import java.util.Objects;
import java.util.Optional;
import java.util.OptionalInt;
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

    private RequestOptions(Builder builder) {
        this.timeout = builder.timeout;
        this.cancelHandle = builder.cancelHandle;
        this.includeTotalCount = builder.includeTotalCount;
        this.readSources = builder.readSources;
        this.pageOffset = builder.pageOffset;
        this.pageLimit = builder.pageLimit;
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

    @Override
    public String toString() {
        return "RequestOptions[timeout=" + timeout + ", cancelHandle=" + (cancelHandle != null) + ", includeTotalCount="
                + includeTotalCount + ", readSources=" + readSources + ", page=" + pageOffset + "+" + pageLimit + "]";
    }

    /** Builds {@link RequestOptions}. */
    public static final class Builder {
        private @Nullable Duration timeout;
        private @Nullable CancelHandle cancelHandle;
        private boolean includeTotalCount;
        private boolean readSources;
        private @Nullable Integer pageOffset;
        private @Nullable Integer pageLimit;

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

        /** The options. */
        public RequestOptions build() {
            return new RequestOptions(this);
        }
    }
}
