<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Exception;

use Mnemic\ErrorClass;

/**
 * `Transient / SESSION_ENDED`: a server plugin ended the session for a reason of its own, once it ran no request and held
 * no transaction or migration, which fails every request still awaiting its answer and every request sent after it.
 * None of them ran, so each may be sent again on a new connection, as `Pool::runTransaction` does.
 */
final class SessionEndedException extends TransientException
{
    public function __construct(
        string $message,
        /** Why the plugin ended the session, a stable code such as `MAINTENANCE`. */
        public readonly string $reason,
    ) {
        parent::__construct($message, ErrorClass::Transient, 'SESSION_ENDED');
    }
}
