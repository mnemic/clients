<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

/**
 * Where a process without an event loop leaves word for the next one which of the addresses it was given to ask
 * first, such as an adapter over the application's own cache: the one that served it, or the next one when none did.
 * It is only an order: what is remembered never says which server takes writes, a value that is none of the addresses
 * given is passed over, and nothing in it is a secret. An implementation that throws is treated as one that remembers
 * nothing.
 */
interface ServerMemory
{
    /** What was remembered under `$key`, or null when that is nothing, or no longer. */
    public function recall(string $key): ?string;

    /**
     * Remember `$value`, an address such as `db1.example.com:5150`, for about an hour. `$key` is 40 characters at most,
     * all ASCII letters, digits and dots.
     */
    public function remember(string $key, string $value): void;
}
