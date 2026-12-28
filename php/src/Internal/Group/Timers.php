<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

/**
 * The times and limits the rules run by, those that end in `Ms` in milliseconds. A test gives its own.
 *
 * @internal
 */
final readonly class Timers
{
    public function __construct(
        public int $heartbeatMs = 10_000,
        public int $pongMs = 5_000,
        /** What a server has for a sign of life when another took over from it. */
        public int $shortPongMs = 2_000,
        /** What a check has until its Connect is written. */
        public int $checkMs = 5_000,
        /** What a check then has for the answer to its Connect. */
        public int $signInMs = 30_000,
        public int $checkGapMs = 500,
        public int $downFirstMs = 500,
        public int $downMostMs = 10_000,
        public int $refusedMs = 10_000,
        public int $selectMs = 15_000,
        public int $settleMs = 30_000,
        public int $latencyWindowMs = 15,
        public int $staleFloorMs = 2_000,
        public int $pauseFirstMs = 20,
        public int $pauseMostMs = 1_000,
        public int $attempts = 5,
        /** Without watches: after how long the next check begins beside one that runs. */
        public int $nextCheckMs = 1_000,
    ) {}

    /** These, with the times an application gives, in seconds. */
    public function within(float $select, float $settle): self
    {
        return new self(
            heartbeatMs: $this->heartbeatMs,
            pongMs: $this->pongMs,
            shortPongMs: $this->shortPongMs,
            checkMs: $this->checkMs,
            signInMs: $this->signInMs,
            checkGapMs: $this->checkGapMs,
            downFirstMs: $this->downFirstMs,
            downMostMs: $this->downMostMs,
            refusedMs: $this->refusedMs,
            selectMs: max(1, (int) round($select * 1000)),
            settleMs: max(1, (int) round($settle * 1000)),
            latencyWindowMs: $this->latencyWindowMs,
            staleFloorMs: $this->staleFloorMs,
            pauseFirstMs: $this->pauseFirstMs,
            pauseMostMs: $this->pauseMostMs,
            attempts: $this->attempts,
            nextCheckMs: $this->nextCheckMs,
        );
    }
}
