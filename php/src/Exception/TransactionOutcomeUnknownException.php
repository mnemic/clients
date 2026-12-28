<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Exception;

use Mnemic\ErrorClass;
use Mnemic\SessionState;
use Mnemic\Uuid;

/**
 * Whether a commit took effect cannot be known: running the work again may apply it twice, and dropping it may lose it.
 * `$transactionId` names the transaction that may have committed.
 *
 * It is the error the server answered, with its class and code, when the server marked that error with the transaction it
 * left in doubt or answered a transaction's `COMMIT` with `COMMIT_OUTCOME_UNKNOWN`. On a connection whose options ask for
 * it, `ConnectionOptions::$reportUnknownCommitOutcomes`, it is also what a `COMMIT`, or a statement sent on its own, that
 * was written and never answered fails with: `Cancellation / COMMIT_OUTCOME_UNKNOWN`, whose previous exception is the
 * connection's failure. No transaction function runs its work again after one, and `isRetryable` says no whatever its
 * class.
 */
final class TransactionOutcomeUnknownException extends ServerException
{
    public function __construct(
        string $message,
        ErrorClass $errorClass,
        string $errorCode,
        /** The transaction that may have committed. */
        public readonly Uuid $transactionId,
        ?SessionState $sessionState = null,
        ?\Throwable $previous = null,
    ) {
        parent::__construct($message, $errorClass, $errorCode, $sessionState, $previous, true);
    }

    /**
     * The unknown outcome of a commit whose request was written and never answered, since the connection failed.
     *
     * @internal
     */
    public static function unanswered(Uuid $transactionId, MnemicException $failure): self
    {
        return new self(
            'The connection ended after the request was written and before its answer arrived, so its transaction may have committed.',
            ErrorClass::Cancellation,
            self::COMMIT_OUTCOME_UNKNOWN,
            $transactionId,
            null,
            $failure,
        );
    }

    /**
     * The unknown outcome of a commit that somebody asked after when the pool closed, which says nothing of the commit.
     *
     * @internal
     */
    public static function closing(Uuid $transactionId, \Throwable $failure): self
    {
        return new self(
            'The pool was closed before anybody said what became of the transaction, which may have committed.',
            ErrorClass::Cancellation,
            self::COMMIT_OUTCOME_UNKNOWN,
            $transactionId,
            null,
            $failure,
        );
    }

    public function isRetryable(): bool
    {
        return false;
    }
}
