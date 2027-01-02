<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

use Mnemic\Exception\ValueException;

/**
 * How often, and how patiently, a transaction function runs its work again after a failure a retry can cure: at most
 * `$maxAttempts` runs, the first included, and between them a full-jitter wait, a random time from zero up to a
 * ceiling that starts at `$initialDelay` and doubles after each attempt up to `$maxDelay`. A pool of several servers
 * holds to these after a `Conflict` or a `ResourcePressure` alone: while the servers change it runs the work again for
 * up to `selectTimeout`. With 1 for `$maxAttempts`, work that ran never runs again, whatever ended it.
 */
final readonly class RetryPolicy
{
    public function __construct(
        public int $maxAttempts = 5,
        /** Seconds. */
        public float $initialDelay = 0.02,
        /** Seconds. */
        public float $maxDelay = 1.0,
    ) {
        if ($maxAttempts < 1) {
            throw new ValueException('A retry policy runs the work at least once.');
        }
        if (!($initialDelay >= 0) || !($maxDelay >= $initialDelay) || is_infinite($maxDelay)) {
            throw new ValueException('A retry policy\'s delays are seconds, the largest at least the first.');
        }
    }

    /** The wait after attempt `$attempt`, counted from 1: a random time below the attempt's ceiling. */
    public function delay(int $attempt): float
    {
        $ceiling = min($this->maxDelay, $this->initialDelay * 2 ** min($attempt - 1, 30));
        return random_int(0, (int) round($ceiling * 1_000_000)) / 1_000_000;
    }
}
