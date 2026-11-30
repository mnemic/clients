<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol\Event;

use Mnemic\Exception\MnemicException;

/**
 * The connection is over, the last event it gives, and its transport closes the socket. `$error` says why when it did
 * not end cleanly: the `ProtocolException` of a fault, the `ConnectionLostException` of a stream that ended, or the
 * `ConnectionClosedException` of a reset that failed, after which the client closes on its own.
 */
final readonly class ConnectionClosed implements Event
{
    public function __construct(
        public ?MnemicException $error,
    ) {}
}
