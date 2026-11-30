<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal;

use Mnemic\Exception\ConnectionException;
use Mnemic\Exception\ProtocolException;
use Mnemic\Exception\ServerException;
use Mnemic\Exception\SessionTerminatedException;

/**
 * What a failure says about a transaction's attempt, read through its chain of causes as the other clients read
 * theirs.
 *
 * @internal
 */
final class Failures
{
    private function __construct() {}

    /** Whether the failure ended the session: its connection failed, faulted, ended or the server terminated it. */
    public static function endedSession(\Throwable $error): bool
    {
        for ($cause = $error; $cause !== null; $cause = $cause->getPrevious()) {
            if ($cause instanceof ConnectionException || $cause instanceof ProtocolException) {
                return true;
            }
            // The notice's own error carries no session state; an answer that names the code does.
            if ($cause instanceof SessionTerminatedException && $cause->sessionState === null) {
                return true;
            }
        }
        return false;
    }

    /** Whether a retry may cure the failure: an error of the class `Transient`, `Conflict` or `ResourcePressure`. */
    public static function retryable(\Throwable $error): bool
    {
        $server = self::server($error);
        return $server !== null && $server->errorClass->isRetryable();
    }

    /** Whether the failure is a `ROLLBACK_CLEANUP_FAILED`: the database refuses ordinary statements until reopened. */
    public static function cleanupFailed(\Throwable $error): bool
    {
        return self::server($error)?->errorCode === 'ROLLBACK_CLEANUP_FAILED';
    }

    public static function server(\Throwable $error): ?ServerException
    {
        for ($cause = $error; $cause !== null; $cause = $cause->getPrevious()) {
            if ($cause instanceof ServerException) {
                return $cause;
            }
        }
        return null;
    }
}
