<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

use Mnemic\Exception\InvalidOperationException;
use Mnemic\Exception\MnemicException;
use Mnemic\Exception\RollbackFailedException;
use Mnemic\Internal\Failures;
use Mnemic\Internal\Pending;
use Mnemic\Mql\Scanner;
use Mnemic\Protocol\MqlOk;
use Mnemic\Protocol\RequestOptions;
use Mnemic\Protocol\ResultEnd;

/**
 * One transaction's statements on the connection it runs on: they are sent only behind its successful
 * `BEGIN TRANSACTION`, and `COMMIT` only once every one of them succeeded, so a statement that failed, even one the
 * application caught, makes `commit` roll back and throw that failure. Rows of a query still unread at `commit` stay
 * readable after it. A transaction that ended refuses statements; `rollback` after its end does nothing, so a
 * `finally` may always call it, and a transaction dropped while open is rolled back, by a `ROLLBACK` written as it is
 * dropped, whose answer whatever runs the connection next reads, one that fails closing the connection before any
 * answer behind it is delivered, since a destructor reads nothing. A transaction begun on a lease
 * holds the lease and ends when the lease is given back, whose pool's reset rolls it back: it refuses its statements
 * and its `COMMIT` then, and sends no `ROLLBACK`, dropped or not, since the connection may already be the next
 * holder's.
 */
final class Transaction
{
    /** The first failure of a statement the transaction wrote to the stream, by its request identifier. */
    private ?\Throwable $failure = null;
    private int $failureId = \PHP_INT_MAX;
    /**
     * Whether nothing may run the attempt again: the caller had cancelled the statement whose failure is `$failure`,
     * whatever answered it, or nothing at all; or that statement is a `COMMIT` of the work's own, written and never
     * answered, which may have committed; or a `ROLLBACK` the work sent failed.
     */
    private bool $final = false;
    /** The first statement that succeeded and left the session without the transaction, by its request identifier. */
    private int $endedId = \PHP_INT_MAX;
    private bool $cleanup = false;
    /** @var list<\Throwable> the failures of statements refused unwritten because the connection had ended */
    private array $ends = [];
    /** @var list<Pending> */
    private array $queries = [];
    private bool $ended = false;

    /** @internal */
    public function __construct(
        private readonly Connection $connection,
        private readonly ?Uuid $id,
        private readonly ?Lease $lease = null,
    ) {}

    public function __destruct()
    {
        if ($this->ended) {
            return;
        }
        $this->ended = true;
        if ($this->givenBack()) {
            return;
        }
        // A transaction nobody ended is rolled back by a ROLLBACK written here, whose answer whatever runs the
        // connection next reads, since a destructor reads nothing; one that fails closes the connection.
        $this->connection->leaveRollback();
    }

    /** The transaction's identifier, which `JOIN TRANSACTION` names. */
    public function id(): ?Uuid
    {
        return $this->id;
    }

    /** Whether the transaction is open: neither committed nor rolled back, nor ended with the lease it was begun on. */
    public function isActive(): bool
    {
        return !$this->ended && !$this->givenBack();
    }

    /**
     * Whether the lease the transaction was begun on was given back: the pool's reset rolled the transaction back, and
     * the connection may already be the next holder's.
     */
    private function givenBack(): bool
    {
        return $this->lease?->isReleased() === true;
    }

    /**
     * End a failed transaction with `ROLLBACK` while the session holds it, as the connection's `rollbackIfHeld`; of a
     * lease given back, whose pool's reset rolled it back, send nothing.
     *
     * @internal
     */
    public function rollbackIfHeld(): ?\Throwable
    {
        return $this->givenBack() ? null : $this->connection->rollbackIfHeld();
    }

    /**
     * Refuse the `COMMIT` of a transaction whose lease was given back, before it is sent, which ends the transaction.
     *
     * @internal
     */
    public function refuseGivenBack(): void
    {
        if ($this->givenBack()) {
            $this->ended = true;
            throw $this->connection->refuse('COMMIT', Lease::releasedError());
        }
    }

    /**
     * Run a statement of the transaction.
     *
     * @param array<array-key, mixed> $parameters
     *
     * @throws MnemicException
     */
    public function execute(string|Statement $statement, array $parameters = [], ?RequestOptions $options = null, ?float $timeout = null, ?CancelHandle $cancel = null): Outcome
    {
        $this->open($statement);
        $pending = null;
        try {
            $outcome = $this->connection->run($statement, $parameters, $options, $timeout, $cancel, true, $pending, own: $this->endedId === \PHP_INT_MAX);
            $this->succeeded($pending);
            return $outcome;
        } catch (\Throwable $error) {
            $this->record($error, $pending);
            throw $error;
        }
    }

    /**
     * Run a statement of the transaction and stream its rows.
     *
     * @param array<array-key, mixed> $parameters
     *
     * @throws MnemicException
     */
    public function query(string|Statement $statement, array $parameters = [], ?RequestOptions $options = null, ?float $timeout = null, ?CancelHandle $cancel = null): Rows
    {
        $this->open($statement);
        $pending = null;
        try {
            $rows = $this->connection->rows($statement, $parameters, $options, $timeout, $cancel, $pending, own: $this->endedId === \PHP_INT_MAX);
        } catch (\Throwable $error) {
            $this->record($error, $pending);
            throw $error;
        }
        if ($pending !== null) {
            $this->queries[] = $pending;
        }
        return $rows;
    }

    /**
     * Send `COMMIT` once every statement answered successfully; after a failed statement roll back instead and throw
     * that failure. When statements of the transaction ended it and began another, the `COMMIT` is that one's, and an outcome
     * that is unknown names it. An Error answering `COMMIT` committed nothing, but a `TransactionOutcomeUnknownException`, which
     * says that nobody can tell. A `ROLLBACK` written after either failure that
     * fails too closes the connection, whose end rolls the session back, and the failure is thrown in a
     * `RollbackFailedException` with the rollback's, which answers with the failure's class and code.
     *
     * @throws MnemicException
     */
    public function commit(?float $timeout = null): Outcome
    {
        if ($this->ended) {
            throw $this->connection->refuse('COMMIT', new InvalidOperationException('The transaction ended; its handle runs no statement.'));
        }
        $this->refuseGivenBack();
        $failure = $this->settle();
        if ($failure !== null) {
            throw $this->rolledBackAfter($failure);
        }
        $pending = null;
        $committed = $this->connection->link()->heldTransaction();
        try {
            $outcome = $this->connection->run('COMMIT', [], null, $timeout, null, true, $pending, own: true, commits: $committed);
            $this->succeeded($pending);
            return $outcome;
        } catch (\Throwable $error) {
            $this->record($error, $pending);
            throw self::with($error, $this->rollbackBehindCommit($committed));
        }
    }

    /**
     * Roll back what the session still holds after `$failure`, and return what to throw: the failure, or, when a
     * `ROLLBACK` was written and failed, both.
     */
    private function rolledBackAfter(\Throwable $failure): \Throwable
    {
        return self::with($failure, $this->rollbackIfHeld());
    }

    private static function with(\Throwable $failure, ?\Throwable $rollback): \Throwable
    {
        return $rollback === null ? $failure : new RollbackFailedException($failure, $rollback);
    }

    /**
     * The same as `rollbackIfHeld` once a `COMMIT` sent into `$committed` failed. It may have ended that transaction, and
     * what the session holds then is what another caller of the connection began behind it, which stays.
     *
     * @internal
     */
    public function rollbackBehindCommit(?Uuid $committed): ?\Throwable
    {
        $held = $this->connection->link()->heldTransaction();
        return $held !== null && ($committed === null || !$held->equals($committed)) ? null : $this->rollbackIfHeld();
    }

    /**
     * End the transaction with `ROLLBACK` while the session holds it; nothing once it ended. A `ROLLBACK` written and
     * failed closes the connection, whose end rolls the session back, and is thrown.
     *
     * @throws MnemicException
     */
    public function rollback(): void
    {
        if ($this->ended) {
            return;
        }
        if ($this->givenBack()) {
            $this->ended = true;
            return;
        }
        $this->settle();
        $pending = null;
        $error = $this->connection->rollbackIfHeld($pending);
        $this->succeeded($pending);
        if ($error !== null) {
            $this->final = true;
            throw $error;
        }
    }

    /**
     * Keep what the failure of a statement says about the transaction. The first failure of a statement written to
     * the stream decides it, first by the order they were written, which their request identifiers follow: an error
     * the server answered, a `Cancellation` error included, or the connection's end under it, a SessionTerminated
     * notice that failed it included. A statement never written aborted nothing: refused for what it holds it is
     * nothing here, and refused because the connection had ended it reports that end. Rows the server ended as a
     * prefix of a cancelled query failed nothing in the session.
     *
     * @internal
     */
    public function record(\Throwable $error, ?Pending $pending): void
    {
        if (Failures::cleanupFailed($error)) {
            $this->cleanup = true;
        }
        if ($pending === null || !$pending->wasSent()) {
            if (Failures::endedSession($error)) {
                $this->ends[] = $error;
            }
            return;
        }
        if ($error instanceof Exception\CancelledException && $error->server === null) {
            return;
        }
        if ($this->failure === null || $pending->id < $this->failureId) {
            $this->failure = $error;
            $this->failureId = $pending->id;
            $this->final = $pending->cancelled !== null
                || (strcasecmp(Scanner::leadingWord($pending->text ?? '') ?? '', 'COMMIT') === 0 && Failures::mayHaveCommitted($error, true));
        }
    }

    /**
     * End the handle: wait for every query it started to answer, its unread rows kept readable, and return the first
     * failure of a statement it sent.
     *
     * @internal
     */
    public function settle(): ?\Throwable
    {
        $this->ended = true;
        $queries = $this->queries;
        $this->queries = [];
        foreach ($queries as $pending) {
            $this->connection->link()->await(static fn(): bool => $pending->isSettled());
            try {
                $pending->outcome();
                $this->succeeded($pending);
            } catch (\Throwable $error) {
                $this->record($error, $pending);
            }
        }
        return $this->failure;
    }

    /**
     * Whether a failure the work threw is, or carries, the failure of a statement refused because the connection had
     * ended, which then decides as that end.
     *
     * @internal
     */
    public function reportsEnd(\Throwable $error): bool
    {
        for ($cause = $error; $cause !== null; $cause = $cause->getPrevious()) {
            if (\in_array($cause, $this->ends, true)) {
                return true;
            }
        }
        return false;
    }

    /** Note a statement that succeeded: whether it left the session without the transaction. */
    private function succeeded(?Pending $pending): void
    {
        $terminal = $pending?->terminal;
        if (($terminal instanceof MqlOk || $terminal instanceof ResultEnd) && !$terminal->sessionState->holdsTransaction()) {
            $this->endedId = min($this->endedId, $pending->id);
        }
    }

    /**
     * @internal whether the work ended the transaction itself, by a `COMMIT` or a `ROLLBACK` it sent, through the handle or
     * as a statement, before any statement failed: a failed one makes the transaction abort-only, so what ends it after
     * that rolled it back, and the failure decides
     */
    public function isEndedByWork(): bool
    {
        return $this->endedId < $this->failureId;
    }

    /** @internal whether nothing may run the attempt again, whatever class its failure is of */
    public function isFinal(): bool
    {
        return $this->final;
    }

    /** @internal whether a statement of the transaction failed with `ROLLBACK_CLEANUP_FAILED` */
    public function cleanupFailed(): bool
    {
        return $this->cleanup;
    }

    private function open(string|Statement $statement): void
    {
        if ($this->ended) {
            throw $this->connection->refuse(
                $statement instanceof Statement ? $statement->text : $statement,
                new InvalidOperationException('The transaction ended; its handle runs no statement.'),
            );
        }
        if ($this->givenBack()) {
            throw $this->connection->refuse($statement instanceof Statement ? $statement->text : $statement, Lease::releasedError());
        }
    }
}
