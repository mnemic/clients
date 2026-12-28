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

    /**
     * How long a call of a pool that follows several servers waited until one fitted it, without the opening of a
     * connection. `$reads` tells a declared read from everything else, and `$found` is false when none fitted in time.
     */
    public function choseServer(float $seconds, bool $reads, bool $found): void;

    /** A call went on at another server than its attempt before. */
    public function movedServer(): void;

    /** Another server took over the writes. */
    public function changedWritable(): void;

    /** A call failed, and nobody knows whether its work took effect. */
    public function outcomeUnknown(): void;

    /** Stop reporting the pool. */
    public function close(): void;
}
