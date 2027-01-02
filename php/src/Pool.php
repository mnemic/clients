<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

use Mnemic\Exception\CancelledException;
use Mnemic\Exception\ConnectionException;
use Mnemic\Exception\InvalidOperationException;
use Mnemic\Exception\MnemicException;
use Mnemic\Exception\NoServerException;
use Mnemic\Exception\PoolExhaustedException;
use Mnemic\Exception\RequestTimeoutException;
use Mnemic\Exception\ServerException;
use Mnemic\Exception\TransactionOutcomeUnknownException;
use Mnemic\Exception\ValueException;
use Mnemic\Internal\BatchProgress;
use Mnemic\Internal\ConnectPlan;
use Mnemic\Internal\Failures;
use Mnemic\Internal\Group\AttemptEnd;
use Mnemic\Internal\Group\Attempts;
use Mnemic\Internal\Group\Member;
use Mnemic\Internal\Group\Reads;
use Mnemic\Internal\Group\Servers;
use Mnemic\Internal\Group\Settling;
use Mnemic\Internal\Group\Staleness;
use Mnemic\Internal\Group\Work;
use Mnemic\Internal\Pending;
use Mnemic\Internal\Socket;
use Mnemic\Internal\TransactionRunner;
use Mnemic\Protocol\RequestOptions;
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
 *
 * Where several servers hold the same data, a server group, the pool finds them from the addresses given, by what each
 * tells of itself and of the others, and keeps connections to each. A write and a transaction go to the server that takes
 * writes, and a query goes where `reads` lets it. When another server takes over, the pool follows, and sends again what
 * certainly had no effect. On an event loop it keeps a watch on each server between the calls; without one it learns from
 * the answers it reads, and asks a server that said nothing for ten seconds before it is used again.
 */
final class Pool
{
    /** The oldest age, in milliseconds, a server takes in a question about a transaction. */
    private const int OLDEST_MS = 86_400_000;

    /** @var \SplObjectStorage<Lease, Subscription> */
    private readonly \SplObjectStorage $subscriptions;
    private bool $closed = false;
    private float $evicted;
    private readonly Servers $servers;
    private readonly Reads $reads;
    private readonly ?int $stalenessMs;
    private ?string $evictionTimer = null;
    private readonly ?PoolTelemetry $telemetry;
    private readonly ConnectionUrl $url;
    private readonly PoolOptions $options;

    /**
     * A pool of a URL's connections; it opens nothing until an acquire needs a connection, and refuses at once the TLS
     * options its connections would refuse beside the URL.
     */
    public function __construct(#[\SensitiveParameter] string|ConnectionUrl $url, ?PoolOptions $options = null)
    {
        $this->url = \is_string($url) ? ConnectionUrl::parse($url) : $url;
        $this->options = $options ?? new PoolOptions();
        ConnectPlan::resolve($this->url, $this->options->connection);
        $this->reads = $this->options->connection->readsOf($this->url);
        $this->stalenessMs = $this->options->connection->stalenessMsOf($this->url);
        $this->subscriptions = new \SplObjectStorage();
        $waiter = $this->options->connection->waiter;
        $this->evicted = $waiter->now();
        $pool = \WeakReference::create($this);
        $this->evictionTimer = $waiter->repeat($this->options->evictionInterval, static function () use ($pool): void {
            $pool->get()?->evict();
        });
        $this->servers = new Servers($this->url, $this->options);
        $this->telemetry = $this->options->connection->telemetry?->pool(
            new PoolInfo($this->name(), $this->namespace(), $this->url->host, $this->url->port),
            fn(): PoolStats => $this->stats(),
        );
        $this->servers->measuredBy($this->telemetry);
    }

    public function __destruct()
    {
        if ($this->evictionTimer !== null) {
            $this->options->connection->waiter->cancelRepeat($this->evictionTimer);
        }
        // Nothing of a pool nobody holds goes on: no watch, no timer and no idle connection.
        $this->servers->end();
    }

    /** A snapshot of the pool's connections, to every server together. */
    public function stats(): PoolStats
    {
        [$idle, $leased, $opening, $resetting, $waiting] = $this->servers->counts();
        return new PoolStats($idle, $leased, $opening, $resetting, $waiting, $this->options->maxConnections);
    }

    /**
     * What the pool knows of its servers now: of one server alone, that one.
     *
     * @return list<ServerInfo>
     */
    public function servers(): array
    {
        return $this->servers->view();
    }

    /**
     * The position of what the pool's calls wrote, as text, for a read in another process to go after; null while no
     * answer told one, as on a server alone.
     */
    public function position(): ?string
    {
        return $this->servers->position();
    }

    /**
     * Lease a connection to the caller alone until it releases the lease: an idle one, the most recently given back
     * first, probed unless the server spoke recently, or a new one while the pool has room; otherwise wait, in arrival order, up to `$timeout` seconds, the
     * acquire timeout by default, and then fail with a `PoolExhaustedException`. Of several servers it is one to the server
     * that takes writes, or, by the `reads`, `staleness` and `after` of `$options`, one its queries may read from; it stays
     * there, and nothing on it is sent again.
     *
     * @throws MnemicException
     */
    public function acquire(?float $timeout = null, ?CancelHandle $cancel = null, ?RequestOptions $options = null): Lease
    {
        [$reads, $stalenessMs, $after] = $this->reading($options, false);
        [$lease, $connection] = $this->lease($this->attempts(Work::Pinned, $reads, $stalenessMs, $after, $timeout, null, $cancel));
        $connection->readsBy($reads, $stalenessMs);
        return $lease;
    }

    /**
     * Run a statement on a leased connection and give it back. Of several servers it goes to the one that takes writes,
     * unless the `reads` of `$options` lets it go elsewhere, and is sent again after a failure that left no effect.
     *
     * @param array<array-key, mixed> $parameters
     *
     * @throws MnemicException
     */
    public function execute(string|Statement $statement, array $parameters = [], ?RequestOptions $options = null, ?float $timeout = null, ?CancelHandle $cancel = null): Outcome
    {
        return $this->send(
            $statement,
            $options,
            false,
            $timeout,
            $cancel,
            static function (Lease $lease, Connection $connection, ?RequestOptions $options, ?float $timeout, ?Pending &$pending) use ($statement, $parameters, $cancel): Outcome {
                $outcome = $connection->run($statement, $parameters, $options, $timeout, $cancel, true, $pending);
                $lease->release();
                return $outcome;
            },
        );
    }

    /**
     * Run a statement on a leased connection and stream its rows; the connection goes back to the pool once the
     * answer ended, read to its end, closed or dropped. Of several servers it goes where `reads` lets it, of `$options` or
     * else of the pool, and is sent again after a failure that left no effect, as long as no row was handed out.
     *
     * @param array<array-key, mixed> $parameters
     *
     * @throws MnemicException
     */
    public function query(string|Statement $statement, array $parameters = [], ?RequestOptions $options = null, ?float $timeout = null, ?CancelHandle $cancel = null): Rows
    {
        return $this->send(
            $statement,
            $options,
            true,
            $timeout,
            $cancel,
            function (Lease $lease, Connection $connection, ?RequestOptions $options, ?float $timeout, ?Pending &$pending) use ($statement, $parameters, $cancel): Rows {
                // Holds something once the caller has the rows. A failure before that is thrown here, and measured with its attempt.
                $handedOut = new \ArrayObject();
                $rows = $connection->rows(
                    $statement,
                    $parameters,
                    $options,
                    $timeout,
                    $cancel,
                    $pending,
                    function (?\Throwable $error) use ($lease, $handedOut): void {
                        $lease->release();
                        if ($error !== null && \count($handedOut) > 0) {
                            $this->failed($error);
                        }
                    },
                    // A failure before the first row can still be cured by another server.
                    firstRow: $this->servers->follows(),
                );
                $handedOut->append(true);
                return $rows;
            },
        );
    }

    /**
     * Run `$work` inside one transaction on a leased connection and commit it, running it again as the failure that
     * decides each attempt says: after one of a retryable class on the same lease, or on a fresh lease once its
     * connection ended, and on a fresh lease after the session's end before `COMMIT` was written. Of several servers it runs
     * on the one that takes writes, each attempt on a fresh lease, and when the answer to its `COMMIT` is lost the pool asks
     * what became of the transaction.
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
        $waiter = $this->options->connection->waiter;
        $attempts = $this->attempts(Work::Transaction, Reads::Writable, null, null, null, null, $cancel, $options->retry);
        /** @var ?array{Lease, Connection} $first */
        $first = null;
        $open = function () use ($attempts, &$first): array {
            $leased = $first ?? $this->lease($attempts);
            $first = null;
            [$lease, $connection] = $leased;
            return [$connection, static function () use ($lease): void {
                $lease->release();
            }];
        };
        $unbegun = fn(\Throwable $error): \Throwable => $this->unbegun($attempts, $this->operation($begin), $error);
        if ($cancel?->isCancelled() !== true) {
            try {
                $first = $this->lease($attempts);
            } catch (\Throwable $error) {
                throw $unbegun($error);
            }
            if ($this->servers->follows()) {
                $settling = new Settling($this->servers, $waiter, $this->options->acquireTimeout, $cancel);
                try {
                    return TransactionRunner::follow($options, $attempts, $open, $work, $cancel, $waiter, $unbegun, $settling);
                } catch (\Throwable $error) {
                    throw $this->failed($error);
                }
            }
        }
        return TransactionRunner::run($options, true, $open, $work, $cancel, $waiter, $unbegun, pause: $this->servers->pause(...));
    }

    /**
     * What became of the transaction `$transactionId`, as a `TransactionOutcomeUnknownException` names it, asked of the
     * server that takes writes. `$age` is how many seconds ago the transaction began, never less than it was: without it
     * the answer is `unknown` for one the servers have no trace of. `$wait` is how long, up to 60 seconds, the server may
     * wait for a transaction that still runs. A server of no group remembers none and refuses the question.
     *
     * @throws MnemicException
     */
    public function transactionOutcome(string|Uuid $transactionId, ?float $age = null, float $wait = 5.0, ?CancelHandle $cancel = null): TransactionOutcome
    {
        $id = \is_string($transactionId) ? Uuid::parse($transactionId) : $transactionId;
        if (($age !== null && (!($age >= 0) || is_infinite($age))) || !($wait >= 0) || $wait > 60) {
            throw new ValueException('The age of a transaction is a number of seconds, and the wait for its outcome is 0 to 60.');
        }
        $waiter = $this->options->connection->waiter;
        $asked = $waiter->now();
        $until = $asked + $this->servers->settings->timers->settleMs / 1000;
        $retry = new RetryPolicy();
        $wasClosed = $this->servers->isClosed();
        $failure = null;
        for ($number = 1;; $number++) {
            try {
                [$lease, $connection] = $this->lease($this->attempts(Work::Pinned, Reads::Writable, null, null, null, $until, $cancel));
            } catch (InvalidOperationException $error) {
                throw $this->servers->isClosed() && !$wasClosed ? TransactionOutcomeUnknownException::closing($id, $error) : $error;
            } catch (RequestTimeoutException $error) {
                // The time for the question ended while it waited. What failed before that says more.
                throw $cancel?->isCancelled() === true ? $error : TransactionOutcomeUnknownException::unanswered($id, $failure ?? $error);
            } catch (NoServerException|ConnectionException|PoolExhaustedException|ServerException $error) {
                // While no server takes writes, or the one that does has its places taken, the question waits for one.
                $mends = match (true) {
                    $error instanceof NoServerException => $error->isRetryable(),
                    $error instanceof ServerException => \in_array($error->errorClass, [ErrorClass::Transient, ErrorClass::ResourcePressure], true),
                    default => true,
                };
                if (!$mends || !$this->servers->follows()) {
                    throw $error;
                }
                $next = $waiter->now() + $retry->delay($number);
                if ($next >= $until) {
                    throw TransactionOutcomeUnknownException::unanswered($id, $error);
                }
                $failure = $error;
                $this->servers->pause($next, $cancel);
                continue;
            }
            // Of several servers the time for the question ends it, also while an answer is on its way.
            $left = $this->servers->follows() ? max(0.001, $until - $waiter->now()) : null;
            try {
                // It grew older while the question waited for a server.
                $ageMs = $age === null ? \INF : ceil(($age + $waiter->now() - $asked) * 1000);
                return $connection->transactionOutcome($id, $ageMs > self::OLDEST_MS ? null : (int) $ageMs, (int) floor(min($wait, $left ?? $wait) * 1000), $left, $cancel);
            } catch (MnemicException $error) {
                $late = $left !== null && $cancel?->isCancelled() !== true && $waiter->now() >= $until;
                $lost = !$error instanceof CancelledException && Failures::endedSession($error);
                if (!$late && ($left === null || !($lost || Failures::server($error)?->errorClass === ErrorClass::Transient))) {
                    throw $error;
                }
            } finally {
                $lease->release();
            }
            $failure = $error;
            // The question changes nothing, so it is asked again.
            $next = $waiter->now() + $retry->delay($number);
            if ($next >= $until) {
                throw TransactionOutcomeUnknownException::unanswered($id, $error);
            }
            $this->servers->pause($next, $cancel);
        }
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
            $this->failedOperation($this->batchOperation($texts), null);
            return [];
        }
        $deadline = $this->deadline($timeout);
        $attempts = $this->attempts(Work::Statement, Reads::Writable, null, null, null, $deadline, $cancel);
        while (true) {
            try {
                [$lease, $connection] = $this->lease($attempts);
            } catch (\Throwable $error) {
                throw $this->unbegun($attempts, $this->batchOperation($texts), $error);
            }
            $follows = $this->servers->follows();
            $progress = new BatchProgress();
            try {
                return $connection->batchOn($lease, $statements, $isolation, $this->left($deadline, $timeout), $cancel, $progress);
            } catch (\Throwable $error) {
                $end = $follows ? AttemptEnd::ofBatch($error, $progress, $texts) : null;
            } finally {
                $lease->release();
            }
            if ($end === null || !$attempts->after($end, $error)->isAnother()) {
                throw $this->failed($error);
            }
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
        Connection::checkSubscribe($text, fn(\Throwable $error): \Throwable => $this->failedOperation($this->operation($text), $error));
        try {
            [$lease] = $this->lease($this->attempts(Work::Pinned, Reads::Writable, null, null, null, null, $cancel));
        } catch (\Throwable $error) {
            throw $this->failedOperation($this->operation($text), $error);
        }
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
        $leases = [];
        foreach ($this->subscriptions as $lease) {
            $leases[] = $lease;
        }
        foreach ($leases as $lease) {
            $lease->release();
        }
        $this->servers->close($this->options->closeTimeout);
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
        $connection->readsBy(Reads::Writable, null);
        $this->servers->giveBack($connection);
    }

    /**
     * Close idle connections past the idle timeout, and those whose session ended while they sat idle.
     *
     * @internal
     */
    public function evict(): void
    {
        $this->evicted = $this->options->connection->waiter->now();
        $this->servers->evict();
    }

    /**
     * Run one of the pool's own statements on the server its reads let it go to, and again where the failure of an attempt
     * says that nothing took effect.
     *
     * @template T
     *
     * @param \Closure(Lease, Connection, ?RequestOptions, ?float, ?Pending&): T $send
     *
     * @return T
     */
    private function send(string|Statement $statement, ?RequestOptions $options, bool $query, ?float $timeout, ?CancelHandle $cancel, \Closure $send): mixed
    {
        $text = \is_string($statement) ? $statement : $statement->text;
        try {
            [$reads, $stalenessMs, $after] = $this->reading($options, $query);
            $deadline = $this->deadline($timeout);
            $attempts = $this->attempts($reads === Reads::Writable ? Work::Statement : Work::DeclaredRead, $reads, $stalenessMs, $after, null, $deadline, $cancel);
        } catch (\Throwable $error) {
            throw $this->failedOperation($this->operation($text), $error);
        }
        while (true) {
            try {
                [$lease, $connection] = $this->lease($attempts);
            } catch (\Throwable $error) {
                throw $this->unbegun($attempts, $this->operation($text), $error);
            }
            $follows = $this->servers->follows();
            $member = $connection->link()->observer();
            $onlyReads = $member instanceof Member && !$member->takesWrites();
            $pending = null;
            try {
                return $send($lease, $connection, $options?->declared($attempts->bounds()) ?? RequestOptions::declaring($attempts->bounds()), $this->left($deadline, $timeout), $pending);
            } catch (\Throwable $error) {
                $lease->release();
                /** @var ?Pending $pending */
                $end = $follows ? AttemptEnd::of($error, $pending, $onlyReads) : null;
            }
            if ($end === null || !$attempts->after($end, $error)->isAnother()) {
                throw $this->failed($error);
            }
        }
    }

    /**
     * Where a statement may read, how old its data may be, and the position it goes after: what the call says, and for a
     * query what the pool says otherwise.
     *
     * @return array{Reads, ?int, ?string}
     */
    private function reading(?RequestOptions $options, bool $query): array
    {
        $reads = $options?->reads !== null ? Reads::of($options->reads) : ($query ? $this->reads : Reads::Writable);
        $stalenessMs = $options?->staleness !== null ? Staleness::of($options->staleness) : $this->stalenessMs;
        return [$reads, $reads === Reads::Writable ? null : $stalenessMs, $options?->after];
    }

    private function attempts(Work $work, Reads $reads, ?int $stalenessMs, ?string $after, ?float $acquire, ?float $deadline, ?CancelHandle $cancel, ?RetryPolicy $retry = null): Attempts
    {
        return new Attempts($this->servers, $this->options->connection->waiter, $work, $reads, $stalenessMs, $after, $acquire ?? $this->options->acquireTimeout, $deadline, $cancel, $retry);
    }

    /** When the time a caller gave ends, or null when it gave none, or one the statement is to refuse. */
    private function deadline(?float $timeout): ?float
    {
        return $timeout === null || !($timeout > 0) ? null : $this->options->connection->waiter->now() + $timeout;
    }

    /** What the statement has of that time: of several servers what the choice, the pauses and earlier attempts left. */
    private function left(?float $deadline, ?float $timeout): ?float
    {
        return $deadline === null || !$this->servers->follows() ? $timeout : max(0.001, $deadline - $this->options->connection->waiter->now());
    }

    /**
     * A lease and its connection, which the pool alone keeps beside the lease, for its own calls on it.
     *
     * @return array{Lease, Connection}
     */
    private function lease(Attempts $attempts): array
    {
        $waiter = $this->options->connection->waiter;
        $started = $waiter->now();
        if ($started - $this->evicted >= $this->options->evictionInterval) {
            $this->evict();
        }
        $connection = $attempts->connection();
        $this->telemetry?->waited($waiter->now() - $started);
        return [new Lease($this, $connection), $connection];
    }

    /** Measures a call that failed with an outcome nobody knows. */
    private function failed(\Throwable $error): \Throwable
    {
        if ($error instanceof TransactionOutcomeUnknownException && $this->servers->follows()) {
            $this->telemetry?->outcomeUnknown();
        }
        return $error;
    }

    /** Records work that got no connection, unless it fails with what ended its last attempt, which was told with that attempt. */
    private function unbegun(Attempts $attempts, Operation $operation, \Throwable $error): \Throwable
    {
        return $error === $attempts->failure() ? $error : $this->failedOperation($operation, $error);
    }

    private function operation(string $text): Operation
    {
        return Operation::statement($this->namespace(), $this->url->host, $this->url->port, $text);
    }

    /** @param list<string> $texts */
    private function batchOperation(array $texts): Operation
    {
        return Operation::batch($this->namespace(), $this->url->host, $this->url->port, $texts);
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
