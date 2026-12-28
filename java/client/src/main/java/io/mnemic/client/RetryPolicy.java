// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import java.time.Duration;
import java.util.EnumSet;
import java.util.Objects;
import java.util.Set;
import java.util.concurrent.ThreadLocalRandom;

/**
 * When a transaction function runs its work again, and how long it waits first.
 *
 * <p>A failure is retried when the server answered it with an error of one of the policy's classes, by default exactly
 * the retryable classes {@code Transient}, {@code Conflict} and {@code ResourcePressure}: whether a failure is worth
 * retrying is decided by its class alone, never by its code, so {@code TX_ABORTED}, of class {@code User}, is not. The
 * wait after failed attempt {@code n}, counted from 1, is drawn uniformly below
 * {@code min(maxDelay, initialDelay * 2^(n-1))}, full jitter.
 *
 * <p>On a pool of several servers the attempts and the waits are those after an error of the class {@code Conflict} or
 * {@code ResourcePressure}. Work that has to go on because its server went away or no longer takes writes is bounded by a
 * time instead ({@link ConnectionPool#runTransaction}), unless the policy allows one attempt only.
 *
 * @param attempts the attempts in all, the first included
 * @param initialDelay the ceiling of the first wait
 * @param maxDelay the largest ceiling of a wait
 * @param errorClasses the classes of the failures retried
 */
public record RetryPolicy(int attempts, Duration initialDelay, Duration maxDelay, Set<ErrorClass> errorClasses) {
    /** Five attempts, the ceiling of the waits from 20 ms doubling to 1 s, retrying the retryable classes. */
    public static final RetryPolicy DEFAULT = new RetryPolicy(
            5,
            Duration.ofMillis(20),
            Duration.ofSeconds(1),
            EnumSet.of(ErrorClass.TRANSIENT, ErrorClass.CONFLICT, ErrorClass.RESOURCE_PRESSURE));

    /** One attempt: the work never runs again. */
    public static final RetryPolicy NONE =
            new RetryPolicy(1, Duration.ZERO, Duration.ZERO, EnumSet.noneOf(ErrorClass.class));

    /** Checks the attempts and delays and copies the classes. */
    public RetryPolicy {
        if (attempts < 1) {
            throw new IllegalArgumentException("A retry policy makes at least one attempt.");
        }
        Objects.requireNonNull(initialDelay, "initialDelay");
        Objects.requireNonNull(maxDelay, "maxDelay");
        if (initialDelay.isNegative() || maxDelay.isNegative()) {
            throw new IllegalArgumentException("A retry policy's delays are zero or positive.");
        }
        errorClasses = errorClasses.isEmpty() ? Set.of() : Set.copyOf(EnumSet.copyOf(errorClasses));
    }

    /** The default policy with another number of attempts. */
    public static RetryPolicy attempts(int attempts) {
        return new RetryPolicy(attempts, DEFAULT.initialDelay, DEFAULT.maxDelay, DEFAULT.errorClasses);
    }

    /**
     * Whether a failure is one to run the transaction again for: the server's error, of one of the policy's classes, and
     * never an unknown outcome, whatever its class, since running the work again could apply it twice.
     */
    public boolean retries(Throwable failure) {
        return failure instanceof ServerException server
                && !(failure instanceof TransactionOutcomeUnknownException)
                && errorClasses.contains(server.errorClass());
    }

    /** The wait after the failed attempt {@code attempt}, counted from 1, before the next one. */
    public Duration delay(int attempt) {
        long ceiling = initialDelay.toNanos();
        for (int doubling = 1; doubling < attempt && ceiling < maxDelay.toNanos(); doubling++) {
            ceiling = ceiling > Long.MAX_VALUE / 2 ? Long.MAX_VALUE : ceiling * 2;
        }
        ceiling = Math.min(ceiling, maxDelay.toNanos());
        // Jitter spreads retrying clients apart; it needs no cryptographic randomness.
        return ceiling <= 0
                ? Duration.ZERO
                : Duration.ofNanos(ThreadLocalRandom.current().nextLong(ceiling));
    }
}
