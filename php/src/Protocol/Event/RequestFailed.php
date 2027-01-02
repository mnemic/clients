<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol\Event;

use Mnemic\Exception\MnemicException;

/**
 * A request that will get no answer: its connection faulted, ended, was terminated or was closed here.
 *
 * `$error` says how: a `ProtocolException` when the server broke the protocol, a `ConnectionLostException` when the
 * stream ended after the request was written, so its outcome is unknown, the `SessionTerminatedException` of a
 * terminated session or the `SessionEndedException` of one a server plugin ended, which the session never ran, and a
 * `ConnectionClosedException` when the request was never written or the connection was closed here.
 */
final readonly class RequestFailed implements Answer
{
    public function __construct(
        public int $requestId,
        public MnemicException $error,
        /**
         * Whether the transport took the request's frame to write from `dataToSend`; a request it did not take never
         * reached the server and never ran.
         */
        public bool $written,
    ) {}

    public function requestId(): int
    {
        return $this->requestId;
    }
}
