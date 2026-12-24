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
use Mnemic\Internal\ConnectPlan;
use Mnemic\Internal\Failures;
use Mnemic\Internal\Link;
use Mnemic\Internal\Pending;
use Mnemic\Internal\Socket;
use Mnemic\Internal\TransactionRunner;
use Mnemic\Protocol\ConnectOk;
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
     * @throws MnemicException
     */
    public static function connect(#[\SensitiveParameter] string|ConnectionUrl $url, ?ConnectionOptions $options = null): self
    {
        $url = \is_string($url) ? ConnectionUrl::parse($url) : $url;
        $options ??= new ConnectionOptions();
        $plan = ConnectPlan::resolve($url, $options);
        if ($plan->user === null) {
            throw new ValueException('The connection names no user: give one in the URL or the options.');
        }
        $link = new Link(Socket::open($url, $options), $options);
        try {
            $pending = $link->connect($plan->database, $plan->user, $plan->password, $plan->sessionParameters);
        } catch (\Throwable $error) {
            $link->close();
            throw $error;
        }
        $answered = $link->await(static fn(): bool => $pending->isSettled(), $link->waiter->now() + $options->connectAnswerTimeout);
        if (!$answered) {
            // A Connect cannot be cancelled: one given up on closes its connection.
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
        return new self($link, $url, $plan->database);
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
     * whose release ends it; a lease given back refuses the `BEGIN TRANSACTION` before it is sent.
     *
     * @internal
     */
    public function beginOn(?Lease $lease, ?Isolation $isolation, ?float $timeout, ?CancelHandle $cancel): Transaction
    {
        $text = Isolation::beginText($isolation);
        if ($lease?->isReleased() === true) {
            throw $this->refuse($text, Lease::releasedError());
        }
        $outcome = $this->run($text, [], null, $timeout, $cancel, true, own: true);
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
     * the `COMMIT` the batch would send next and leaves its `ROLLBACK` to the pool's reset.
     *
     * @internal
     *
     * @param list<string|Statement> $statements
     *
     * @return list<Outcome>
     */
    public function batchOn(?Lease $lease, array $statements, ?Isolation $isolation, ?float $timeout, ?CancelHandle $cancel): array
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
            $outcomes = $this->runBatch($compiled, $isolation, $timeout, $cancel, $lease);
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
     * are as `Link::execute` takes them.
     *
     * @internal
     *
     * @param array<array-key, mixed> $parameters
     * @param-out Pending $pending
     */
    public function run(string|Statement $statement, array $parameters, ?RequestOptions $options, ?float $timeout, ?CancelHandle $cancel, bool $traced, ?Pending &$pending = null, bool $subscribe = false, bool $own = false, ?Uuid $commits = null): Outcome
    {
        [$text, $parameters] = self::compile($statement, $parameters);
        $end = $traced ? $this->startOperation(Operation::statement($this->namespace(), $this->url->host, $this->url->port, $text)) : null;
        try {
            $pending = $this->submit($text, $parameters, $options, $cancel, true, $subscribe, $own, $commits);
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
     * settled. `$own` is as `Link::execute` takes it.
     *
     * @internal
     *
     * @param array<array-key, mixed>       $parameters
     * @param ?\Closure(?\Throwable): void $settled
     * @param-out Pending $pending
     */
    public function rows(string|Statement $statement, array $parameters, ?RequestOptions $options, ?float $timeout, ?CancelHandle $cancel, ?Pending &$pending = null, ?\Closure $settled = null, bool $own = false): Rows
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
            $pending = $this->submit($text, $parameters, $options, $cancel, false, false, $own, null);
            $pending->streams = true;
            $request = $pending;
            $deadline = self::deadline($this->link, $timeout);
            // Rows that arrive after a cancel are held until the answer says whether they are a statement's outcome.
            $this->settle($request, $deadline, $cancel, static fn(): bool => $request->isSettled() || ($request->schema !== null && $request->cancelled === null));
            // An answer without rows, or a cancelled one, is reported here; an error after rows where they are read.
            if ($request->isSettled() && ($request->schema === null || $request->cancelled !== null)) {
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
    private function submit(string $text, array $parameters, ?RequestOptions $options, ?CancelHandle $cancel, bool $discard, bool $subscribe, bool $own, ?Uuid $commits): Pending
    {
        if ($cancel?->isCancelled() === true) {
            throw new CancelledException('The statement was cancelled before it was sent, so it had no effect.', false);
        }
        return $this->link->execute($text, $parameters, $options, $discard, $subscribe, own: $own, commits: $commits);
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
    private function runBatch(array $statements, ?Isolation $isolation, ?float $timeout, ?CancelHandle $cancel, ?Lease $lease): array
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
        try {
            $transaction = $this->run(Isolation::beginText($isolation), [], null, $deadline === null ? null : max(0.001, $deadline - $this->link->waiter->now()), $cancel, false, own: true)->transactionId;
        } catch (CancelledException $error) {
            throw $error;
        } catch (\Throwable $error) {
            throw new BatchException(-1, [], $error);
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
        $outcomes = [];
        foreach ($requests as $index => $request) {
            if ($failure !== null) {
                break;
            }
            try {
                $this->settleInBatch($requests, $index, $deadline, $cancel);
                $outcomes[] = $request->outcome();
            } catch (\Throwable $error) {
                [$failedAt, $failure] = [$index, $error];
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
                $this->rollbackIfHeld();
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
            $this->run('COMMIT', [], null, $left, $cancel, false, $pending, own: true, commits: $transaction);
        } catch (\Throwable $error) {
            if (!$released()) {
                $this->rollbackIfHeld();
            }
            // A batch's error says that nothing of it committed, which nobody can tell here.
            if ($error instanceof TransactionOutcomeUnknownException || $error instanceof CancelledException) {
                throw $error;
            }
            if (Failures::mayHaveCommitted($error, $pending !== null && $pending->wasSent())) {
                throw self::batchInDoubt($error);
            }
            throw new BatchException(\count($statements), $outcomes, $error);
        }
        return $outcomes;
    }

    /**
     * The connection's failure under a batch's `COMMIT`, written and never answered, on a connection that does not report
     * unknown commit outcomes: the same kind of error, whose message says what running the batch again may do.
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
