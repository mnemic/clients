<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol\Event;

/**
 * The server refused the Connect `$requestId` for something it does not know, so the core sent it again without that, as
 * the request `$repeatedAs`, whose answer is the Connect's.
 */
final readonly class ConnectRepeated implements Event
{
    public function __construct(
        public int $requestId,
        public int $repeatedAs,
    ) {}
}
