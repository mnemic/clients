<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal;

use Mnemic\CancelHandle;
use Mnemic\Connection;
use Mnemic\ErrorClass;
use Mnemic\Exception\CancelledException;
use Mnemic\Exception\MnemicException;
use Mnemic\Exception\RollbackFailedException;
use Mnemic\Exception\ServerException;
use Mnemic\Exception\TransactionOutcomeUnknownException;
use Mnemic\Internal\Group\AttemptEnd;
use Mnemic\Internal\Group\Attempts;
use Mnemic\Internal\Group\EndKind;
use Mnemic\Internal\Group\Next;
use Mnemic\Internal\Group\Settled;
use Mnemic\Internal\Group\Settling;
use Mnemic\Internal\Group\Since;
use Mnemic\Lease;
use Mnemic\TransactionOptions;
use Mnemic\Transport\Waiter;
use Mnemic\Uuid;

/**
 * A transaction function's attempts, as the failure that decides each says (the conventions' retrying transactions).
 *
 * That failure is the first failure of a statement the attempt wrote, whatever the work threw; without one, the
 * failure that ended the attempt, its `BEGIN`'s, the work's own or its `COMMIT`'s. An error of a retryable class runs
 * the attempt again on the same connection, or on another once that connection ended; the end of the session before
 * `COMMIT` was written runs it again on another connection; nothing runs again after any other failure, after a
 * `COMMIT` written and not answered or answered with an unknown outcome, after a `ROLLBACK_CLEANUP_FAILED` from any statement of the attempt, or after a
 * `ROLLBACK` answered with an error, which is thrown joined with the attempt's failure. A `ROLLBACK` lost with its connection
 * is no failed one: the end of the session rolls the transaction back. Another connection is the next
 * one `$open` gives when `$reconnects` is set; without it the failure is thrown instead. On the connection of the
 * application's lease, given back while the work runs, the attempt's `BEGIN` and `COMMIT` are refused, no `ROLLBACK`
 * is sent and nothing runs again: the lease has no connection to run an attempt on.
 *
 * @internal
 */
final class TransactionRunner
{
    private function __construct() {}

    /**
     * @template T
     *
     * @param \Closure(): array{Connection, \Closure(): void} $open     a connection and the call that gives it back
     * @param callable(\Mnemic\Transaction): T                  $work
     * @param \Closure(\Throwable): \Throwable                  $unbegun records an attempt that sent no BEGIN as that BEGIN
     * @param ?Lease                                            $lease   the application's lease the attempts run on
     * @param ?\Closure(float, ?CancelHandle): bool             $pause   waits until a time, or less when the pool closes, which it answers with false
     *
     * @return T
     */
    public static function run(TransactionOptions $options, bool $reconnects, \Closure $open, callable $work, ?CancelHandle $cancel, Waiter $waiter, \Closure $unbegun, ?Lease $lease = null, ?\Closure $pause = null): mixed
    {
        if ($cancel?->isCancelled() === true) {
            throw $unbegun(new CancelledException('The transaction was cancelled before it began.', false));
        }
        try {
            [$connection, $release] = $open();
        } catch (\Throwable $error) {
            throw $unbegun($error);
        }
        try {
            for ($number = 1;; $number++) {
                $attempt = self::attempt($connection, $lease, $options, $work, $cancel);
                if ($attempt->succeeded) {
                    /** @var T */
                    return $attempt->value;
                }
                if ($lease?->isReleased() === true) {
                    throw $attempt->error;
                }
                $curable = !$attempt->final && $attempt->committedNothing && ($attempt->retryable || $attempt->sessionEnded);
                // @phpstan-ignore identical.alwaysFalse (another fiber, a timer or a signal handler cancels the handle while a call waits)
                if (!$curable || $cancel?->isCancelled() === true || $number >= $options->retry->maxAttempts) {
                    throw $attempt->error;
                }
                $elsewhere = $attempt->sessionEnded || $connection->isEnded();
                if ($elsewhere && !$reconnects) {
                    throw $attempt->error;
                }
                if ($elsewhere) {
                    // The connection that ended goes back first, so a pool replaces it while the attempt waits.
                    $release();
                    $release = static function (): void {};
                }
                $until = $waiter->now() + $options->retry->delay($number);
                if ($pause === null) {
                    $waiter->wait(null, 0, $until, $cancel);
                } elseif (!$pause($until, $cancel)) {
                    // The pool closed, as opening another connection says.
                    $release();
                    $release = static function (): void {};
                    $elsewhere = true;
                }
                // @phpstan-ignore identical.alwaysFalse (another fiber, a timer or a signal handler cancels the handle while a call waits)
                if ($cancel?->isCancelled() === true) {
                    throw $attempt->error;
                }
                if ($elsewhere) {
                    try {
                        [$connection, $release] = $open();
                    } catch (\Throwable $error) {
                        throw $unbegun($error);
                    }
                }
            }
        } finally {
            $release();
        }
    }

    /**
     * `run` for a pool that follows several servers: each attempt has a connection of its own, the table of `SentAgain` says
     * what follows one that failed, and what became of a transaction whose `COMMIT` nobody answered is asked.
     *
     * @template T
     *
     * @param \Closure(): array{Connection, \Closure(): void} $open     a connection and the call that gives it back
     * @param callable(\Mnemic\Transaction): T                  $work
     * @param \Closure(\Throwable): \Throwable                  $unbegun records an attempt that sent no BEGIN as that BEGIN
     *
     * @return T
     */
    public static function follow(TransactionOptions $options, Attempts $attempts, \Closure $open, callable $work, ?CancelHandle $cancel, Waiter $waiter, \Closure $unbegun, Settling $settling): mixed
    {
        while (true) {
            try {
                [$connection, $release] = $open();
            } catch (\Throwable $error) {
                throw $unbegun($error);
            }
            // The age of the transaction, should anybody have to ask what became of it, runs from before its BEGIN.
            $since = new Since($waiter);
            try {
                $attempt = self::attempt($connection, null, $options, $work, $cancel, true);
            } finally {
                $release();
            }
            if ($attempt->succeeded) {
                /** @var T */
                return $attempt->value;
            }
            $next = $attempt->end === null || $cancel?->isCancelled() === true ? Next::Fail : $attempts->after($attempt->end, $attempt->error);
            if ($next->isAnother()) {
                continue;
            }
            if ($attempt->end === null || $next !== Next::Settle || $attempt->transaction === null) {
                if ($attempt->inDoubt) {
                    $settling->nobodyKnows();
                }
                throw $attempt->error;
            }
            switch ($settling->of($attempt->transaction, $since)) {
                case Settled::Return:
                    /** @var T */
                    return $attempt->value;
                case Settled::Changed:
                    $failure = self::ofNoEffect($attempt->error);
                    if (!$attempts->goOn(Next::Changed, $failure)) {
                        throw $failure;
                    }
                    break;
                default:
                    $settling->nobodyKnows();
                    throw $settling->isClosed()
                        ? TransactionOutcomeUnknownException::closing($attempt->transaction, self::ofNoEffect($attempt->error))
                        : self::inDoubt($attempt->error, $attempt->transaction);
            }
        }
    }

    /** What ended an attempt of which nothing took effect after all: not that nobody knows. */
    private static function ofNoEffect(\Throwable $error): \Throwable
    {
        return $error instanceof TransactionOutcomeUnknownException
            ? $error->getPrevious() ?? ServerException::of($error->getMessage(), $error->errorClass, $error->errorCode, $error->sessionState, false)
            : $error;
    }

    private static function inDoubt(\Throwable $error, Uuid $transaction): \Throwable
    {
        if ($error instanceof TransactionOutcomeUnknownException) {
            return $error;
        }
        $server = Failures::server($error);
        return $server === null && $error instanceof MnemicException
            ? TransactionOutcomeUnknownException::unanswered($transaction, $error)
            : new TransactionOutcomeUnknownException($error->getMessage(), $server->errorClass ?? ErrorClass::Internal, $server->errorCode ?? ServerException::COMMIT_OUTCOME_UNKNOWN, $transaction, $server?->sessionState, $error);
    }

    /**
     * @param callable(\Mnemic\Transaction): mixed $work
     */
    private static function attempt(Connection $connection, ?Lease $lease, TransactionOptions $options, callable $work, ?CancelHandle $cancel, bool $follows = false): Attempt
    {
        $begin = null;
        try {
            $transaction = $connection->beginOn($lease, $options->isolation, null, $cancel, $begin);
        } catch (\Throwable $error) {
            $ended = Failures::endedSession($error);
            return self::failed($error, $error, $ended, null, true, false)
                ->ending($ended && ($begin === null || !$begin->wasSent()) ? new AttemptEnd(EndKind::NotWritten) : AttemptEnd::ofTransaction($error, $ended, false), null);
        }
        $failure = null;
        $value = null;
        try {
            $value = $work($transaction);
        } catch (\Throwable $error) {
            $failure = $error;
        }
        $statement = $transaction->settle();
        if ($transaction->isEndedByWork()) {
            // What the work ended is done: no COMMIT follows, and nothing runs again, whatever failed after it.
            return $failure === null ? Attempt::succeeded($value) : Attempt::failed($failure, false, false, false, true);
        }
        $failure ??= $statement;
        if ($failure === null && $cancel?->isCancelled() === true) {
            $failure = new CancelledException('The transaction was cancelled, so it was not committed.', true);
        }
        if ($failure !== null) {
            [$decisive, $sessionEnded] = $statement !== null
                ? [$statement, Failures::endedSession($statement)]
                : [$failure, $transaction->reportsEnd($failure)];
            return self::failed($failure, $decisive, $sessionEnded, $transaction->rollbackIfHeld(), true, $transaction->cleanupFailed() || $transaction->isFinal())
                ->ending($statement !== null || $sessionEnded ? AttemptEnd::ofTransaction($decisive, $sessionEnded, false) : AttemptEnd::ofWork($decisive), $transaction->id());
        }
        try {
            // The work gave its lease back: the pool's reset rolled the transaction back.
            $transaction->refuseGivenBack();
        } catch (\Throwable $error) {
            return Attempt::failed($error, true, false, false, true);
        }
        $pending = null;
        try {
            $connection->run('COMMIT', [], null, null, null, true, $pending, own: true, commits: $transaction->id(), followedUp: $follows);
        } catch (\Throwable $error) {
            $sent = $pending !== null && $pending->wasSent();
            return self::failed($error, $error, Failures::endedSession($error), $transaction->rollbackIfHeld(), !Failures::mayHaveCommitted($error, $sent), false)
                ->ending(AttemptEnd::ofTransaction($error, false, $sent), $transaction->id(), $value);
        }
        return Attempt::succeeded($value);
    }

    /**
     * An attempt's failure once its `ROLLBACK` ran: one answered with an error stops the retries, and so do, as
     * `$final`, a `ROLLBACK_CLEANUP_FAILED` anywhere in the attempt and a statement its caller had cancelled, whatever
     * answered it.
     */
    private static function failed(\Throwable $failure, \Throwable $decisive, bool $sessionEnded, ?\Throwable $rollback, bool $committedNothing, bool $final): Attempt
    {
        if ($rollback !== null && Failures::answeredRollback($rollback)) {
            return Attempt::failed(new RollbackFailedException($failure, $rollback), $committedNothing, false, false, true);
        }
        if ($final || Failures::cleanupFailed($failure) || Failures::cleanupFailed($decisive)) {
            return Attempt::failed($failure, $committedNothing, false, false, true);
        }
        return Attempt::failed($failure, $committedNothing, Failures::retryable($decisive), $sessionEnded, false);
    }
}
