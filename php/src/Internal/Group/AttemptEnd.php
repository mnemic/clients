<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

use Mnemic\ErrorClass;
use Mnemic\Exception\BatchException;
use Mnemic\Exception\CancelledException;
use Mnemic\Exception\ServerException;
use Mnemic\Exception\TransactionOutcomeUnknownException;
use Mnemic\Internal\BatchProgress;
use Mnemic\Internal\Failures;
use Mnemic\Internal\Pending;

/**
 * How one attempt ended, with what decides whether its work is sent again.
 *
 * @internal
 */
final readonly class AttemptEnd
{
    public function __construct(
        public EndKind $kind,
        /** The class of the error that answered, or null for one this client does not know. */
        public ?ErrorClass $class = null,
        /** Whether that error said that the commit may have taken effect, or null when it did not say. */
        public ?bool $outcome = null,
        /** Whether the application was handed a row. */
        public bool $rows = false,
        /** Whether the `COMMIT` of the transaction was written. */
        public bool $commitWritten = false,
        /** Whether a server that only reads refused the user. */
        public bool $refusedUser = false,
    ) {}

    /**
     * How the attempt of a statement ended that failed with `$error`, or null when nothing is sent again whatever the table
     * says: the caller gave it up, or the failure is the client's own refusal. `$onlyReads` tells whether its server only
     * reads.
     */
    public static function of(\Throwable $error, ?Pending $statement, bool $onlyReads): ?self
    {
        if ($error instanceof CancelledException) {
            return null;
        }
        if ($statement === null || !$statement->wasSent()) {
            return Failures::endedSession($error) ? new self(EndKind::NotWritten) : null;
        }
        $rows = !$statement->discard && $statement->rowCount > 0;
        $answer = $statement->serverError();
        return match (true) {
            $answer !== null => new self(EndKind::Answered, $answer->errorClass, $answer->inDoubt, $rows, refusedUser: $onlyReads && \in_array($answer->errorCode, ['AUTHENTICATION_FAILED', 'INSUFFICIENT_PRIVILEGE'], true)),
            $statement->failure instanceof ServerException => new self(EndKind::NotRun, rows: $rows),
            $statement->failure !== null => new self(EndKind::Lost, rows: $rows),
            default => null,
        };
    }

    /**
     * How the attempt of a batch ended, which is one transaction and, for the table, one statement: until its `COMMIT` was
     * written, nothing of it can have taken effect. Null when nothing runs again whatever the table says: its session may hold
     * the transaction, or it was begun and a statement of it may have saved something by itself.
     *
     * @param list<string> $texts its statements
     */
    public static function ofBatch(\Throwable $error, BatchProgress $progress, array $texts): ?self
    {
        if ($progress->mayHold || ($progress->begun && SentAgain::maySave($texts))) {
            return null;
        }
        $committed = $progress->committed;
        $end = self::ofTransaction($error instanceof BatchException ? $error->getPrevious() ?? $error : $error, false, $committed);
        return match (true) {
            $end === null => null,
            !$progress->begun => new self(EndKind::NotWritten),
            $end->kind === EndKind::Lost && !$committed => new self(EndKind::NotRun),
            $end->kind === EndKind::Answered && $end->outcome === null && !$committed => new self(EndKind::Answered, $end->class, false),
            default => $end,
        };
    }

    /**
     * How the attempt of a transaction ended whose work failed with `$error` while none of its statements did, or null when
     * nothing runs again: the end of a connection or an unknown commit is somebody else's then, whom the work asked too.
     */
    public static function ofWork(\Throwable $error): ?self
    {
        return Failures::retryable($error) ? new self(EndKind::Answered, Failures::server($error)?->errorClass, false) : null;
    }

    /**
     * How the attempt of a transaction ended, decided by `$error`, or null when nothing runs again whatever the table says:
     * the caller gave it up, or the work failed by itself. `$ended` tells that the work met the end of the session.
     */
    public static function ofTransaction(\Throwable $error, bool $ended, bool $commitWritten): ?self
    {
        for ($cause = $error; $cause !== null; $cause = $cause->getPrevious()) {
            if ($cause instanceof CancelledException) {
                return null;
            }
        }
        if ($error instanceof TransactionOutcomeUnknownException && $error->getPrevious() !== null) {
            return new self(EndKind::Lost, commitWritten: $commitWritten);
        }
        $server = Failures::server($error);
        if ($ended || Failures::endedSession($error)) {
            return new self($server === null ? EndKind::Lost : EndKind::NotRun, commitWritten: $commitWritten);
        }
        return $server === null ? null : new self(EndKind::Answered, $server->errorClass, $server->inDoubt, commitWritten: $commitWritten);
    }
}
