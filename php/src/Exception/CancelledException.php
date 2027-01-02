<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Exception;

use Mnemic\SessionState;

/**
 * A request the application cancelled, by its timeout, its cancel handle or by stopping its rows early, whose answer
 * the cancellation table reports as cancellation: it was withdrawn before it was written, its rows were a query's, or
 * `$server` holds the error that says it stopped without an outcome, one of the class `Cancellation`, a drain's
 * `STATEMENT_DRAINED` or `CATALOG_PUBLICATION_RETRY`, or the end of its session. A write that completed is never reported
 * so: its outcome is returned instead.
 */
class CancelledException extends \RuntimeException implements MnemicException
{
    final public function __construct(
        string $message,
        /** Whether the request was written; one withdrawn before that never reached the server and had no effect. */
        public readonly bool $written,
        /** The server's error that answered the request, or whose notice failed it. */
        public readonly ?ServerException $server = null,
        /** What the session held once the request settled, when the server answered it. */
        public readonly ?SessionState $sessionState = null,
    ) {
        parent::__construct($message, 0, $server);
    }
}
