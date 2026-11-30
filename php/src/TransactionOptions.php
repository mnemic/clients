<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

/**
 * A transaction function's isolation and its retries.
 */
final readonly class TransactionOptions
{
    public RetryPolicy $retry;

    public function __construct(
        public ?Isolation $isolation = null,
        ?RetryPolicy $retry = null,
    ) {
        $this->retry = $retry ?? new RetryPolicy();
    }
}
