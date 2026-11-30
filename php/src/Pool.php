<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

use Mnemic\Exception\CancelledException;
use Mnemic\Exception\InvalidOperationException;
use Mnemic\Exception\MnemicException;
use Mnemic\Exception\PoolExhaustedException;
use Mnemic\Internal\Pending;
use Mnemic\Internal\PoolWait;
use Mnemic\Internal\Socket;
use Mnemic\Internal\TlsTrust;
use Mnemic\Internal\TransactionRunner;
use Mnemic\Protocol\RequestOptions;
use Mnemic\Protocol\ResetOk;
use Mnemic\Protocol\Text;
use Mnemic\Telemetry\Operation;
use Mnemic\Telemetry\PoolInfo;
use Mnemic\Telemetry\PoolTelemetry;

/**
 * Connections of one URL and one set of options, each leased to one holder at a time with the conventions' lease
 * guarantees: a connection whose answers reported session state since its last Connect or reset comes back only
 * through a ResetSession that succeeded in time; one given back while a request on it awaits its terminal frame is
 * closed; a reused one is probed with a Ping unless the server spoke within the bypass; one that faulted, whose
 * session or stream ended or whose request identifiers ran out is never leased again. Giving a lease back reads
 * nothing, since a lease dropped in a destructor gives it back: the ResetSession is written then, and the pool reads
 * its answer, on the loop at once under a waiter that runs one and otherwise as it next leases a connection, before
 * the connection is leased again.
 *
 * The pool lives in its process. Under PHP-FPM, a process per request, it lives one request and opens its connections
 * as the request needs them; a long-running worker, such as FrankenPHP's, RoadRunner's, a queue consumer or an event
 * loop, keeps it and reuses its connections across requests. Idle connections close after the idle timeout, checked
 * as the pool is used and, on a waiter with timers, every eviction interval. An acquire that finds every connection
 * leased waits in arrival order for one to come back under a waiter that runs other fibers, and fails at once under
 * one that runs none, which nothing could give a connection back meanwhile.
 */
final class Pool
{
    /** @var list<array{Connection, float}> idle connections, the most recently given back last */
    private array $idle = [];
    /** @var \SplObjectStorage<Connection, float> leased connections, and when each was leased */
    private readonly \SplObjectStorage $leased;
    private int $opening = 0;
    /** @var \SplObjectStorage<Connection, Pending> connections given back with session state, and the reset each waits for */
    private readonly \SplObjectStorage $resetting;
    /** @var list<PoolWait> */
    private array $waiters = [];
    /** @var \SplObjectStorage<Lease, Subscription> */
    private readonly \SplObjectStorage $subscriptions;
    private bool $closed = false;
    private float $evicted;
    private ?string $evictionTimer = null;
    private readonly ?PoolTelemetry $telemetry;
    private readonly ConnectionUrl $url;
    private readonly PoolOptions $options;
    private readonly object $drained;

    /**
     * A pool of a URL's connections; it opens nothing until an acquire needs a connection, and refuses at once the TLS
     * options its connections would refuse beside the URL.
     */
    public function __construct(#[\SensitiveParameter] string|ConnectionUrl $url, ?PoolOptions $options = null)
    {
        $this->url = \is_string($url) ? ConnectionUrl::parse($url) : $url;
        $this->options = $options ?? new PoolOptions();
        TlsTrust::resolve($this->url, $this->options->connection->tls);
        $this->leased = new \SplObjectStorage();
        $this->resetting = new \SplObjectStorage();
        $this->subscriptions = new \SplObjectStorage();
        $this->drained = new \stdClass();
        $waiter = $this->options->connection->waiter;
        $this->evicted = $waiter->now();
        $pool = \WeakReference::create($this);
        $this->evictionTimer = $waiter->repeat($this->options->evictionInterval, static function () use ($pool): void {
            $pool->get()?->evict();
        });
        $this->telemetry = $this->options->connection->telemetry?->pool(
            new PoolInfo($this->name(), $this->namespace(), $this->url->host, $this->url->port),
            fn(): PoolStats => $this->stats(),
        );
    }

    public function __destruct()
    {
        if ($this->evictionTimer !== null) {
            $this->options->connection->waiter->cancelRepeat($this->evictionTimer);
        }
    }

    /** A snapshot of the pool's connections. */
    public function stats(): PoolStats
    {
        return new PoolStats(\count($this->idle), \count($this->leased), $this->opening, \count($this->resetting), \count($this->waiters), $this->options->maxConnections);
    }

    /**
     * Lease a connection to the caller alone until it releases the lease: an idle one, the most recently given back
     * first, probed unless the server spoke recently, or a new one while the pool has room; otherwise wait, in arrival order, up to `$timeout` seconds, the
     * acquire timeout by default, and then fail with a `PoolExhaustedException`.
     *
     * @throws MnemicException
     */
    public function acquire(?float $timeout = null, ?CancelHandle $cancel = null): Lease
    {
        return $this->lease($timeout, $cancel)[0];
    }

    /**
     * Run a statement on a leased connection and give it back.
     *
     * @param array<array-key, mixed> $parameters
     *
     * @throws MnemicException
     */
    public function execute(string|Statement $statement, array $parameters = [], ?RequestOptions $options = null, ?float $timeout = null, ?CancelHandle $cancel = null): Outcome
    {
        [$lease] = $this->leaseFor($statement, $cancel);
        try {
            return $lease->execute($statement, $parameters, $options, $timeout, $cancel);
        } finally {
            $lease->release();
        }
    }

    /**
     * Run a statement on a leased connection and stream its rows; the connection goes back to the pool once the
     * answer ended, read to its end, closed or dropped.
     *
     * @param array<array-key, mixed> $parameters
     *
     * @throws MnemicException
     */
    public function query(string|Statement $statement, array $parameters = [], ?RequestOptions $options = null, ?float $timeout = null, ?CancelHandle $cancel = null): Rows
    {
        [$lease, $connection] = $this->leaseFor($statement, $cancel);
        try {
            $pending = null;
            return $connection->rows($statement, $parameters, $options, $timeout, $cancel, $pending, static function () use ($lease): void {
                $lease->release();
            });
        } catch (\Throwable $error) {
            $lease->release();
            throw $error;
        }
    }

    /**
     * Run `$work` inside one transaction on a leased connection and commit it, running it again as the failure that
     * decides each attempt says: after one of a retryable class on the same lease, or on a fresh lease once its
     * connection ended, and on a fresh lease after the session's end before `COMMIT` was written.
     *
     * @template T
     *
     * @param callable(Transaction): T $work
     *
     * @return T
     *
     * @throws \Throwable
     */
    public function runTransaction(callable $work, ?TransactionOptions $options = null, ?CancelHandle $cancel = null): mixed
    {
        $options ??= new TransactionOptions();
        $begin = Isolation::beginText($options->isolation);
        return TransactionRunner::run(
            $options,
            true,
            function () use ($cancel): array {
                [$lease, $connection] = $this->lease(null, $cancel);
                return [$connection, static function () use ($lease): void {
                    $lease->release();
                }];
            },
            $work,
            $cancel,
            $this->options->connection->waiter,
            fn(\Throwable $error): \Throwable => $this->failedOperation(Operation::statement($this->namespace(), $this->url->host, $this->url->port, $begin), $error),
        );
    }

    /**
     * Run statements as one atomic batch on a leased connection; see `Session::batch`. An empty batch leases nothing.
     *
     * @param list<string|Statement> $statements
     *
     * @return list<Outcome>
     *
     * @throws MnemicException
     */
    public function batch(array $statements, ?Isolation $isolation = null, ?float $timeout = null, ?CancelHandle $cancel = null): array
    {
        $texts = array_map(static fn(string|Statement $statement): string => \is_string($statement) ? $statement : $statement->text, $statements);
        if ($statements === []) {
            $this->failedOperation(Operation::batch($this->namespace(), $this->url->host, $this->url->port, $texts), null);
            return [];
        }
        try {
            $lease = $this->acquire(null, $cancel);
        } catch (\Throwable $error) {
            throw $this->failedOperation(Operation::batch($this->namespace(), $this->url->host, $this->url->port, $texts), $error);
        }
        try {
            return $lease->batch($statements, $isolation, $timeout, $cancel);
        } finally {
            $lease->release();
        }
    }

    /**
     * Run a `SUBSCRIBE` statement on a connection leased for the subscription's life: the connection stays out of the
     * pool and goes back to it, reset, once the subscription ended. Any other statement is refused before a
     * connection is leased. Closing the pool ends its subscriptions quietly.
     *
     * @param array<array-key, mixed> $parameters
     *
     * @throws MnemicException
     */
    public function subscribe(string|Statement $statement, array $parameters = [], ?float $timeout = null, ?CancelHandle $cancel = null): Subscription
    {
        $text = \is_string($statement) ? $statement : $statement->text;
        Connection::checkSubscribe($text, fn(\Throwable $error): \Throwable => $this->failedOperation(Operation::statement($this->namespace(), $this->url->host, $this->url->port, $text), $error));
        [$lease] = $this->leaseFor($statement, $cancel);
        try {
            $subscription = $lease->subscribe($statement, $parameters, $timeout, $cancel);
        } catch (\Throwable $error) {
            $lease->release();
            throw $error;
        }
        $this->subscriptions[$lease] = $subscription;
        $subscription->endWithLease();
        $subscription->whenEnded(function () use ($lease): void {
            unset($this->subscriptions[$lease]);
            $lease->release();
        });
        return $subscription;
    }

    /**
     * Close the pool: waiting acquires fail, idle connections close, the pool's subscriptions end quietly, and once
     * every lease came back, or the close timeout passed under a waiter that runs other fibers, every connection still
     * leased closes too.
     */
    public function close(): void
    {
        if ($this->closed) {
            return;
        }
        $this->closed = true;
        $waiter = $this->options->connection->waiter;
        if ($this->evictionTimer !== null) {
            $waiter->cancelRepeat($this->evictionTimer);
            $this->evictionTimer = null;
        }
        $waiters = $this->waiters;
        $this->waiters = [];
        foreach ($waiters as $wait) {
            $wait->error = new InvalidOperationException('The pool is closed.');
            $waiter->notify($wait);
        }
        foreach ($this->idle as [$connection]) {
            $connection->close();
        }
        $this->idle = [];
        foreach ($this->returningConnections() as [$connection]) {
            $connection->close();
        }
        $leases = [];
        foreach ($this->subscriptions as $lease) {
            $leases[] = $lease;
        }
        foreach ($leases as $lease) {
            $lease->release();
        }
        if ($waiter->isConcurrent()) {
            $deadline = $waiter->now() + $this->options->closeTimeout;
            while ((\count($this->leased) + $this->opening + \count($this->resetting)) > 0 && $waiter->now() < $deadline) {
                try {
                    $waiter->wait(null, 0, $deadline, null, $this->drained);
                } catch (\FiberError) {
                    // A destructor on PHP 8.3, where no fiber may switch, so none could give a lease back meanwhile.
                    break;
                }
            }
        }
        foreach ($this->leased as $connection) {
            $connection->close();
        }
        $this->telemetry?->close();
    }

    /**
     * Take a leased connection back, reading nothing, since a lease dropped in a destructor gives it back: one that
     * cannot serve again, or on which a request still awaits its answer, is closed; one whose session holds state comes
     * back through a ResetSession written now, whose answer the pool reads before it leases the connection again.
     *
     * @internal
     */
    public function giveBack(Connection $connection): void
    {
        if (!isset($this->leased[$connection])) {
            return;
        }
        $waiter = $this->options->connection->waiter;
        $since = $this->leased[$connection];
        unset($this->leased[$connection]);
        $this->telemetry?->used($waiter->now() - $since);
        if ($this->closed || !$this->reusable($connection) || $connection->link()->isBusy()) {
            $connection->close();
        } elseif ($connection->link()->core->isSessionDirty()) {
            $this->resetOnReturn($connection);
        } else {
            $this->idle[] = [$connection, $waiter->now()];
        }
        $this->serve();
        $waiter->notify($this->drained);
    }

    /**
     * Close idle connections past the idle timeout, and those whose session ended while they sat idle.
     *
     * @internal
     */
    public function evict(): void
    {
        $waiter = $this->options->connection->waiter;
        $now = $waiter->now();
        $this->evicted = $now;
        $kept = [];
        foreach ($this->idle as [$connection, $since]) {
            $expired = $this->options->idleTimeout > 0 && $now - $since >= $this->options->idleTimeout;
            if ($expired || !$this->reusable($connection)) {
                $connection->close();
                continue;
            }
            $kept[] = [$connection, $since];
        }
        $this->idle = $kept;
        $this->serve();
    }

    /**
     * A lease and its connection, which the pool alone keeps beside the lease, for its own calls on it.
     *
     * @return array{Lease, Connection}
     */
    private function lease(?float $timeout, ?CancelHandle $cancel): array
    {
        $waiter = $this->options->connection->waiter;
        $started = $waiter->now();
        $deadline = $started + ($timeout ?? $this->options->acquireTimeout);
        $first = true;
        while (true) {
            try {
                [$connection, $fresh] = $this->take($started, $deadline, $cancel, $first);
            } catch (PoolExhaustedException $error) {
                $this->telemetry?->timedOut();
                throw $error;
            }
            $first = false;
            if ($fresh || $this->healthy($connection)) {
                $this->leased[$connection] = $waiter->now();
                $this->telemetry?->waited($waiter->now() - $started);
                return [new Lease($this, $connection), $connection];
            }
            unset($this->leased[$connection]);
            $connection->close();
            $this->serve();
        }
    }

    /**
     * A reserved connection, an idle one or room to open one, or a place in the queue: acquires queued earlier come
     * first, so a new one takes no idle connection, and opens none, ahead of them.
     *
     * @return array{Connection, bool} the connection, and whether it was opened for this acquire
     */
    private function take(float $started, float $deadline, ?CancelHandle $cancel, bool $first): array
    {
        $waiter = $this->options->connection->waiter;
        $this->readResets();
        if ($waiter->now() - $this->evicted >= $this->options->evictionInterval) {
            $this->evict();
        }
        if ($this->closed) {
            throw new InvalidOperationException('The pool is closed.');
        }
        if ($cancel?->isCancelled() === true) {
            throw new CancelledException('The acquire was cancelled before a connection was leased.', false);
        }
        if ($this->waiters === [] || !$first) {
            $idle = array_pop($this->idle);
            if ($idle !== null) {
                $this->leased[$idle[0]] = $waiter->now();
                return [$idle[0], false];
            }
            if ($this->size() < $this->options->maxConnections) {
                $this->opening++;
                return [$this->open(), true];
            }
        }
        if (!$waiter->isConcurrent() || $waiter->now() >= $deadline) {
            throw $this->exhausted($started);
        }
        $wait = new PoolWait();
        $this->waiters[] = $wait;
        $blocked = false;
        while (!$wait->handed && $wait->error === null) {
            // @phpstan-ignore identical.alwaysFalse (another fiber, a timer or a signal handler cancels the handle while a call waits)
            if ($blocked || $waiter->now() >= $deadline || $cancel?->isCancelled() === true) {
                $this->withdraw($wait);
                if ($wait->handed) {
                    $this->handBack($wait);
                }
                // @phpstan-ignore identical.alwaysFalse (another fiber, a timer or a signal handler cancels the handle while a call waits)
                if ($cancel?->isCancelled() === true) {
                    throw new CancelledException('The acquire was cancelled before a connection was leased.', false);
                }
                throw $this->exhausted($started);
            }
            try {
                $waiter->wait(null, 0, $deadline, $cancel, $wait);
            } catch (\FiberError) {
                // A destructor on PHP 8.3, where no fiber may switch, so none could give a connection back meanwhile.
                $blocked = true;
            }
        }
        if ($wait->error !== null) {
            throw $wait->error;
        }
        if ($wait->connection !== null) {
            return [$wait->connection, false];
        }
        return [$this->open(), true];
    }

    private function open(): Connection
    {
        $waiter = $this->options->connection->waiter;
        $started = $waiter->now();
        try {
            $connection = Connection::connect($this->url, $this->options->connection);
        } catch (\Throwable $error) {
            $this->opening--;
            $this->serve();
            $waiter->notify($this->drained);
            throw $error;
        }
        $this->opening--;
        $this->telemetry?->created($waiter->now() - $started);
        if ($this->closed) {
            $connection->close();
            $waiter->notify($this->drained);
            throw new InvalidOperationException('The pool is closed.');
        }
        $this->leased[$connection] = $waiter->now();
        return $connection;
    }

    /** Whether an idle connection may be leased: it is reusable, and it answers a Ping unless the server spoke within the bypass. */
    private function healthy(Connection $connection): bool
    {
        if (!$this->reusable($connection)) {
            return false;
        }
        $bypass = $this->options->healthCheckBypass;
        if (!$this->options->healthCheck || ($bypass > 0 && $connection->link()->quietFor() < $bypass)) {
            return true;
        }
        try {
            $connection->ping($this->options->healthCheckTimeout);
            return true;
        } catch (\Throwable) {
            return false;
        }
    }

    private function reusable(Connection $connection): bool
    {
        return !$connection->isEnded() && !$connection->link()->core->isExhausted();
    }

    /** Hand idle connections, or room for new ones, to the acquires waiting, in the order they came. */
    private function serve(): void
    {
        $waiter = $this->options->connection->waiter;
        while ($this->waiters !== [] && !$this->closed) {
            $idle = array_pop($this->idle);
            $wait = $this->waiters[0];
            if ($idle !== null) {
                $this->leased[$idle[0]] = $waiter->now();
                $wait->connection = $idle[0];
            } elseif ($this->size() < $this->options->maxConnections) {
                // Room for one more, reserved now so the next waiter cannot be counted into the same room.
                $this->opening++;
            } else {
                return;
            }
            array_shift($this->waiters);
            $wait->handed = true;
            $waiter->notify($wait);
        }
    }

    private function withdraw(PoolWait $wait): void
    {
        $this->waiters = array_values(array_filter($this->waiters, static fn(PoolWait $other): bool => $other !== $wait));
    }

    /** Give back what an acquire was handed after it gave up. */
    private function handBack(PoolWait $wait): void
    {
        if ($wait->connection !== null) {
            unset($this->leased[$wait->connection]);
            $this->idle[] = [$wait->connection, $this->options->connection->waiter->now()];
        } else {
            $this->opening--;
        }
        $this->serve();
    }

    private function size(): int
    {
        return \count($this->idle) + \count($this->leased) + $this->opening + \count($this->resetting);
    }

    /**
     * Write the ResetSession of a connection given back with session state, reading nothing: the connection comes back
     * once its answer was read and succeeded, under a waiter with a loop at once, and by the next acquire otherwise,
     * within the reset timeout from then, and a reset that fails or does not answer in time closes it.
     */
    private function resetOnReturn(Connection $connection): void
    {
        $pending = $connection->leaveReset($this->options->resetTimeout);
        if ($pending === null) {
            $connection->close();
            return;
        }
        $this->resetting[$connection] = $pending;
        $pending->whenSettled = function (Pending $pending) use ($connection): void {
            $this->returned($connection, $pending);
        };
        $this->options->connection->waiter->defer(static function () use ($connection, $pending): void {
            $connection->link()->await(static fn(): bool => $pending->isSettled());
        });
    }

    /** A reset on return answered: the connection is leasable again once it succeeded, and closed otherwise. */
    private function returned(Connection $connection, Pending $pending): void
    {
        if (!isset($this->resetting[$connection])) {
            return;
        }
        unset($this->resetting[$connection]);
        $waiter = $this->options->connection->waiter;
        if ($pending->terminal instanceof ResetOk && !$this->closed && $this->reusable($connection)) {
            $this->idle[] = [$connection, $waiter->now()];
        } else {
            $connection->close();
        }
        $this->serve();
        $waiter->notify($this->drained);
    }

    /** Read the answers of the resets on return still pending, so that no lease meets one. */
    private function readResets(): void
    {
        foreach ($this->returningConnections() as [$connection, $pending]) {
            try {
                $connection->link()->await(static fn(): bool => $pending->isSettled());
            } catch (\Throwable) {
                $connection->close();
            }
        }
    }

    /** @return list<array{Connection, Pending}> */
    private function returningConnections(): array
    {
        $returning = [];
        foreach ($this->resetting as $connection) {
            $returning[] = [$connection, $this->resetting[$connection]];
        }
        return $returning;
    }

    private function exhausted(float $started): PoolExhaustedException
    {
        return new PoolExhaustedException(
            Socket::authority($this->url->host, $this->url->port),
            $this->options->connection->database ?? $this->url->database,
            $this->options->maxConnections,
            $this->options->connection->waiter->now() - $started,
        );
    }

    /**
     * A lease and its connection for one of the pool's own statements, whose failure to lease is the statement's.
     *
     * @return array{Lease, Connection}
     */
    private function leaseFor(string|Statement $statement, ?CancelHandle $cancel): array
    {
        try {
            return $this->lease(null, $cancel);
        } catch (\Throwable $error) {
            throw $this->failedOperation(Operation::statement($this->namespace(), $this->url->host, $this->url->port, \is_string($statement) ? $statement : $statement->text), $error);
        }
    }

    /**
     * @return ($error is null ? null : \Throwable)
     */
    private function failedOperation(Operation $operation, ?\Throwable $error): ?\Throwable
    {
        $end = $this->options->connection->telemetry?->startOperation($operation);
        if ($end !== null) {
            $end($error);
        }
        return $error;
    }

    private function namespace(): ?string
    {
        $database = $this->options->connection->database ?? $this->url->database;
        return Text::isBlank($database) ? null : $database;
    }

    private function name(): string
    {
        return $this->options->name ?? Socket::authority($this->url->host, $this->url->port) . '/' . ($this->options->connection->database ?? $this->url->database);
    }
}
