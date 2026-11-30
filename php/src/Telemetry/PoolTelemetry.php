<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Telemetry;

/**
 * One pool's measurements, in seconds.
 */
interface PoolTelemetry
{
    /** How long a new connection took to open. */
    public function created(float $seconds): void;

    /** How long an acquire took to obtain a connection. */
    public function waited(float $seconds): void;

    /** How long a connection was leased before it was given back. */
    public function used(float $seconds): void;

    /** An acquire found no connection within its wait. */
    public function timedOut(): void;

    /** Stop reporting the pool. */
    public function close(): void;
}
