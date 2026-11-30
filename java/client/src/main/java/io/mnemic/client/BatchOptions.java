// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import java.time.Duration;
import java.util.Objects;
import java.util.Optional;
import org.jspecify.annotations.Nullable;

/** How a batch begins its transaction, and what stops it: a timeout for the whole batch and a cancel handle. */
public final class BatchOptions {
    private static final BatchOptions NONE = new BatchOptions(null, null, null);

    private final TransactionOptions.@Nullable Isolation isolation;
    private final @Nullable Duration timeout;
    private final @Nullable CancelHandle cancelHandle;

    private BatchOptions(
            TransactionOptions.@Nullable Isolation isolation,
            @Nullable Duration timeout,
            @Nullable CancelHandle cancelHandle) {
        this.isolation = isolation;
        this.timeout = timeout;
        this.cancelHandle = cancelHandle;
    }

    /** No option: the server's default isolation, no timeout, no handle. */
    public static BatchOptions none() {
        return NONE;
    }

    /** Begins the batch's transaction with this isolation. */
    public BatchOptions isolation(TransactionOptions.Isolation level) {
        return new BatchOptions(Objects.requireNonNull(level, "level"), timeout, cancelHandle);
    }

    /** Stops the batch, which then commits nothing, once this long passed before its {@code COMMIT} was written. */
    public BatchOptions timeout(Duration limit) {
        if (limit.isNegative() || limit.isZero()) {
            throw new IllegalArgumentException("A timeout is positive, not " + limit + ".");
        }
        return new BatchOptions(isolation, limit, cancelHandle);
    }

    /** Lets another thread stop the batch, which then commits nothing, unless its {@code COMMIT} was written. */
    public BatchOptions cancelHandle(CancelHandle handle) {
        return new BatchOptions(isolation, timeout, Objects.requireNonNull(handle, "handle"));
    }

    /** The isolation, when one is named. */
    public Optional<TransactionOptions.Isolation> isolation() {
        return Optional.ofNullable(isolation);
    }

    /** The timeout of the whole batch. */
    public Optional<Duration> timeout() {
        return Optional.ofNullable(timeout);
    }

    /** The handle that stops the batch. */
    public Optional<CancelHandle> cancelHandle() {
        return Optional.ofNullable(cancelHandle);
    }

    /** The statement that begins the batch's transaction. */
    String beginText() {
        return isolation == null ? "BEGIN TRANSACTION" : "BEGIN TRANSACTION ISOLATION " + isolation.name();
    }
}
