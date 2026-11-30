<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Telemetry;

/**
 * A pool as its metrics name it: `db.client.connection.pool.name`, and the `db.namespace`, `server.address` and
 * `server.port` of its connections.
 */
final readonly class PoolInfo
{
    public function __construct(
        public string $name,
        /** The bound database, or null on a server-level connection, where it is absent. */
        public ?string $namespace,
        /** The host as the URL writes it, an IPv6 address without its brackets. */
        public string $address,
        public int $port,
    ) {}
}
