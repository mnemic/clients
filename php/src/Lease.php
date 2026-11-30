<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

use Mnemic\Exception\InvalidOperationException;
use Mnemic\Protocol\RequestOptions;

/**
 * A pool's connection leased to one holder until `release` gives it back, which a lease dropped unreleased does too.
 * It gives out no handle to its connection: it runs statements, transactions, transaction functions, batches and
 * subscriptions, pings and resets the connection, and reports the session's state, whether the session holds state the
 * pool resets, the database, the schema level and the server's release, so nothing of the connection outlives it.
 * Once released it refuses each of these, with an `InvalidOperationException`, since the connection may already be the
 * next holder's; `isReleased` and `isClosed`, whether it can run anything, still answer. A subscription made on it ends
 * when it is given back, since the pool resets the session. A transaction begun on it holds it, so the lease is dropped
 * with the transaction at the earliest, and the transactions, transaction functions and batches it ran end when it is
 * given back: they send nothing more, since the connection may already be the next holder's, refusing what they would
 * send next and leaving their `ROLLBACK` to the pool's reset.
 */
final class Lease implements Session
{
    private bool $released = false;

    /** @internal */
    public function __construct(
        private readonly Pool $pool,
        private readonly Connection $connection,
    ) {}

    public function __destruct()
    {
        $this->release();
    }

    /** Give the connection back to the pool; releasing twice does nothing more. */
    public function release(): void
    {
        if ($this->released) {
            return;
        }
        $this->released = true;
        $this->pool->giveBack($this->connection);
    }

    public function isReleased(): bool
    {
        return $this->released;
    }

    /**
     * The refusal of a call on a lease given back, a transaction or a batch it made included.
     *
     * @internal
     */
    public static function releasedError(): InvalidOperationException
    {
        return new InvalidOperationException('The lease was released; its connection belongs to the pool again.');
    }

    public function execute(string|Statement $statement, array $parameters = [], ?RequestOptions $options = null, ?float $timeout = null, ?CancelHandle $cancel = null): Outcome
    {
        return $this->leased($statement)->execute($statement, $parameters, $options, $timeout, $cancel);
    }

    public function query(string|Statement $statement, array $parameters = [], ?RequestOptions $options = null, ?float $timeout = null, ?CancelHandle $cancel = null): Rows
    {
        return $this->leased($statement)->query($statement, $parameters, $options, $timeout, $cancel);
    }

    /** Begin a transaction on the leased connection, which holds the lease and ends when the lease is given back. */
    public function begin(?Isolation $isolation = null, ?float $timeout = null, ?CancelHandle $cancel = null): Transaction
    {
        return $this->leased(Isolation::beginText($isolation))->beginOn($this, $isolation, $timeout, $cancel);
    }

    /**
     * Run a transaction on the leased connection, every attempt on it; see `Connection::runTransaction`. Given back while
     * `$work` runs, the lease ends the transaction: its statements and its `COMMIT` are refused, no `ROLLBACK` is sent,
     * and no attempt runs again.
     */
    public function runTransaction(callable $work, ?TransactionOptions $options = null, ?CancelHandle $cancel = null): mixed
    {
        return $this->leased(Isolation::beginText($options?->isolation))->runTransactionOn($this, $work, $options, $cancel);
    }

    /** Run a batch on the leased connection; given back while it runs, the lease refuses what it would send next. */
    public function batch(array $statements, ?Isolation $isolation = null, ?float $timeout = null, ?CancelHandle $cancel = null): array
    {
        if ($this->released) {
            $texts = array_map(static fn(string|Statement $statement): string => \is_string($statement) ? $statement : $statement->text, $statements);
            throw $this->connection->refuseBatch($texts, self::releasedError());
        }
        return $this->connection->batchOn($this, $statements, $isolation, $timeout, $cancel);
    }

    public function subscribe(string|Statement $statement, array $parameters = [], ?float $timeout = null, ?CancelHandle $cancel = null): Subscription
    {
        return $this->leased($statement)->subscribe($statement, $parameters, $timeout, $cancel);
    }

    public function ping(?float $timeout = null): float
    {
        return $this->leased(null)->ping($timeout);
    }

    public function reset(?float $timeout = null): void
    {
        $this->leased(null)->reset($timeout);
    }

    /** What the leased connection's session held after its last answer; refused once the lease is released. */
    public function sessionState(): SessionState
    {
        return $this->leased(null)->sessionState();
    }

    /**
     * Whether an answer since the session's Connect or last reset reported state, which the pool resets when the lease
     * is given back; refused once it was.
     */
    public function holdsSessionState(): bool
    {
        return $this->leased(null)->holdsSessionState();
    }

    /**
     * The database the leased connection is bound to, blank on a server-level one; refused once the lease is
     * released.
     */
    public function database(): string
    {
        return $this->leased(null)->database();
    }

    /** The leased connection's schema level; refused once the lease is released. */
    public function schemaLevel(): int
    {
        return $this->leased(null)->schemaLevel();
    }

    /** The leased connection's server release, for diagnostics only; refused once the lease is released. */
    public function serverVersion(): ?string
    {
        return $this->leased(null)->serverVersion();
    }

    /**
     * Whether the lease can run nothing more: it was released, or its connection was closed, failed or had its session
     * ended by the server meanwhile; a released lease still answers it.
     */
    public function isClosed(): bool
    {
        return $this->released || $this->connection->isEnded();
    }

    private function leased(string|Statement|null $statement): Connection
    {
        if (!$this->released) {
            return $this->connection;
        }
        $error = self::releasedError();
        if ($statement === null) {
            throw $error;
        }
        throw $this->connection->refuse(\is_string($statement) ? $statement : $statement->text, $error);
    }
}
