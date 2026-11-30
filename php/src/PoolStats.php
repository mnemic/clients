<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

/**
 * A snapshot of a pool's connections: the idle and leased ones, and those being opened or given back besides, make
 * its size.
 */
final readonly class PoolStats
{
    public function __construct(
        public int $idle,
        public int $leased,
        public int $opening,
        public int $returning,
        /** The acquires waiting for a connection. */
        public int $pending,
        public int $maxConnections,
    ) {}
}
