<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal;

use Mnemic\ErrorClass;
use Mnemic\Exception\CancelledException;
use Mnemic\Exception\ConnectionException;
use Mnemic\Exception\ProtocolException;
use Mnemic\Exception\ServerException;
use Mnemic\Exception\SessionEndedException;
use Mnemic\Exception\SessionTerminatedException;

/**
 * What a failure says about a transaction's attempt, read through its chain of causes as the other clients read
 * theirs.
 *
 * @internal
 */
final class Failures
{
    /** The server's code for a commit whose outcome it cannot know. */
    public const string COMMIT_OUTCOME_UNKNOWN = 'COMMIT_OUTCOME_UNKNOWN';
    private const array STOPPED_WITHOUT_OUTCOME = ['STATEMENT_DRAINED', 'CATALOG_PUBLICATION_RETRY', 'SESSION_ENDED'];

    private function __construct() {}

    /**
     * Whether the failure ended the session: its connection failed, faulted, ended or the server ended the session with a
     * SessionTerminated or SessionEnded notice. The caller's cancellation of a request the notice failed is no such end.
     */
    public static function endedSession(\Throwable $error): bool
    {
        for ($cause = $error; $cause !== null; $cause = $cause->getPrevious()) {
            if ($cause instanceof CancelledException) {
                return false;
            }
            if ($cause instanceof ConnectionException || $cause instanceof ProtocolException || $cause instanceof SessionEndedException) {
                return true;
            }
            // The notice's own error carries no session state; an answer that names the code does.
            if ($cause instanceof SessionTerminatedException && $cause->sessionState === null) {
                return true;
            }
        }
        return false;
    }

    /**
     * Whether a retry may cure the failure: an error of the class `Transient`, `Conflict` or `ResourcePressure`, and never
     * the caller's cancellation, whatever answered it.
     */
    public static function retryable(\Throwable $error): bool
    {
        for ($cause = $error; $cause !== null; $cause = $cause->getPrevious()) {
            if ($cause instanceof CancelledException) {
                return false;
            }
            if ($cause instanceof ServerException) {
                return $cause->errorClass->isRetryable();
            }
        }
        return false;
    }

    /**
     * Whether an error the server answered a request with, or whose notice failed it, is the cancellation of a request
     * its caller cancelled: one of the class `Cancellation`, the retryable answer of a drain or a catalog publication that
     * stopped the statement as its caller cancelled it, and the end of its session, none of which left an outcome of its
     * own. One that leaves a commit in doubt never is, since a cancellation says that nothing took effect.
     */
    public static function answersCancellation(ServerException $error): bool
    {
        return $error->errorCode !== self::COMMIT_OUTCOME_UNKNOWN
            && ($error->errorClass === ErrorClass::Cancellation || \in_array($error->errorCode, self::STOPPED_WITHOUT_OUTCOME, true));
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
