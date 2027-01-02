<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

use Mnemic\Exception\InvalidOperationException;
use Mnemic\Exception\MnemicException;
use Mnemic\Internal\Link;
use Mnemic\Internal\Pending;
use Mnemic\Model\Decoder;
use Mnemic\Protocol\ResultEnd;
use Mnemic\Protocol\Row;
use Mnemic\Protocol\Schema\ResultSchema;

/**
 * A statement's answer as it streams: its result schema, its rows, read once and lazily as the iteration asks for
 * them, and then its outcome.
 *
 * The rows are read from the connection as the application iterates, so a slow reader makes the server wait. Leaving
 * the iteration early, by `break`, by an exception or by `close`, cancels the rest of the answer, whose rows are
 * dropped and which must end within the cancellation grace, and `outcome` then reports what the server did, a
 * completed write's `RETURNING` as its outcome and a query's rows as a cancellation. `close` reads the answer to its
 * end before it returns; a loop left by `break` or an exception, which PHP ends in a generator's cleanup, reads
 * nothing there, since PHP 8.3 corrupts what it decodes in a generator's cleanup that a destructor runs: the waiter's
 * loop reads the rest, or, without one, whatever runs the connection next, `outcome` included, its grace starting
 * then. An error that ends the answer after some rows is thrown where the next row is read; the rows before it were
 * delivered. Rows dropped without being read to their end or closed are read to their end the same way and dropped,
 * their outcome lost; a pool's lease they hold goes back at once without a loop, the pool then closing the
 * connection. A statement answered without rows has no schema, no rows and its outcome at once.
 *
 * @implements \IteratorAggregate<int, Row>
 */
final class Rows implements \IteratorAggregate
{
    private bool $iterated = false;
    private bool $finished = false;
    private bool $closed = false;
    private ?Outcome $outcome = null;
    private ?\Throwable $failure = null;
    /** Whether a generator's cleanup or the destructor left the answer, and whether the waiter's loop took it. */
    private bool $left = false;
    private bool $deferred = false;
    /** What the cancel handle tells the connection while the answer is awaited. */
    private ?int $listener = null;

    /**
     * @internal
     *
     * @param ?\Closure(?\Throwable): void $settled what runs once the answer settled: the operation's end, a lease's return
     * @param ?\Closure(?\Throwable): void $holder what holds the connection for the rows, a pool's lease, which rows
     *                                              dropped unsettled without a loop to read them give back at once
     */
    public function __construct(
        private readonly Link $link,
        private readonly Pending $pending,
        private readonly ?float $deadline,
        private readonly ?CancelHandle $cancel,
        private ?\Closure $settled,
        private readonly ?\Closure $holder = null,
    ) {
        if ($pending->schema === null && $pending->isSettled()) {
            $this->finished = true;
            $this->settle();
        } elseif (!$pending->isSettled()) {
            $this->listener = $cancel?->subscribe(static fn() => $link->givenUp($pending));
        }
    }

    public function __destruct()
    {
        $this->listenNoMore();
        $report = $this->settled;
        if ($report === null) {
            return;
        }
        if ($this->pending->isSettled() || $this->leave(null)) {
            $this->settleQuietly();
            return;
        }
        // Whatever runs the connection next reads the rest and reports the outcome then; what holds the connection for
        // the rows, a pool's lease, goes back now, and the pool closes a connection given back with an answer pending.
        $this->settled = null;
        $this->pending->whenSettled = static function (Pending $pending) use ($report): void {
            try {
                $pending->outcome();
                $report(null);
            } catch (\Throwable $error) {
                $report($error);
            }
        };
        if ($this->holder !== null) {
            ($this->holder)(null);
        }
    }

    /** The result schema, or null for a statement answered without rows. */
    public function schema(): ?ResultSchema
    {
        return $this->pending->schema;
    }

    /**
     * The top-level column names, none without a schema.
     *
     * @return list<string>
     */
    public function columns(): array
    {
        return $this->pending->schema?->names() ?? [];
    }

    /**
     * The rows, as they arrive; read once.
     *
     * @return \Generator<int, Row>
     */
    public function getIterator(): \Generator
    {
        if ($this->iterated || $this->closed) {
            throw new InvalidOperationException('The rows are read once, and these were read or closed already.');
        }
        $this->iterated = true;
        return $this->stream();
    }

    /**
     * The rows decoded into a model as they arrive, refusing a row of another shape with a `ShapeException`, which
     * ends the iteration as leaving it early does; read once.
     *
     * @template M of object
     *
     * @param class-string<M> $model
     *
     * @return \Generator<int, M>
     */
    public function as(string $model): \Generator
    {
        $decoder = Decoder::of($model);
        foreach ($this as $position => $row) {
            yield $position => $decoder->fromRow($row);
        }
    }

    /**
     * Every row, read to the end.
     *
     * @return list<Row>
     */
    public function toList(): array
    {
        $rows = [];
        foreach ($this as $row) {
            $rows[] = $row;
        }
        return $rows;
    }

    /**
     * The statement's outcome, once the rows were read to their end or closed: an iteration stopped early reports a
     * completed write's outcome, and throws the cancellation of a query's rows.
     *
     * @throws MnemicException
     */
    public function outcome(): Outcome
    {
        if (!$this->finished && !$this->closed) {
            throw new InvalidOperationException('The rows have not been read to their end; read them, or close them, first.');
        }
        if (!$this->pending->isSettled()) {
            // A loop left early hands the rest of its answer to the waiter's loop, which may not have read it yet.
            $this->finish();
        }
        return $this->settle();
    }

    /**
     * Stop reading: a statement whose answer is still arriving is cancelled, the rest of its rows dropped, and its
     * answer read to its terminal frame within the cancellation grace.
     */
    public function close(): void
    {
        if ($this->closed) {
            return;
        }
        $this->closed = true;
        $this->iterated = true;
        $this->stop();
    }

    /** @return \Generator<int, Row> */
    private function stream(): \Generator
    {
        $complete = false;
        try {
            while (($row = $this->next()) !== null) {
                yield $row;
            }
            $complete = true;
        } finally {
            if (!$complete) {
                $this->closed = true;
                $this->leave(Pending::STOPPED);
                $this->settleQuietly();
            }
        }
    }

    private function next(): ?Row
    {
        $pending = $this->pending;
        $deliverable = static fn(): bool => $pending->cancelled === null
            || ($pending->terminal instanceof ResultEnd && $pending->terminal->statementOutcome);
        while (true) {
            // Once cancelled, rows are held until the terminal frame says whether they are a statement's outcome.
            if ($deliverable()) {
                $row = $this->link->takeRow($pending);
                if ($row !== null) {
                    return $row;
                }
            }
            if ($pending->isSettled()) {
                $this->finished = true;
                $this->settle();
                return null;
            }
            if ($pending->cancelled === null) {
                $why = $this->expired();
                if ($why !== null) {
                    $this->link->cancel($pending, $why);
                    continue;
                }
            }
            $this->link->await(
                static fn(): bool => $pending->isSettled() || ($deliverable() && !$pending->rows->isEmpty()),
                $pending->cancelled === null ? $this->deadline : $pending->graceDeadline,
                $pending->cancelled === null ? $this->cancel : null,
            );
        }
    }

    /** Why the statement must be cancelled now, its timeout or its handle, or null. */
    private function expired(): ?string
    {
        if ($this->cancel?->isCancelled() === true) {
            return Pending::HANDLE;
        }
        if ($this->deadline !== null && $this->link->waiter->now() >= $this->deadline) {
            return Pending::TIMEOUT;
        }
        return null;
    }

    private function stop(): void
    {
        $pending = $this->pending;
        try {
            if (!$pending->isSettled()) {
                // Nobody reads the rest of the rows, so they are dropped from here on, before the cancel's own write
                // reads what already arrived.
                $this->link->abandon($pending);
                $this->link->cancel($pending, Pending::STOPPED);
                $this->link->await(static fn(): bool => $pending->isSettled(), $pending->graceDeadline);
            }
        } catch (\Throwable) {
            $this->link->close();
        }
        $this->settleQuietly();
    }

    /**
     * Leave the answer from a generator's cleanup or a destructor, reading nothing there, since PHP 8.3 corrupts what
     * it decodes in a generator's cleanup that a destructor runs: its rows are dropped as they arrive, it is cancelled
     * when `$why` says why, and the rest is read by the waiter's loop, or, without one, by whatever runs the connection
     * next, `outcome` included, whose read reports the outcome; whether the loop took it.
     */
    private function leave(?string $why): bool
    {
        $pending = $this->pending;
        if ($this->left || $pending->isSettled()) {
            return $this->deferred;
        }
        $this->left = true;
        $this->link->leave($pending, $why);
        $rows = \WeakReference::create($this);
        $pending->whenSettled = static function () use ($rows): void {
            $rows->get()?->settleQuietly();
        };
        $this->deferred = $this->link->waiter->defer(fn() => $this->finish());
        return $this->deferred;
    }

    /** Read the rest of an answer nobody reads, dropping its rows, to its terminal frame within the grace, and settle. */
    private function finish(): void
    {
        $pending = $this->pending;
        try {
            if (!$pending->isSettled()) {
                $this->link->abandon($pending);
                $this->link->await(static fn(): bool => $pending->isSettled(), $pending->graceDeadline);
            }
        } catch (\Throwable) {
            $this->link->close();
        }
        $this->settleQuietly();
    }

    private function listenNoMore(): void
    {
        if ($this->listener !== null) {
            $this->cancel?->unsubscribe($this->listener);
            $this->listener = null;
        }
    }

    /** Settle where nobody can take a failure, which `outcome` reports. */
    private function settleQuietly(): void
    {
        if (!$this->pending->isSettled()) {
            return;
        }
        try {
            $this->settle();
        } catch (\Throwable) {
            // Kept for outcome(); the outcome of rows nobody read to their end is lost.
        }
    }

    private function settle(): Outcome
    {
        if ($this->outcome !== null) {
            return $this->outcome;
        }
        if ($this->failure !== null) {
            throw $this->failure;
        }
        try {
            $outcome = $this->pending->outcome();
        } catch (\Throwable $error) {
            $this->failure = $error;
            $this->report($error);
            throw $error;
        }
        $this->outcome = $outcome;
        $this->report(null);
        return $outcome;
    }

    private function report(?\Throwable $error): void
    {
        $this->listenNoMore();
        $settled = $this->settled;
        $this->settled = null;
        if ($settled !== null) {
            $settled($error);
        }
    }
}
