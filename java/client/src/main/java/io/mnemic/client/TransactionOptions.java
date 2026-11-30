// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import java.util.Objects;
import java.util.Optional;
import org.jspecify.annotations.Nullable;

/** How a transaction begins and how a transaction function retries it. */
public final class TransactionOptions {
    /** The isolation a transaction begins with. */
    public enum Isolation {
        /** Snapshot isolation, the default: writers conflict first-writer-wins. */
        SNAPSHOT,
        /** Commit-time validation of what the transaction read: {@code COMMIT} can fail with a {@code Conflict}. */
        SERIALIZABLE
    }

    private static final TransactionOptions DEFAULTS = new TransactionOptions(null, RetryPolicy.DEFAULT);

    private final @Nullable Isolation isolation;
    private final RetryPolicy retry;

    private TransactionOptions(@Nullable Isolation isolation, RetryPolicy retry) {
        this.isolation = isolation;
        this.retry = retry;
    }

    /** The server's default isolation and the default retry policy. */
    public static TransactionOptions defaults() {
        return DEFAULTS;
    }

    /** Begins with this isolation. */
    public TransactionOptions isolation(Isolation level) {
        return new TransactionOptions(Objects.requireNonNull(level, "level"), retry);
    }

    /** Retries by this policy; {@link RetryPolicy#NONE} runs the work once. */
    public TransactionOptions retry(RetryPolicy policy) {
        return new TransactionOptions(isolation, Objects.requireNonNull(policy, "policy"));
    }

    /** The isolation, when one is named; the server's default otherwise. */
    public Optional<Isolation> isolation() {
        return Optional.ofNullable(isolation);
    }

    /** The retry policy. */
    public RetryPolicy retry() {
        return retry;
    }

    /** The statement that begins the transaction. */
    String beginText() {
        return isolation == null ? "BEGIN TRANSACTION" : "BEGIN TRANSACTION ISOLATION " + isolation.name();
    }

    @Override
    public String toString() {
        return "TransactionOptions[isolation=" + isolation + ", retry=" + retry + "]";
    }
}
