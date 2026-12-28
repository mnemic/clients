// SPDX-License-Identifier: Apache-2.0
package io.mnemic.client;

import io.mnemic.client.internal.groups.GroupTimers;
import io.mnemic.client.internal.protocol.Address;
import io.mnemic.client.internal.transport.ConnectionUrl;
import java.time.Duration;
import java.util.Collection;
import java.util.List;
import java.util.Objects;
import java.util.Optional;
import java.util.UUID;
import java.util.function.Consumer;
import org.jspecify.annotations.Nullable;

/**
 * How a {@link ConnectionPool} opens, checks, keeps and lends its connections. The defaults are the conventions page's:
 * 16 connections to each server, a 10-second acquire timeout, a Ping before reusing a connection that read nothing for 500 ms, answered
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
    private final List<String> addresses;
    private final @Nullable Reads reads;
    private final @Nullable Duration staleness;
    private final @Nullable Boolean direct;
    private final @Nullable UUID group;
    private final boolean ownWrites;
    private final GroupTimers timers;
    private final @Nullable Consumer<? super List<PoolServer>> onServersChanged;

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
        this.addresses = builder.addresses;
        this.reads = builder.reads;
        this.staleness = builder.staleness;
        this.direct = builder.direct;
        this.group = builder.group;
        this.ownWrites = builder.ownWrites;
        this.timers = builder.timers;
        this.onServersChanged = builder.onServersChanged;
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

    /** The most connections the pool holds to each server, leased and idle together. */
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

    /** The addresses of several servers that hold the same data, where the options name them rather than the URL. */
    public List<String> addresses() {
        return addresses;
    }

    /** Which server a query goes to; none given is {@link Reads#WRITABLE}, unless the URL says another. */
    public Optional<Reads> reads() {
        return Optional.ofNullable(reads);
    }

    /** How old the data of a declared read may be; none given reads current data, unless the URL says another. */
    public Optional<Duration> staleness() {
        return Optional.ofNullable(staleness);
    }

    /** Whether the pool stays on the one address, whatever servers that one tells of. */
    public Optional<Boolean> direct() {
        return Optional.ofNullable(direct);
    }

    /** The only server group the pool accepts. */
    public Optional<UUID> group() {
        return Optional.ofNullable(group);
    }

    /** Whether a declared read shows what the pool wrote before it. */
    public boolean ownWrites() {
        return ownWrites;
    }

    /** How long a call waits for a server that fits, and for its connection. */
    public Duration selectTimeout() {
        return Duration.ofMillis(timers.selectMs());
    }

    /** How long the pool asks what became of a transaction whose {@code COMMIT} was not answered. */
    public Duration settleTimeout() {
        return Duration.ofMillis(timers.settleMs());
    }

    /** What is told when the servers the pool knows change. */
    public Optional<Consumer<? super List<PoolServer>>> onServersChanged() {
        return Optional.ofNullable(onServersChanged);
    }

    /** The timers and limits of a pool of several servers. */
    GroupTimers timers() {
        return timers;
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
        private List<String> addresses = List.of();
        private @Nullable Reads reads;
        private @Nullable Duration staleness;
        private @Nullable Boolean direct;
        private @Nullable UUID group;
        private boolean ownWrites = true;
        private GroupTimers timers = GroupTimers.STANDARD;
        private @Nullable Consumer<? super List<PoolServer>> onServersChanged;

        private Builder() {}

        /** Opens each connection with these options. */
        public Builder connection(ConnectionOptions options) {
            this.connection = Objects.requireNonNull(options, "options");
            return this;
        }

        /** Holds at most this many connections to each server. */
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

        /**
         * Works with several servers that hold the same data, one of which takes writes: each address a host with an
         * optional port, 1 to 64 of them. The URL names one of them or the same ones. The pool finds the other servers
         * by the ones that answer.
         *
         * @throws IllegalArgumentException for an address the URL's grammar refuses, for one given twice, and for none or
         *     more than 64
         */
        public Builder addresses(Collection<String> hosts) {
            this.addresses =
                    ConnectionUrl.addresses(hosts).stream().map(Address::text).toList();
            return this;
        }

        /** Sends each query, unless its own options say otherwise, to such a server; {@link Reads#WRITABLE} by default. */
        public Builder reads(Reads where) {
            this.reads = Objects.requireNonNull(where, "where");
            return this;
        }

        /** Lets a declared read show data up to this old, 1 ms to 1 h; by default it shows current data. */
        public Builder staleness(Duration age) {
            this.staleness = RequestOptions.checkedStaleness(age);
            return this;
        }

        /** Stays on the one address given, whatever servers that one tells of; off by default. */
        public Builder direct(boolean stay) {
            this.direct = stay;
            return this;
        }

        /** Refuses the servers of any other server group; by default the pool keeps to the first group it finds. */
        public Builder group(UUID only) {
            if (only.getMostSignificantBits() == 0 && only.getLeastSignificantBits() == 0) {
                throw new IllegalArgumentException("A server group is not the all-zero GUID.");
            }
            this.group = only;
            return this;
        }

        /**
         * Whether a declared read shows what the pool wrote before it, as it does by default. Turn it off when many
         * unrelated users share one pool and read more than they write.
         */
        public Builder ownWrites(boolean shown) {
            this.ownWrites = shown;
            return this;
        }

        /** Waits this long for a server that fits a call and for its connection; 15 s by default. */
        public Builder selectTimeout(Duration timeout) {
            this.timers = timers.with(wholeMillis(positive(timeout, "select timeout")), timers.settleMs());
            return this;
        }

        /**
         * Asks for this long what became of a transaction whose {@code COMMIT} was not answered, before its outcome counts
         * as unknown; 30 s by default.
         */
        public Builder settleTimeout(Duration timeout) {
            this.timers = timers.with(timers.selectMs(), wholeMillis(positive(timeout, "settle timeout")));
            return this;
        }

        /**
         * Tells of the servers the pool knows each time they change, as {@link ConnectionPool#servers()} gives them: one
         * call at a time, on a thread of the pool's own, passing over a state that a newer one replaced meanwhile.
         */
        public Builder onServersChanged(Consumer<? super List<PoolServer>> told) {
            this.onServersChanged = Objects.requireNonNull(told, "told");
            return this;
        }

        /** Runs by other timers and limits, for tests. */
        Builder timers(GroupTimers others) {
            this.timers = others;
            return this;
        }

        private static long wholeMillis(Duration duration) {
            return Math.max(1, duration.plusNanos(999_999).toMillis());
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
