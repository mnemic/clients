<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Exception;

use Mnemic\SessionState;

/**
 * A request the application cancelled, by its timeout, its cancel handle or by stopping its rows early, whose answer
 * the cancellation table reports as cancellation: it was withdrawn before it was written, its rows were a query's, or
 * the server answered with a `Cancellation`-class error, which `$server` holds. A write that completed is never
 * reported so: its outcome is returned instead.
 */
class CancelledException extends \RuntimeException implements MnemicException
{
    final public function __construct(
        string $message,
        /** Whether the request was written; one withdrawn before that never reached the server and had no effect. */
        public readonly bool $written,
        /** The server's `Cancellation`-class error, when it answered the request with one. */
        public readonly ?CancellationException $server = null,
        /** What the session held once the request settled, when the server answered it. */
        public readonly ?SessionState $sessionState = null,
    ) {
        parent::__construct($message, 0, $server);
    }
}
