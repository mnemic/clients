<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

use Mnemic\Exception\ValueException;
use Mnemic\Internal\Group\Timers;

/**
 * How a pool sizes, checks and retires its connections, each opened with `$connection`, and the conventions'
 * defaults: 16 connections, closed after 5 minutes idle, checked every minute; an acquire that finds every connection
 * leased waits 10 seconds; a reused connection that read nothing in the last 500 ms is probed with a Ping answered
 * within 2 seconds; one given back with session state is reset within 5 seconds.
 */
final readonly class PoolOptions
{
    public ConnectionOptions $connection;

    /**
     * @param ?\Closure(list<ServerInfo>): void $onServersChanged
     */
    public function __construct(
        ?ConnectionOptions $connection = null,
        /** The most connections the pool holds, to each server when it works with several. */
        public int $maxConnections = 16,
        /** Seconds a connection stays idle before it is closed; zero keeps idle connections. */
        public float $idleTimeout = 300.0,
        /** Seconds an acquire waits when every connection is leased. */
        public float $acquireTimeout = 10.0,
        /** Whether a reused connection is probed with a Ping before it is leased. */
        public bool $healthCheck = true,
        /** Seconds within which a frame the server sent proves a connection alive without a probe. */
        public float $healthCheckBypass = 0.5,
        /** Seconds the probe's Pong may take. */
        public float $healthCheckTimeout = 2.0,
        /** Seconds the ResetSession of a connection given back with session state may take. */
        public float $resetTimeout = 5.0,
        /** Seconds between the checks that close idle connections. */
        public float $evictionInterval = 60.0,
        /** Seconds `close` waits for leases still out before it closes their connections. */
        public float $closeTimeout = 30.0,
        /** The pool's `db.client.connection.pool.name`, `host:port/database` by default. */
        public ?string $name = null,
        /**
         * Whether a query that may read older data still reads what the pool's own calls wrote. Turn it off when many
         * unrelated users share one pool and read more than they write.
         */
        public bool $ownWrites = true,
        /** Seconds to find out what became of a transaction function's `COMMIT` whose answer was lost. */
        public float $settleTimeout = 30.0,
        /**
         * Told what the pool knows of its servers whenever that changed, one call at a time and never of a view a newer
         * one replaced. What it throws is dropped.
         */
        public ?\Closure $onServersChanged = null,
        /** @internal the other times by which a pool follows several servers, for tests */
        public ?Timers $timers = null,
    ) {
        $this->connection = $connection ?? new ConnectionOptions();
        if ($maxConnections < 1) {
            throw new ValueException('A pool holds at least one connection.');
        }
        foreach ([$idleTimeout, $acquireTimeout, $healthCheckBypass] as $seconds) {
            if (!($seconds >= 0) || is_infinite($seconds)) {
                throw new ValueException('A pool\'s idle timeout, acquire timeout and probe bypass are seconds, zero or more.');
            }
        }
        foreach ([$healthCheckTimeout, $resetTimeout, $evictionInterval, $closeTimeout, $settleTimeout] as $seconds) {
            if (!($seconds > 0) || is_infinite($seconds)) {
                throw new ValueException('A pool\'s probe, reset, eviction, close and settle bounds are seconds above zero.');
            }
        }
    }
}
