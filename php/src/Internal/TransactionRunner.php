<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal;

use Mnemic\CancelHandle;
use Mnemic\Connection;
use Mnemic\Exception\CancelledException;
use Mnemic\Exception\ConnectionException;
use Mnemic\Exception\ProtocolException;
use Mnemic\Exception\RollbackFailedException;
use Mnemic\Exception\ServerException;
use Mnemic\Exception\TransactionOutcomeUnknownException;
use Mnemic\Lease;
use Mnemic\TransactionOptions;
use Mnemic\Transport\Waiter;

/**
 * A transaction function's attempts, as the failure that decides each says (the conventions' retrying transactions).
 *
 * That failure is the first failure of a statement the attempt wrote, whatever the work threw; without one, the
 * failure that ended the attempt, its `BEGIN`'s, the work's own or its `COMMIT`'s. An error of a retryable class runs
 * the attempt again on the same connection, or on another once that connection ended; the end of the session before
 * `COMMIT` was written runs it again on another connection; nothing runs again after any other failure, after a
 * `COMMIT` written and not answered or answered with an unknown outcome, after a `ROLLBACK_CLEANUP_FAILED` from any statement of the attempt, or after a
 * written `ROLLBACK` that failed, which is thrown joined with the attempt's failure. Another connection is the next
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
     *
     * @return T
     */
    public static function run(TransactionOptions $options, bool $reconnects, \Closure $open, callable $work, ?CancelHandle $cancel, Waiter $waiter, \Closure $unbegun, ?Lease $lease = null): mixed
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
                $waiter->wait(null, 0, $waiter->now() + $options->retry->delay($number), $cancel);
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
     * @param callable(\Mnemic\Transaction): mixed $work
     */
    private static function attempt(Connection $connection, ?Lease $lease, TransactionOptions $options, callable $work, ?CancelHandle $cancel): Attempt
    {
        try {
            $transaction = $connection->beginOn($lease, $options->isolation, null, $cancel);
        } catch (\Throwable $error) {
            return self::failed($error, $error, Failures::endedSession($error), null, true, false);
        }
        $failure = null;
        $value = null;
        try {
            $value = $work($transaction);
        } catch (\Throwable $error) {
            $failure = $error;
        }
        $statement = $transaction->settle();
        $failure ??= $statement;
        if ($failure === null && $cancel?->isCancelled() === true) {
            $failure = new CancelledException('The transaction was cancelled, so it was not committed.', true);
        }
        if ($failure !== null) {
            [$decisive, $sessionEnded] = $statement !== null
                ? [$statement, Failures::endedSession($statement)]
                : [$failure, $transaction->reportsEnd($failure)];
            return self::failed($failure, $decisive, $sessionEnded, $transaction->rollbackIfHeld(), true, $transaction->cleanupFailed() || $transaction->isFinal());
        }
        try {
            // The work gave its lease back: the pool's reset rolled the transaction back.
            $transaction->refuseGivenBack();
        } catch (\Throwable $error) {
            return Attempt::failed($error, true, false, false, true);
        }
        $pending = null;
        try {
            $connection->run('COMMIT', [], null, null, null, true, $pending, own: true, commits: $transaction->id());
        } catch (\Throwable $error) {
            $sent = $pending !== null && $pending->wasSent();
            return self::failed($error, $error, Failures::endedSession($error), $transaction->rollbackIfHeld(), !self::mayHaveCommitted($error, $sent), false);
        }
        return Attempt::succeeded($value);
    }

    /**
     * An attempt's failure once its `ROLLBACK` ran: a written `ROLLBACK` that failed stops the retries, and so do, as
     * `$final`, a `ROLLBACK_CLEANUP_FAILED` anywhere in the attempt and a statement its caller had cancelled, whatever
     * answered it.
     */
    private static function failed(\Throwable $failure, \Throwable $decisive, bool $sessionEnded, ?\Throwable $rollback, bool $committedNothing, bool $final): Attempt
    {
        if ($rollback !== null) {
            return Attempt::failed(new RollbackFailedException($failure, $rollback), $committedNothing, false, false, true);
        }
        if ($final || Failures::cleanupFailed($failure) || Failures::cleanupFailed($decisive)) {
            return Attempt::failed($failure, $committedNothing, false, false, true);
        }
        return Attempt::failed($failure, $committedNothing, Failures::retryable($decisive), $sessionEnded, false);
    }

    /**
     * Whether a failed `COMMIT` may have committed: one written whose answer never came, and one whose answer says that
     * its outcome is unknown. Any other Error answering it, a SessionTerminated or SessionEnded notice failing it, which fails only requests the session never started, a cancellation the
     * server reported and a `COMMIT` never written committed nothing.
     */
    private static function mayHaveCommitted(\Throwable $error, bool $sent): bool
    {
        return match (true) {
            $error instanceof TransactionOutcomeUnknownException => true,
            !$sent, $error instanceof CancelledException, $error instanceof ServerException => false,
            $error instanceof ConnectionException, $error instanceof ProtocolException => true,
            default => true,
        };
    }
}
