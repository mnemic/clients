<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

use Mnemic\Exception\BatchException;
use Mnemic\Exception\CancelledException;
use Mnemic\Exception\ConnectionClosedException;
use Mnemic\Exception\ConnectionFailedException;
use Mnemic\Exception\ConnectionLostException;
use Mnemic\Exception\InvalidOperationException;
use Mnemic\Exception\MnemicException;
use Mnemic\Exception\ProtocolException;
use Mnemic\Exception\ServerException;
use Mnemic\Exception\TimeoutException;
use Mnemic\Exception\TransactionOutcomeUnknownException;
use Mnemic\Exception\ValueException;
use Mnemic\Internal\BatchProgress;
use Mnemic\Internal\ConnectPlan;
use Mnemic\Internal\Failures;
use Mnemic\Internal\Group\GroupCall;
use Mnemic\Internal\Group\Member;
use Mnemic\Internal\Group\Position;
use Mnemic\Internal\Group\ReadBounds;
use Mnemic\Internal\Group\Reads;
use Mnemic\Internal\Group\Servers;
use Mnemic\Internal\Group\Staleness;
use Mnemic\Internal\Link;
use Mnemic\Internal\OpenTerms;
use Mnemic\Internal\Pending;
use Mnemic\Internal\Socket;
use Mnemic\Internal\StreamWait;
use Mnemic\Internal\TransactionRunner;
use Mnemic\Mql\Scanner;
use Mnemic\Protocol\ConnectOk;
use Mnemic\Protocol\ErrorFrame;
use Mnemic\Protocol\RequestOptions;
use Mnemic\Protocol\Text;
use Mnemic\Telemetry\Operation;

/**
 * One connection to a Mnemic server, one session bound to one database as one user, or to none on a server-level
 * connection.
 *
 * Its calls block their caller until their answer arrives, through the connection's waiter: the process under the
 * default `SelectWaiter`, the calling fiber under `RevoltWaiter`, where several fibers may share the connection, their
 * statements pipelined and run one at a time in the order they were sent. A connection sends a Ping once it sent
 * nothing for the heartbeat interval while a call waits, and, on a waiter with timers, while none does. Close it when
 * done; a connection dropped unclosed closes too.
 */
final class Connection implements Session
{
    private Reads $reads = Reads::Writable;
    private ?int $stalenessMs = null;

    private function __construct(
        private readonly Link $link,
        private readonly ConnectionUrl $url,
        private readonly string $database,
    ) {}

    public function __destruct()
    {
        if ($this->link->isOpen()) {
            $this->link->close();
        }
    }

    /**
     * Open a connection to the server a URL names, `tcps://user:password@host:port/database`, and return once the
     * server accepted its Connect: the TCP connection within the connect timeout, the TLS handshake within its own
     * and the answer within the Connect answer timeout.
     *
     * Of several servers that hold the same data it is a connection to the one that takes writes, or to one that `reads`
     * lets its queries go to, and stays there: nothing on it goes to another server or is sent again.
     *
     * @throws MnemicException
     */
    public static function connect(#[\SensitiveParameter] string|ConnectionUrl $url, ?ConnectionOptions $options = null): self
    {
        $url = \is_string($url) ? ConnectionUrl::parse($url) : $url;
        $options ??= new ConnectionOptions();
        if (ConnectPlan::resolve($url, $options)->user === null) {
            throw new ValueException('The connection names no user: give one in the URL or the options.');
        }
        $reads = $options->readsOf($url);
        $stalenessMs = $options->stalenessMsOf($url);
        $servers = new Servers($url, new PoolOptions($options, 1));
        try {
            $connection = $servers->connection(new GroupCall($reads, $reads === Reads::Writable ? null : $stalenessMs, $servers->database(), draw: [Servers::unit(), Servers::unit()]), 0.0, null, null);
            $servers->handOver($connection);
        } finally {
            $servers->end();
        }
        $connection->readsBy($reads, $stalenessMs);
        return $connection;
    }

    /**
     * Open a connection to the one server at the URL's address, on the terms of the pool it is for.
     *
     * @internal
     */
    public static function open(#[\SensitiveParameter] ConnectionUrl $url, ConnectionOptions $options, OpenTerms $terms): self
    {
        return StreamWait::run(self::opening($url, $options, $terms), $options->waiter, $terms->cancel);
    }

    /**
     * Open such a connection step by step, so that others open beside it: it never waits itself, but yields what for. One
     * that is given up closes what it opened when an exception is thrown into it.
     *
     * @internal
     *
     * @return \Generator<int, StreamWait, void, self>
     */
    public static function opening(#[\SensitiveParameter] ConnectionUrl $url, ConnectionOptions $options, OpenTerms $terms): \Generator
    {
        $plan = ConnectPlan::resolve($url, $options);
        if ($plan->user === null) {
            throw new ValueException('The connection names no user: give one in the URL or the options.');
        }
        $database = $terms->serverLevel ? '' : $plan->database;
        $link = new Link(yield from Socket::opening($url, $options, $terms), $options);
        try {
            $pending = $link->connect($database, $plan->user, $plan->password, $terms->serverLevel ? [] : $plan->sessionParameters, $terms->through);
            $until = $terms->until($link->waiter->now(), $options->connectAnswerTimeout, true);
            while (!$pending->isSettled() && $link->isOpen() && $link->waiter->now() < $until) {
                yield $link->waitsFor($until);
                $terms->check();
                $link->flush();
            }
        } catch (\Throwable $error) {
            // A Connect cannot be cancelled: one given up on closes its connection.
            $link->close();
            throw $error;
        }
        if (!$pending->isSettled()) {
            $link->close();
            throw new ConnectionFailedException(
                \sprintf('The server at %s did not answer the Connect in time.', $link->address()),
                0,
                new TimeoutException(\sprintf("The Connect's answer took longer than %.3F s.", $options->connectAnswerTimeout)),
            );
        }
        if (!$pending->terminal instanceof ConnectOk) {
            $link->close();
            $error = $pending->serverError();
            if ($error !== null) {
                throw $error;
            }
            throw new ConnectionFailedException(
                \sprintf('The connection to %s ended before the server answered the Connect.', $link->address()),
                0,
                $pending->failure,
            );
        }
        return new self($link, $url, $database);
    }

    /**
     * Where the connection's queries say they may read, unless their options say otherwise.
     *
     * @internal
     */
    public function readsBy(Reads $reads, ?int $stalenessMs): void
    {
        $this->reads = $reads;
        $this->stalenessMs = $stalenessMs;
    }

    /**
     * Ask what became of a transaction that began at most `$ageMs` milliseconds ago; the server may wait `$waitMs` for one
     * that still runs.
     *
     * @internal
     */
    public function transactionOutcome(Uuid $transaction, ?int $ageMs, int $waitMs, ?float $timeout, ?CancelHandle $cancel): TransactionOutcome
    {
        $given = [...($ageMs === null ? [] : [\sprintf("AGE '%dms'", $ageMs)]), ...($waitMs === 0 ? [] : [\sprintf("WAIT '%dms'", $waitMs)])];
        $text = \sprintf("SHOW TRANSACTION OUTCOME '%s'", $transaction->toString()) . ($given === [] ? '' : ' OPTION(' . implode(', ', $given) . ')');
        $rows = $this->rows($text, [], null, $timeout, $cancel, own: true)->toList();
        $row = $rows[0] ?? null;
        $state = $row?->get('Outcome');
        $position = $row?->get('Position');
        $reason = $row?->get('Reason');
        $group = $this->link->core->serverGroup()?->groupId;
        return new TransactionOutcome(
            \is_string($state) ? $state : TransactionOutcome::UNKNOWN,
            \is_int($position) && $position >= 0 && $group !== null && !Text::isBlank($this->database) ? (string) new Position($group, $position, $this->database) : null,
            \is_string($reason) ? $reason : null,
        );
    }

    public function execute(string|Statement $statement, array $parameters = [], ?RequestOptions $options = null, ?float $timeout = null, ?CancelHandle $cancel = null): Outcome
    {
        return $this->run($statement, $parameters, $options, $timeout, $cancel, true);
    }

    public function query(string|Statement $statement, array $parameters = [], ?RequestOptions $options = null, ?float $timeout = null, ?CancelHandle $cancel = null): Rows
    {
        return $this->rows($statement, $parameters, $options, $timeout, $cancel);
    }

    public function begin(?Isolation $isolation = null, ?float $timeout = null, ?CancelHandle $cancel = null): Transaction
    {
        return $this->beginOn(null, $isolation, $timeout, $cancel);
    }

    /**
     * Begin a transaction on this connection, or on it as a lease's connection, which the transaction then holds and
     * whose release ends it; a lease given back refuses the `BEGIN TRANSACTION` before it is sent. `$pending` receives the
     * request of that statement.
     *
     * @internal
     *
     * @param-out Pending $pending
     */
    public function beginOn(?Lease $lease, ?Isolation $isolation, ?float $timeout, ?CancelHandle $cancel, ?Pending &$pending = null): Transaction
    {
        $text = Isolation::beginText($isolation);
        if ($lease?->isReleased() === true) {
            throw $this->refuse($text, Lease::releasedError());
        }
        $outcome = $this->run($text, [], null, $timeout, $cancel, true, $pending, own: true);
        return new Transaction($this, $outcome->transactionId, $lease);
    }

    /**
     * Run `$work` inside one transaction on this connection and commit it, running it again after a failure of a
     * retryable class, `Transient`, `Conflict` or `ResourcePressure`, within the retry policy. A connection has no
     * other to run the work on, so a failure that would run it again elsewhere is thrown instead.
     */
    public function runTransaction(callable $work, ?TransactionOptions $options = null, ?CancelHandle $cancel = null): mixed
    {
        return $this->runTransactionOn(null, $work, $options, $cancel);
    }

    /**
     * `runTransaction`, on this connection as a lease's connection when `$lease` is given, whose release ends the
     * transaction and runs no attempt again.
     *
     * @internal
     *
     * @template T
     *
     * @param callable(Transaction): T $work
     *
     * @return T
     */
    public function runTransactionOn(?Lease $lease, callable $work, ?TransactionOptions $options, ?CancelHandle $cancel): mixed
    {
        $options ??= new TransactionOptions();
        return TransactionRunner::run(
            $options,
            false,
            fn(): array => [$this, static function (): void {}],
            $work,
            $cancel,
            $this->link->waiter,
            fn(\Throwable $error): \Throwable => $this->failedOperation(Operation::statement($this->namespace(), $this->url->host, $this->url->port, Isolation::beginText($options->isolation)), $error),
            $lease,
        );
    }

    public function batch(array $statements, ?Isolation $isolation = null, ?float $timeout = null, ?CancelHandle $cancel = null): array
    {
        return $this->batchOn(null, $statements, $isolation, $timeout, $cancel);
    }

    /**
     * `batch`, on this connection as a lease's connection when `$lease` is given, whose release refuses the statement or
     * the `COMMIT` the batch would send next and leaves its `ROLLBACK` to the pool's reset. `$progress` is told how far it came.
     *
     * @internal
     *
     * @param list<string|Statement> $statements
     *
     * @return list<Outcome>
     */
    public function batchOn(?Lease $lease, array $statements, ?Isolation $isolation, ?float $timeout, ?CancelHandle $cancel, BatchProgress $progress = new BatchProgress()): array
    {
        $texts = [];
        $compiled = [];
        foreach ($statements as $statement) {
            [$text, $parameters] = self::compile($statement, []);
            $texts[] = $text;
            $compiled[] = [$text, $parameters];
        }
        $end = $this->startOperation(Operation::batch($this->namespace(), $this->url->host, $this->url->port, $texts));
        try {
            $outcomes = $this->runBatch($compiled, $isolation, $timeout, $cancel, $lease, $progress);
        } catch (\Throwable $error) {
            $end?->__invoke($error);
            throw $error;
        }
        $end?->__invoke(null);
        return $outcomes;
    }

    public function subscribe(string|Statement $statement, array $parameters = [], ?float $timeout = null, ?CancelHandle $cancel = null): Subscription
    {
        [$text] = self::compile($statement, $parameters);
        self::checkSubscribe($text, fn(\Throwable $error): \Throwable => $this->refuse($text, $error));
        $pending = null;
        $outcome = $this->run($statement, $parameters, null, $timeout, $cancel, true, $pending, true);
        $subscription = $pending?->subscription;
        if ($subscription === null) {
            throw new InvalidOperationException(\sprintf('The statement made no subscription: %s', $outcome->message));
        }
        $subscription->attach(
            fn(string $mql, array $parameters, float $timeout): Outcome => $this->run($mql, $parameters, null, $timeout, null, true),
            function (string $mql, array $parameters): void {
                // One the server already released is over; any other failure closes the connection.
                $this->leaveStatement($mql, $parameters, $this->link->options->cancelGrace, 'The subscription\'s UNSUBSCRIBE failed, so the connection is closed.', static fn(\Throwable $error): bool => $error instanceof ServerException && $error->errorCode === 'UNKNOWN_OBJECT');
            },
        );
        if ($pending?->cancelled !== null) {
            // A SUBSCRIBE the server made though it was cancelled is ended before the cancellation is reported.
            try {
                $subscription->close();
            } catch (\Throwable) {
                $this->link->close();
            }
            throw new CancelledException('The subscription was cancelled; the one the server made meanwhile was ended.', true);
        }
        return $subscription;
    }

    public function ping(?float $timeout = null): float
    {
        $wait = $this->link->ping();
        $deadline = $timeout === null ? null : $this->link->waiter->now() + $timeout;
        $this->link->await(fn(): bool => $wait->answeredAt !== null || !$this->link->isOpen(), $deadline);
        if ($wait->answeredAt !== null) {
            return $wait->answeredAt - $wait->sentAt;
        }
        if (!$this->link->isOpen()) {
            throw new ConnectionClosedException('The connection ended before the Ping was answered.', 0, $this->link->end());
        }
        throw new TimeoutException(\sprintf('The Ping was not answered within %.3F s.', $timeout ?? 0.0));
    }

    public function reset(?float $timeout = null): void
    {
        $pending = $this->link->reset();
        $deadline = $timeout === null ? null : $this->link->waiter->now() + $timeout;
        if (!$this->link->await(static fn(): bool => $pending->isSettled(), $deadline)) {
            // A ResetSession cannot be cancelled: one given up on closes its connection.
            $failure = new ConnectionClosedException(
                'The session reset was not answered in time, so the connection is closed.',
                0,
                new TimeoutException(\sprintf('The reset took longer than %.3F s.', $timeout ?? 0.0)),
            );
            $this->link->close($failure);
            throw $failure;
        }
        $error = $pending->serverError();
        if ($error !== null) {
            throw $error;
        }
        if ($pending->failure !== null) {
            throw $pending->failure;
        }
    }

    /**
     * Close the connection, after a TLS close_notify: a statement still awaiting its answer fails, and the server
     * rolls back what the session left open, so read every answer you need first. Closing twice does nothing more.
     */
    public function close(): void
    {
        $this->link->close();
    }

    /** Whether the connection stopped serving: it was closed, it failed, or the server ended its session. */
    public function isClosed(): bool
    {
        return !$this->link->isOpen();
    }

    /** Why the connection stopped serving, when a failure stopped it. */
    public function error(): ?MnemicException
    {
        return $this->link->end();
    }

    /** The server's release from its Connect-Ok, for diagnostics only. */
    public function serverVersion(): ?string
    {
        return $this->link->core->serverVersion();
    }

    /** The bound database's schema level, which rises with every SchemaChanged the server pushes. */
    public function schemaLevel(): int
    {
        return $this->link->core->schemaLevel();
    }

    /** What the session held after the last answer. */
    public function sessionState(): SessionState
    {
        return $this->link->core->sessionState();
    }

    /**
     * Whether an answer since the session's Connect or last reset reported state, which a pool resets when the
     * connection comes back to it.
     */
    public function holdsSessionState(): bool
    {
        return $this->link->core->isSessionDirty();
    }

    /** The database the connection is bound to, as its Connect named it; blank on a server-level connection. */
    public function database(): string
    {
        return $this->database;
    }

    /** The URL the connection was opened with. */
    public function url(): ConnectionUrl
    {
        return $this->url;
    }

    /**
     * Run a statement to its outcome; `$pending` receives its request once the connection took it. `$own` and `$commits`
     * are as `Link::execute` takes them, and so is `$followedUp`.
     *
     * @internal
     *
     * @param array<array-key, mixed> $parameters
     * @param-out Pending $pending
     */
    public function run(string|Statement $statement, array $parameters, ?RequestOptions $options, ?float $timeout, ?CancelHandle $cancel, bool $traced, ?Pending &$pending = null, bool $subscribe = false, bool $own = false, ?Uuid $commits = null, bool $followedUp = false): Outcome
    {
        [$text, $parameters] = self::compile($statement, $parameters);
        $end = $traced ? $this->startOperation(Operation::statement($this->namespace(), $this->url->host, $this->url->port, $text)) : null;
        try {
            $pending = $this->submit($text, $parameters, $this->declaring($options, false, $own), $cancel, true, $subscribe, $own, $commits, $followedUp);
            $this->settle($pending, self::deadline($this->link, $timeout), $cancel);
            $outcome = $pending->outcome();
        } catch (\Throwable $error) {
            $end?->__invoke($error);
            throw $error;
        }
        $end?->__invoke(null);
        return $outcome;
    }

    /**
     * Run a statement and return once its answer began, with its rows to stream; `$settled` runs once the answer
     * settled. `$own` is as `Link::execute` takes it. With `$firstRow` it returns once the first row or the end of the
     * answer is there, so that a failure before it is thrown here.
     *
     * @internal
     *
     * @param array<array-key, mixed>       $parameters
     * @param ?\Closure(?\Throwable): void $settled
     * @param-out Pending $pending
     */
    public function rows(string|Statement $statement, array $parameters, ?RequestOptions $options, ?float $timeout, ?CancelHandle $cancel, ?Pending &$pending = null, ?\Closure $settled = null, bool $own = false, bool $firstRow = false): Rows
    {
        [$text, $parameters] = self::compile($statement, $parameters);
        $end = $this->startOperation(Operation::statement($this->namespace(), $this->url->host, $this->url->port, $text));
        $report = static function (?\Throwable $error) use ($end, $settled): void {
            $end?->__invoke($error);
            if ($settled !== null) {
                $settled($error);
            }
        };
        try {
            $pending = $this->submit($text, $parameters, $this->declaring($options, true, $own), $cancel, false, false, $own, null, false);
            $request = $pending;
            $deadline = self::deadline($this->link, $timeout);
            // Rows that arrive after a cancel are held until the answer says whether they are a statement's outcome.
            $this->settle($request, $deadline, $cancel, static fn(): bool => $request->isSettled() || ($request->schema !== null && $request->cancelled === null && (!$firstRow || $request->rowCount > 0)));
            // An answer without rows, or a cancelled one, is reported here; an error after rows where they are read.
            if ($request->isSettled() && ($request->schema === null || $request->cancelled !== null || ($firstRow && $request->rowCount === 0))) {
                $request->outcome();
            }
        } catch (\Throwable $error) {
            $report($error);
            throw $error;
        }
        return new Rows($this->link, $request, $deadline, $cancel, $report, $settled);
    }

    /**
     * Record a statement refused before it was sent as an operation of its own, whose `error.type` is `Refused`, and
     * return the refusal to throw.
     *
     * @internal
     */
    public function refuse(string $text, \Throwable $error): \Throwable
    {
        return $this->failedOperation(Operation::statement($this->namespace(), $this->url->host, $this->url->port, $text), $error);
    }

    /**
     * Record a batch refused before anything was sent as an operation of its own, and return the refusal to throw.
     *
     * @internal
     *
     * @param list<string> $texts
     */
    public function refuseBatch(array $texts, \Throwable $error): \Throwable
    {
        return $this->failedOperation(Operation::batch($this->namespace(), $this->url->host, $this->url->port, $texts), $error);
    }

    /**
     * End a failed attempt with `ROLLBACK` while the session holds its transaction, as the answer read last reports;
     * the failure of a `ROLLBACK` that was written and failed, after which the connection is closed, or null.
     *
     * @internal
     */
    public function rollbackIfHeld(?Pending &$pending = null): ?\Throwable
    {
        if ($this->isEnded() || !$this->link->core->sessionState()->holdsTransaction()) {
            return null;
        }
        $pending = null;
        try {
            $this->run('ROLLBACK', [], null, 2 * $this->link->options->cancelGrace, null, true, $pending, own: true);
            return null;
        } catch (\Throwable $error) {
            if ($pending === null || !$pending->wasSent()) {
                // A ROLLBACK the session's end kept from being written rolled back nothing that was left.
                if (!Failures::endedSession($error)) {
                    $this->link->close(new ConnectionClosedException('The transaction\'s ROLLBACK could not be sent, so the connection is closed.', 0, $error));
                }
                return null;
            }
            $this->link->close(new ConnectionClosedException('The transaction\'s ROLLBACK failed, so the connection is closed.', 0, $error));
            return $error;
        }
    }

    /**
     * From a destructor, end the transaction the session holds, as the answer read last reports, with a `ROLLBACK`
     * written and nothing read: whatever runs the connection next reads its answer, within twice the cancellation
     * grace, and one that failed or did not come closes the connection, whose end rolls the session back.
     *
     * @internal
     */
    public function leaveRollback(): void
    {
        if ($this->isEnded() || !$this->link->core->sessionState()->holdsTransaction()) {
            return;
        }
        $this->leaveStatement('ROLLBACK', [], 2 * $this->link->options->cancelGrace, 'The transaction\'s ROLLBACK failed, so the connection is closed.');
    }

    /**
     * From a destructor or a generator's cleanup, send a statement whose answer nobody there reads: it is written and
     * nothing is read, its operation ends once whatever runs the connection next read its answer, within `$within`
     * seconds, and an Error answering it that `$tolerated` does not accept, or no answer in time, closes the
     * connection before any answer behind it is delivered.
     *
     * @internal
     *
     * @param array<string, mixed> $parameters
     * @param ?\Closure(ServerException): bool $tolerated an Error that leaves the connection serving
     */
    public function leaveStatement(string $text, array $parameters, float $within, string $why, ?\Closure $tolerated = null): void
    {
        $end = $this->startOperation(Operation::statement($this->namespace(), $this->url->host, $this->url->port, $text));
        try {
            $pending = $this->link->execute($text, $parameters, null, true, false, false, own: true);
        } catch (\Throwable $error) {
            $end?->__invoke($error);
            if (!Failures::endedSession($error)) {
                $this->link->close(new ConnectionClosedException(\sprintf('The %s could not be sent, so the connection is closed.', $text), 0, $error));
            }
            return;
        }
        $pending->closesOnError = $why;
        $pending->tolerates = $tolerated;
        $pending->whenSettled = static function (Pending $pending) use ($end): void {
            try {
                $pending->outcome();
                $end?->__invoke(null);
            } catch (\Throwable $error) {
                $end?->__invoke($error);
            }
        };
        $this->link->leave($pending, null, $within);
    }

    /**
     * From a destructor, as a lease given back does, reset the session with a ResetSession written and nothing read;
     * its request, which whoever runs the connection next reads within `$within` seconds, or null when the connection
     * took none.
     *
     * @internal
     */
    public function leaveReset(float $within): ?Pending
    {
        try {
            $pending = $this->link->reset(false);
        } catch (\Throwable) {
            return null;
        }
        $this->link->leave($pending, null, $within);
        return $pending;
    }

    /**
     * Whether the connection's session ended, so it runs no further statement.
     *
     * @internal
     */
    public function isEnded(): bool
    {
        return !$this->link->isOpen() || $this->link->core->state() !== Protocol\ConnectionState::Open;
    }

    /** @internal */
    public function link(): Link
    {
        return $this->link;
    }

    /**
     * Begin measuring an operation through the connection's telemetry; null without one.
     *
     * @internal
     *
     * @return ?\Closure(?\Throwable): void
     */
    public function startOperation(Operation $operation): ?\Closure
    {
        return $this->link->options->telemetry?->startOperation($operation);
    }

    /**
     * Refuse, before it is sent, a statement whose first word, past comments and the white space MQL skips, is not
     * `SUBSCRIBE` in some case, as the lexer reads keywords.
     *
     * @internal
     *
     * @param \Closure(\Throwable): \Throwable $refuse
     */
    public static function checkSubscribe(string $text, \Closure $refuse): void
    {
        $word = Mql\Scanner::leadingWord($text);
        if ($word === null || strtoupper($word) !== 'SUBSCRIBE') {
            throw $refuse(new ValueException('subscribe runs a SUBSCRIBE statement; run any other statement with execute or query.'));
        }
    }

    /**
     * A statement's text and its parameters, a `Statement`'s own joined with those given beside it.
     *
     * @internal
     *
     * @param array<array-key, mixed> $parameters
     *
     * @return array{string, array<array-key, mixed>}
     */
    public static function compile(string|Statement $statement, array $parameters): array
    {
        if (\is_string($statement)) {
            return [$statement, $parameters];
        }
        foreach (array_keys($parameters) as $name) {
            if (\array_key_exists($name, $statement->parameters)) {
                throw new ValueException(\sprintf('The parameter @%s is bound by the statement and beside it.', $name));
            }
        }
        return [$statement->text, $statement->parameters + $parameters];
    }

    /**
     * @param array<array-key, mixed> $parameters
     */
    private function submit(string $text, array $parameters, ?RequestOptions $options, ?CancelHandle $cancel, bool $discard, bool $subscribe, bool $own, ?Uuid $commits, bool $followedUp): Pending
    {
        if ($cancel?->isCancelled() === true) {
            throw new CancelledException('The statement was cancelled before it was sent, so it had no effect.', false);
        }
        return $this->link->execute($text, $parameters, $options, $discard, $subscribe, own: $own, commits: $commits, followedUp: $followedUp);
    }

    /**
     * The options of a statement for this connection's server: declared to only read, when its `reads`, or for a query
     * those of the connection, say so and the server is of a group.
     */
    private function declaring(?RequestOptions $options, bool $query, bool $own): ?RequestOptions
    {
        $given = $options?->reads === null ? null : Reads::of($options->reads);
        if ($own) {
            if ($given !== null && $given !== Reads::Writable) {
                throw new ValueException('A transaction runs on the server that takes writes, so its statements declare no reads of their own.');
            }
            return $options?->declared(null);
        }
        $group = $this->link->core->serverGroup();
        $after = $options?->after === null ? null : Position::parse($options->after);
        if ($after !== null && ($group === null || !$after->isOf($group->groupId, $this->database))) {
            throw new ValueException('A position to read after belongs to the server group and the database it was told of.');
        }
        $reads = $given ?? ($query && !$this->link->core->sessionState()->holdsTransaction() ? $this->reads : Reads::Writable);
        if ($group === null || $reads === Reads::Writable) {
            return $options?->declared(null);
        }
        $stalenessMs = $options?->staleness !== null ? Staleness::of($options->staleness) : $this->stalenessMs;
        $member = $this->link->observer();
        $bounds = $member instanceof Member
            ? $member->bounds($reads, $stalenessMs, $after)
            : new ReadBounds($stalenessMs ?? 0, $stalenessMs === null ? -1 : $after->value ?? -1);
        return ($options ?? new RequestOptions())->declared($bounds);
    }

    /**
     * Wait until `$until` holds, the request's settlement by default, cancelling the request when its deadline passes
     * or its handle is cancelled and then waiting for its answer within the grace.
     *
     * @param ?\Closure(): bool $until
     */
    private function settle(Pending $pending, ?float $deadline, ?CancelHandle $cancel, ?\Closure $until = null): void
    {
        $until ??= static fn(): bool => $pending->isSettled();
        while (!$until()) {
            if ($pending->cancelled === null) {
                if ($cancel?->isCancelled() === true) {
                    $this->link->cancel($pending, Pending::HANDLE);
                    continue;
                }
                if ($deadline !== null && $this->link->waiter->now() >= $deadline) {
                    $this->link->cancel($pending, Pending::TIMEOUT);
                    continue;
                }
                $this->link->await($until, $deadline, $cancel);
                continue;
            }
            $this->link->await($until, $pending->graceDeadline);
        }
    }

    /**
     * Wait for a batch's statement at `$index`; when the batch's deadline passes or its handle is cancelled, every
     * statement from it on is cancelled at once, so those still waiting for room in the window are withdrawn before
     * the room its answer frees lets them be written, and those the server queued are cancelled before it runs them.
     *
     * @param list<Pending> $requests
     */
    private function settleInBatch(array $requests, int $index, ?float $deadline, ?CancelHandle $cancel): void
    {
        $pending = $requests[$index];
        while (!$pending->isSettled()) {
            if ($pending->cancelled === null) {
                $why = $cancel?->isCancelled() === true ? Pending::HANDLE : ($deadline !== null && $this->link->waiter->now() >= $deadline ? Pending::TIMEOUT : null);
                if ($why !== null) {
                    // The last first: a statement queued behind the running one is reached before the running one
                    // ends and the server starts the next.
                    foreach (array_reverse(\array_slice($requests, $index)) as $request) {
                        $this->link->cancel($request, $why);
                    }
                    continue;
                }
                $this->link->await(static fn(): bool => $pending->isSettled(), $deadline, $cancel);
                continue;
            }
            $this->link->await(static fn(): bool => $pending->isSettled(), $pending->graceDeadline);
        }
    }

    /**
     * @param list<array{string, array<array-key, mixed>}> $statements
     *
     * @return list<Outcome>
     */
    private function runBatch(array $statements, ?Isolation $isolation, ?float $timeout, ?CancelHandle $cancel, ?Lease $lease, BatchProgress $progress): array
    {
        // An empty batch sends nothing, not even its BEGIN TRANSACTION.
        if ($statements === []) {
            return [];
        }
        // A lease given back meanwhile ended the batch: its connection may already be the next holder's.
        $released = static fn(): bool => $lease?->isReleased() === true;
        foreach ($statements as $index => [$text, $parameters]) {
            try {
                $this->link->core->check($text, $parameters);
            } catch (\Throwable $error) {
                throw new BatchException($index, [], $error);
            }
        }
        $deadline = self::deadline($this->link, $timeout);
        if ($released()) {
            throw new BatchException(-1, [], Lease::releasedError());
        }
        $begin = null;
        try {
            $transaction = $this->run(Isolation::beginText($isolation), [], null, $deadline === null ? null : max(0.001, $deadline - $this->link->waiter->now()), $cancel, false, $begin, own: true)->transactionId;
        } catch (CancelledException $error) {
            throw $error;
        } catch (\Throwable $error) {
            throw new BatchException(-1, [], $error);
        } finally {
            $progress->begun = $begin?->wasSent() === true;
        }
        // Every statement is queued at once: the core writes each as the pending-request window has room.
        $requests = [];
        $failedAt = null;
        $failure = null;
        if ($released()) {
            [$failedAt, $failure, $statements] = [0, Lease::releasedError(), []];
        }
        foreach ($statements as $index => [$text, $parameters]) {
            try {
                $requests[] = $this->link->execute($text, $parameters, null, true, own: true);
            } catch (\Throwable $error) {
                [$failedAt, $failure] = [$index, $error];
                break;
            }
        }
        // One that fails stops the batch, rather than one behind it that could not be sent any more.
        $outcomes = [];
        foreach ($requests as $index => $request) {
            try {
                $this->settleInBatch($requests, $index, $deadline, $cancel);
                $outcomes[] = $request->outcome();
            } catch (\Throwable $error) {
                [$failedAt, $failure] = [$index, $error];
                break;
            }
        }
        if ($failure !== null && $failedAt !== null) {
            // The statements not written are withdrawn, the written ones each get a CancelRequest, their answers are
            // read, and the transaction is rolled back.
            $rest = \array_slice($requests, $failedAt + 1);
            foreach (array_reverse($rest) as $request) {
                $this->link->cancel($request, Pending::BATCH);
            }
            foreach ($rest as $request) {
                $this->link->await(static fn(): bool => $request->isSettled(), $request->graceDeadline);
            }
            if (!$released()) {
                $progress->mayHold = Failures::answeredRollback($this->rollbackIfHeld());
            }
            // Neither a batch's error nor a cancellation, which says that nothing took effect.
            $lost = self::commitInDoubt($requests, $failedAt);
            if ($lost !== null) {
                throw self::batchInDoubt($lost);
            }
            if ($failure instanceof CancelledException) {
                throw $failure;
            }
            throw new BatchException($failedAt, $outcomes, $failure);
        }
        if ($released()) {
            throw new BatchException(\count($statements), $outcomes, Lease::releasedError());
        }
        $pending = null;
        try {
            $left = $deadline === null ? null : max(0.001, $deadline - $this->link->waiter->now());
            $this->run('COMMIT', [], null, $left, $cancel, false, $pending, own: true, commits: self::heldAfter($transaction, $outcomes));
        } catch (\Throwable $error) {
            $progress->committed = $pending !== null && $pending->wasSent();
            if (!$released()) {
                $progress->mayHold = Failures::answeredRollback($this->rollbackIfHeld());
            }
            // A batch's error says that nothing of it committed, which nobody can tell here.
            if ($error instanceof TransactionOutcomeUnknownException || $error instanceof CancelledException
                || ($error instanceof ServerException && $error->errorCode === ServerException::COMMIT_OUTCOME_UNKNOWN)) {
                throw $error;
            }
            if (Failures::mayHaveCommitted($error, $progress->committed)) {
                throw self::batchInDoubt($error);
            }
            throw new BatchException(\count($statements), $outcomes, $error);
        }
        return $outcomes;
    }

    /**
     * The transaction the session holds after the statements of a batch were answered so, into which the batch's last `COMMIT`
     * is sent: the one the batch began, `$begun`, unless statements of the batch ended it and began another, whose answer
     * names it. Null when the session holds none of its own, so that none ended before is named.
     *
     * @param list<Outcome> $outcomes
     */
    private static function heldAfter(?Uuid $begun, array $outcomes): ?Uuid
    {
        $held = $begun;
        foreach ($outcomes as $outcome) {
            $held = $outcome->sessionState->holdsTransaction() ? $outcome->transactionId ?? $held : null;
        }
        return $held;
    }

    /**
     * The failure of the connection under the first `COMMIT` among a batch's statements that was written and never answered,
     * from the one the batch stopped at on, null without one. An Error the server answered that one with aborted the transaction,
     * so the `COMMIT` behind it is in no doubt, unlike one behind a query whose rows a cancellation ended early, which aborts
     * nothing. The notice that ends a session fails only requests that never ran.
     *
     * @param list<Pending> $requests
     */
    private static function commitInDoubt(array $requests, int $stoppedAt): ?MnemicException
    {
        $behind = \array_slice($requests, $stoppedAt);
        if ($behind === [] || $behind[0]->terminal instanceof ErrorFrame) {
            return null;
        }
        foreach ($behind as $request) {
            if ($request->written && $request->failure !== null && !$request->failure instanceof ServerException
                && strtoupper(Scanner::leadingWord($request->text ?? '') ?? '') === 'COMMIT') {
                return $request->failure;
            }
        }
        return null;
    }

    /**
     * The connection's failure under a batch's `COMMIT`, written and never answered, that names no transaction: the last one on
     * a connection that does not report unknown commit outcomes, or sent into no transaction, and any among its statements,
     * since the server would say of the one that ended that it committed, and the application would take what stands behind it
     * for saved too. It is the same kind of error, whose message says what running the batch again may do.
     */
    private static function batchInDoubt(\Throwable $error): MnemicException
    {
        $message = 'The connection ended before the batch\'s COMMIT was answered, so the outcome of the commit is unknown, and running the batch again may apply it twice: ' . $error->getMessage();
        return $error instanceof ProtocolException
            ? new ProtocolException($message, 0, $error)
            : new ConnectionLostException($message, 0, $error);
    }

    private function failedOperation(Operation $operation, \Throwable $error): \Throwable
    {
        $end = $this->startOperation($operation);
        $end?->__invoke($error);
        return $error;
    }

    private function namespace(): ?string
    {
        return Text::isBlank($this->database) ? null : $this->database;
    }

    private static function deadline(Link $link, ?float $timeout): ?float
    {
        if ($timeout === null) {
            return null;
        }
        if (!($timeout > 0)) {
            throw new ValueException('A timeout is a number of seconds above zero.');
        }
        return $link->waiter->now() + $timeout;
    }
}
