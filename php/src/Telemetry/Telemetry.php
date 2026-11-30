<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Telemetry;

/**
 * Receives what the client measures, by the database-client semantic conventions 1.45.0 with the values the
 * conventions page names: `OpenTelemetry` implements it over the OpenTelemetry API. A connection without one costs one
 * comparison per statement and records nothing.
 */
interface Telemetry
{
    /**
     * Begin one operation, a statement or a batch, as a child of the current span, and return the call that ends it,
     * with the failure that ended it or null for success.
     *
     * @return \Closure(?\Throwable): void
     */
    public function startOperation(Operation $operation): \Closure;

    /**
     * Begin reporting one pool's connections; `$stats` reads them when an observer asks.
     *
     * @param \Closure(): \Mnemic\PoolStats $stats
     */
    public function pool(PoolInfo $pool, \Closure $stats): PoolTelemetry;
}
