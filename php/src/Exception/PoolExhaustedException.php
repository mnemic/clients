<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Exception;

/**
 * Every connection of a pool stayed leased for the whole wait of an acquire, so nothing reached the server.
 */
final class PoolExhaustedException extends \RuntimeException implements MnemicException
{
    public function __construct(
        /** The server, `host:port`, an IPv6 address in brackets. */
        public readonly string $address,
        public readonly string $database,
        public readonly int $maxConnections,
        /** How long the acquire waited, in seconds. */
        public readonly float $waited,
    ) {
        parent::__construct(\sprintf(
            'All %d connections to %s/%s stayed leased for the %.3F s the acquire waited.',
            $maxConnections,
            $address,
            $database,
            $waited,
        ));
    }
}
