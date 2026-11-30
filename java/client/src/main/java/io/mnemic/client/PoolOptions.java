// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import java.time.Duration;
import java.util.Objects;
import java.util.Optional;
import org.jspecify.annotations.Nullable;

/**
 * How a {@link ConnectionPool} opens, checks, keeps and lends its connections. The defaults are the conventions page's:
 * 16 connections, a 10-second acquire timeout, a Ping before reusing a connection that read nothing for 500 ms, answered
 * within 2 seconds, a 5-second reset, idle connections closed after 5 minutes, checked every minute.
 */
public final class PoolOptions {
    private static final PoolOptions DEFAULTS = builder().build();

    private final ConnectionOptions connection;
    private final int maxSize;
    private final Duration acquireTimeout;
    private final Duration idleTimeout;
    private final Duration healthCheckBypass;
    private final Duration healthCheckTimeout;
    private final Duration resetTimeout;
    private final Duration evictionInterval;
    private final Duration closeTimeout;
    private final @Nullable String name;

    private PoolOptions(Builder builder) {
        this.connection = builder.connection;
        this.maxSize = builder.maxSize;
        this.acquireTimeout = builder.acquireTimeout;
        this.idleTimeout = builder.idleTimeout;
        this.healthCheckBypass = builder.healthCheckBypass;
        this.healthCheckTimeout = builder.healthCheckTimeout;
        this.resetTimeout = builder.resetTimeout;
        this.evictionInterval = builder.evictionInterval;
        this.closeTimeout = builder.closeTimeout;
        this.name = builder.name;
    }

    /** Every option at its default. */
    public static PoolOptions defaults() {
        return DEFAULTS;
    }

    /** Options to build, from the defaults. */
    public static Builder builder() {
        return new Builder();
    }

    /** How each connection opens: credentials, timeouts, TLS and instrumentation. */
    public ConnectionOptions connection() {
        return connection;
    }

    /** The most connections the pool holds, leased and idle together. */
    public int maxSize() {
        return maxSize;
    }

    /** How long an acquire waits for a connection when every one is leased. */
    public Duration acquireTimeout() {
        return acquireTimeout;
    }

    /** How long a connection stays idle before it is closed; zero keeps idle connections. */
    public Duration idleTimeout() {
        return idleTimeout;
    }

    /** How recently a connection must have read from its server to be leased again without a Ping. */
    public Duration healthCheckBypass() {
        return healthCheckBypass;
    }

    /** How long the Ping that checks a reused connection may wait for its Pong before the connection is replaced. */
    public Duration healthCheckTimeout() {
        return healthCheckTimeout;
    }

    /** How long the reset of a returned connection may take before the connection is closed. */
    public Duration resetTimeout() {
        return resetTimeout;
    }

    /** How often idle connections are checked for their idle timeout and for an end while they sat idle. */
    public Duration evictionInterval() {
        return evictionInterval;
    }

    /** How long {@link ConnectionPool#close()} waits for leases to come back before it closes their connections. */
    public Duration closeTimeout() {
        return closeTimeout;
    }

    /** The pool's name for telemetry; {@code host:port/database} when none is given. */
    public Optional<String> name() {
        return Optional.ofNullable(name);
    }

    /** Builds {@link PoolOptions}. */
    public static final class Builder {
        private ConnectionOptions connection = ConnectionOptions.defaults();
        private int maxSize = 16;
        private Duration acquireTimeout = Duration.ofSeconds(10);
        private Duration idleTimeout = Duration.ofMinutes(5);
        private Duration healthCheckBypass = Duration.ofMillis(500);
        private Duration healthCheckTimeout = Duration.ofSeconds(2);
        private Duration resetTimeout = Duration.ofSeconds(5);
        private Duration evictionInterval = Duration.ofMinutes(1);
        private Duration closeTimeout = Duration.ofSeconds(30);
        private @Nullable String name;

        private Builder() {}

        /** Opens each connection with these options. */
        public Builder connection(ConnectionOptions options) {
            this.connection = Objects.requireNonNull(options, "options");
            return this;
        }

        /** Holds at most this many connections. */
        public Builder maxSize(int connections) {
            if (connections < 1) {
                throw new IllegalArgumentException("A pool holds at least one connection.");
            }
            this.maxSize = connections;
            return this;
        }

        /** Waits this long for a connection when every one is leased; zero fails at once. */
        public Builder acquireTimeout(Duration timeout) {
            this.acquireTimeout = notNegative(timeout, "acquire timeout");
            return this;
        }

        /** Closes a connection idle this long; zero keeps idle connections. */
        public Builder idleTimeout(Duration timeout) {
            this.idleTimeout = notNegative(timeout, "idle timeout");
            return this;
        }

        /** Leases a connection that read from its server this recently without a Ping first. */
        public Builder healthCheckBypass(Duration window) {
            this.healthCheckBypass = notNegative(window, "health-check bypass");
            return this;
        }

        /** Replaces a reused connection whose Pong takes longer than this. */
        public Builder healthCheckTimeout(Duration timeout) {
            this.healthCheckTimeout = positive(timeout, "health-check timeout");
            return this;
        }

        /** Closes a returned connection whose reset takes longer than this. */
        public Builder resetTimeout(Duration timeout) {
            this.resetTimeout = positive(timeout, "reset timeout");
            return this;
        }

        /** Checks idle connections this often. */
        public Builder evictionInterval(Duration interval) {
            this.evictionInterval = positive(interval, "eviction interval");
            return this;
        }

        /** Waits this long for leases to come back when the pool closes. */
        public Builder closeTimeout(Duration timeout) {
            this.closeTimeout = notNegative(timeout, "close timeout");
            return this;
        }

        /** Names the pool for telemetry. */
        public Builder name(String poolName) {
            this.name = Objects.requireNonNull(poolName, "poolName");
            return this;
        }

        /** The options. */
        public PoolOptions build() {
            return new PoolOptions(this);
        }

        private static Duration notNegative(Duration duration, String what) {
            if (duration.isNegative()) {
                throw new IllegalArgumentException("A pool's " + what + " is zero or positive, not " + duration + ".");
            }
            return duration;
        }

        private static Duration positive(Duration duration, String what) {
            if (duration.isNegative() || duration.isZero()) {
                throw new IllegalArgumentException("A pool's " + what + " is positive, not " + duration + ".");
            }
            return duration;
        }
    }
}
