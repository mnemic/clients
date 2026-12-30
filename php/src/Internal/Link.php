<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal;

use Mnemic\CancelHandle;
use Mnemic\ConnectionOptions;
use Mnemic\Exception\ConnectionClosedException;
use Mnemic\Exception\ConnectionLostException;
use Mnemic\Exception\InvalidOperationException;
use Mnemic\Exception\MnemicException;
use Mnemic\Exception\TimeoutException;
use Mnemic\Internal\Group\SentAgain;
use Mnemic\Protocol\ChangeNotification;
use Mnemic\Protocol\ClientProtocol;
use Mnemic\Protocol\ConnectionState;
use Mnemic\Protocol\ConnectOk;
use Mnemic\Protocol\ErrorFrame;
use Mnemic\Protocol\Event\ConnectionClosed;
use Mnemic\Protocol\Event\ConnectRepeated;
use Mnemic\Protocol\Event\Event;
use Mnemic\Protocol\Event\RequestFailed;
use Mnemic\Protocol\Event\RouteClosed;
use Mnemic\Protocol\Event\RowReceived;
use Mnemic\Protocol\Event\SchemaReceived;
use Mnemic\Protocol\Feature;
use Mnemic\Protocol\MqlOk;
use Mnemic\Protocol\PluginNotification;
use Mnemic\Protocol\Pong;
use Mnemic\Protocol\RequestKind;
use Mnemic\Protocol\RequestOptions;
use Mnemic\Protocol\ResetOk;
use Mnemic\Protocol\ResultEnd;
use Mnemic\Protocol\ServerGroup;
use Mnemic\Protocol\StatementAnnotations;
use Mnemic\Protocol\SubscriptionEnded;
use Mnemic\Protocol\Text;
use Mnemic\SessionParameter;
use Mnemic\SessionState;
use Mnemic\StatementAnswer;
use Mnemic\Subscription;
use Mnemic\Transport\Waiter;
use Mnemic\Uuid;

/**
 * One connection's I/O over its protocol core: it writes what the core queues, reads what the server sends and routes
 * each event to the request, subscription or Ping it belongs to.
 *
 * Nothing reads in the background. A call that needs the connection to progress runs it until its own answer, row
 * or notification arrived, routing everything else it reads on the way; under a waiter that runs other fibers, one
 * fiber at a time runs it and the others wait for what it routes, so a slow reader of rows makes the server wait
 * rather than the memory fill. While a request awaits its answer it reads on past a subscription's bound, which
 * otherwise stops it reading. It sends a Ping once it sent nothing for the heartbeat interval: while a call waits, and
 * on a waiter with timers while nothing does. A cancelled or abandoned request whose answer does not end within the
 * grace, and one whose undelivered rows pass the cancelled-row bound, close the connection. A destructor or a
 * generator's cleanup reads nothing: it writes its request and leaves the answer to whatever runs the connection next,
 * whose grace starts then, and whose owner learns its end through the request's settle hook.
 *
 * @internal
 */
final class Link
{
    /** In how many steps the time for a Pong is counted, so that a process that stood still counts one of them and no more. */
    private const int STEPS = 10;
    /** How many times the time for a Pong what the system still holds of the output may add to it at most. */
    private const int MOST_WAITS = 6;
    private const int READ_STEP = 1_048_576;
    private const int WRITE_CHUNK = 1_048_576;

    public readonly ClientProtocol $core;
    public readonly Waiter $waiter;
    private string $out = '';
    private int $outOffset = 0;
    /** @var array<int, Pending> the requests still awaiting their terminal frame */
    private array $pending = [];
    /** @var array<array-key, Subscription> */
    private array $subscriptions = [];
    /** @var \SplQueue<PingWait> */
    private readonly \SplQueue $pings;
    private bool $pumping = false;
    /** @var list<?\Fiber<mixed, mixed, mixed, mixed>> the fiber, or none for the program itself, that runs the handler of statement answers */
    private array $reporting = [];
    private bool $open = true;
    private bool $closedHere = false;
    private ?MnemicException $end = null;
    private float $lastSend;
    private float $lastReceive;
    /** The transaction of the session's own that the answers read so far named last. */
    private ?Uuid $ownTransaction = null;
    /** Whether a statement that awaits its answer may have ended the transaction the session held, as a `ROLLBACK` does. */
    private bool $mayHaveEnded = false;
    /** How often something was read. */
    private int $heard = 0;
    private ?string $heartbeat = null;
    /** Wakes the fiber running the connection, to write what another fiber queued. */
    private readonly object $runner;
    /** Wakes the fibers waiting for what the running fiber routes. */
    private readonly object $waiting;
    /** @var list<\Closure(): void> what must run once the running fiber let go, such as giving a lease back */
    private array $after = [];
    private int $dispatching = 0;
    private bool $runningAfter = false;
    /** Who is told of the server's group, or null while nobody follows it. */
    private ?Observer $observer = null;
    /** Whether each statement asks for its commit's outcome and names its transaction. */
    private bool $reports;
    /** The database bound, which a position is of. */
    private string $database = '';
    /** Whether a request that awaits its answer finds out whether the server still answers, and by which times, in seconds. */
    private float $pingEvery = 0.0;
    private float $pongWithin = 0.0;
    /** Whether a silent server was asked by a Ping that nothing answered yet. */
    private bool $probed = false;
    /** The Ping it was asked by, and how long it may be silent then, in seconds. */
    private ?PingWait $asked = null;
    private float $patience = 0.0;
    /** How much of the time for its Pong has passed in silence, and until when that is counted, in seconds. */
    private float $silence = 0.0;
    private float $countedAt = 0.0;
    /**
     * What the system took of the output at once, when it took no more, what it took after that, and until when some of it
     * is likely to wait there: megabytes, on a line that may be slow.
     */
    private int $swallowed = 0;
    private ?float $fullAt = null;
    private int $drained = 0;
    private float $leavesUntil = 0.0;
    /** When the connection last began to await an answer. */
    private float $awaitsSince = 0.0;
    /** The bytes the stream took, and how many of them it takes until the Ping a silent server is asked with has left. */
    private int $taken = 0;
    private int $probeLeaves = 0;

    public function __construct(
        private readonly Socket $socket,
        public readonly ConnectionOptions $options,
    ) {
        $this->core = new ClientProtocol();
        $this->reports = $options->reportUnknownCommitOutcomes;
        $this->waiter = $options->waiter;
        $this->pings = new \SplQueue();
        $this->runner = new \stdClass();
        $this->waiting = new \stdClass();
        $this->lastSend = $this->lastReceive = $this->waiter->now();
        $interval = $options->heartbeatInterval;
        if ($interval > 0) {
            $link = \WeakReference::create($this);
            $this->heartbeat = $this->waiter->repeat(max(0.05, $interval / 4), static function () use ($link): void {
                $link->get()?->idleTick();
            });
        }
    }

    public function __destruct()
    {
        if ($this->heartbeat !== null) {
            $this->waiter->cancelRepeat($this->heartbeat);
        }
    }

    /** The server as a URL's authority writes it. */
    public function address(): string
    {
        return $this->socket->address;
    }

    /**
     * Whether the stream is still open; a connection whose session the server ended is not.
     */
    public function isOpen(): bool
    {
        return $this->open && !$this->socket->isInherited();
    }

    /** Why the connection ended, when a failure ended it. */
    public function end(): ?MnemicException
    {
        return $this->end ?? $this->core->error();
    }

    /** Whether a request on the connection still awaits its terminal frame. */
    public function isBusy(): bool
    {
        return $this->pending !== [] || $this->core->pendingRequests() > 0;
    }

    /** How long ago the server last sent anything, in seconds. */
    public function quietFor(): float
    {
        return $this->waiter->now() - $this->lastReceive;
    }

    /**
     * Send a statement; unless `$read`, it is written as far as the stream takes it now and nothing is read. `$own` marks
     * a statement a transaction or a batch sends in or around its transaction, and `$commits` is the transaction its
     * `COMMIT` ends: on a connection that reports unknown commit outcomes, any other names a fresh transaction when it
     * commits in one of its own. `$followedUp` marks one whose lost answer the caller asks about, and `$listed` one of a
     * batch's list, which saves something by itself while the session holds nothing.
     *
     * @param array<array-key, mixed> $parameters
     */
    public function execute(string $mql, array $parameters, ?RequestOptions $options, bool $discard = false, bool $subscribe = false, bool $read = true, bool $own = false, ?Uuid $commits = null, bool $followedUp = false, bool $listed = false): Pending
    {
        $this->refuseHandler();
        $reports = $this->reports;
        $this->mayHaveEnded = $this->mayHaveEnded && $this->core->pendingRequests() > 0;
        $alone = $options?->maxStalenessMs === null && $this->commitsAlone();
        if ($reports) {
            $options = ($options ?? new RequestOptions())->reporting($alone && !$own ? self::freshTransaction() : null);
        }
        $pending = new Pending($this->core->execute($mql, $parameters, $options), RequestKind::ExecuteMql);
        $pending->declared = $options?->maxStalenessMs !== null;
        $pending->text = $mql;
        $byItself = $this->observer !== null && !$this->holdsNothing() && SentAgain::maySave([$mql]);
        $pending->lasts = ($alone && (!$own || $listed)) || $commits !== null || $this->mayHaveEnded || ($byItself && !SentAgain::isRollback($mql));
        $this->mayHaveEnded = $this->mayHaveEnded || $byItself;
        $pending->followedUp = $followedUp;
        $pending->group = $this->core->serverGroup()?->groupId;
        $pending->database = $this->database;
        $this->observer?->sent($pending);
        $pending->commits = $commits ?? ($reports ? $options?->transactionId : null);
        $pending->reportsUnanswered = $reports;
        $pending->discard = $discard;
        $pending->subscribe = $subscribe;
        return $this->track($pending, $read);
    }

    /**
     * Send a Connect, which asks for every feature the core reads and, unless `$through`, to be served by this very
     * server: otherwise it may carry the session on to the one that takes writes.
     *
     * @param list<SessionParameter> $sessionParameters
     */
    public function connect(string $database, string $user, #[\SensitiveParameter] string $password, array $sessionParameters, bool $through = false): Pending
    {
        $this->database = Text::isBlank($database) ? '' : $database;
        $features = Feature::READ | ($through ? 0 : Feature::ServedHere->value);
        return $this->track(new Pending($this->core->connect($database, $user, $password, $features, $sessionParameters), RequestKind::Connect));
    }

    /** Have `$observer` told, from now on, of what the connection learns of its server's group, or nobody. */
    public function observedBy(?Observer $observer): void
    {
        $this->observer = $observer;
    }

    public function observer(): ?Observer
    {
        return $this->observer;
    }

    /**
     * The connection is one of a pool that follows a server group: every statement asks for its commit's outcome, and one
     * that awaits its answer sends a Ping every `$pingEvery` seconds the server is silent, whose Pong must come within
     * `$pongWithin`.
     */
    public function follow(float $pingEvery, float $pongWithin): void
    {
        $this->reports = true;
        $this->pingEvery = $pingEvery;
        $this->pongWithin = $pongWithin;
    }

    /** The connection is one of its own again, as the options made it. */
    public function unfollow(): void
    {
        $this->reports = $this->options->reportUnknownCommitOutcomes;
        $this->pingEvery = $this->pongWithin = 0.0;
        $this->probed = false;
    }

    /** Ask now whether the server still answers, when something awaits an answer of it. */
    public function probe(?float $within = null): void
    {
        $within ??= $this->pongWithin;
        if (!$this->open || $this->pongWithin <= 0.0 || ($this->probed && $within >= $this->patience) || !$this->isBusy() || $this->core->state() !== ConnectionState::Open) {
            return;
        }
        $this->patience = $within;
        $this->countedAt = $this->waiter->now();
        $this->silence = min(0.0, $this->countedAt - $this->leavesUntil);
        if (!$this->probed) {
            $this->probed = true;
            $this->probeLeaves = \PHP_INT_MAX;
            $this->asked = $this->ping();
            $this->probeLeaves = $this->taken + \strlen($this->out) - $this->outOffset;
        }
        $this->waiter->notify($this->runner);
    }

    /** A number that grows with everything read, for one who asks whether something arrived since. */
    public function heard(): int
    {
        return $this->heard;
    }

    /** Read what already arrived, waiting for nothing, when nothing else runs the connection. */
    public function readNow(): void
    {
        if (!$this->pumping && $this->dispatching === 0) {
            $this->readAvailable();
            $this->runAfter();
        }
    }

    /** @return resource */
    public function stream(): mixed
    {
        return $this->socket->stream();
    }

    /** Send a ResetSession; unless `$read`, it is written as far as the stream takes it now and nothing is read. */
    public function reset(bool $read = true): Pending
    {
        return $this->track(new Pending($this->core->resetSession(), RequestKind::ResetSession), $read);
    }

    /** Send a Ping, whose Pong the returned wait records. */
    public function ping(): PingWait
    {
        $wait = new PingWait($this->waiter->now());
        $this->core->ping(pack('J', hrtime(true)));
        $this->pings->enqueue($wait);
        $this->flush();
        return $wait;
    }

    /**
     * Cancel a request: one still waiting for room in the window is withdrawn and never sent, a written one gets one
     * CancelRequest, and its answer then must end within the grace. Its answer decides what it reports. Unless
     * `$read`, the CancelRequest is written as far as the stream takes it now and nothing is read.
     */
    public function cancel(Pending $pending, string $why, bool $read = true): void
    {
        if ($pending->isSettled() || $pending->cancelled !== null) {
            return;
        }
        $pending->cancelled = $why;
        if ($this->core->withdraw($pending->id)) {
            $pending->withdrawn = true;
            $pending->failure = new ConnectionClosedException('The statement was withdrawn before it was written.');
            unset($this->pending[$pending->id]);
            $this->settled($pending);
            return;
        }
        $pending->graceDeadline ??= $this->waiter->now() + $this->options->cancelGrace;
        try {
            $sent = $this->core->cancel($pending->id);
        } catch (MnemicException) {
            $sent = false;
        }
        if ($sent && $read) {
            $this->flush();
        } elseif ($sent) {
            $this->send();
        }
    }

    /**
     * Leave an answer to whoever runs the connection next, reading nothing, as a destructor and a generator's cleanup
     * do: its rows are dropped as they arrive, it is cancelled when `$why` says why, and it may take `$within` seconds,
     * the cancellation grace by default, from when the connection is next run, after which the connection closes.
     */
    public function leave(Pending $pending, ?string $why, ?float $within = null): void
    {
        $pending->discard = true;
        $this->givenUp($pending);
        if ($why !== null) {
            $this->cancel($pending, $why, false);
        }
        if (!$pending->isSettled()) {
            $pending->leftFor = $within ?? $this->options->cancelGrace;
            $pending->graceDeadline = null;
        }
    }

    /** The caller waits for the answer no more, whatever it will say. */
    public function givenUp(Pending $pending): void
    {
        if (!$pending->isSettled()) {
            $this->observer?->givenUp($pending);
        }
    }

    /**
     * Read an answer nobody will take to its terminal frame within the grace, dropping its rows, so the connection
     * serves the requests behind it; its outcome is lost to the caller.
     */
    public function abandon(Pending $pending): void
    {
        $pending->discard = true;
        while (!$pending->rows->isEmpty()) {
            $pending->rows->dequeue();
        }
        $pending->heldBytes = 0;
        if (!$pending->isSettled() && $pending->graceDeadline === null) {
            $pending->graceDeadline = $this->waiter->now() + $this->options->cancelGrace;
        }
    }

    /** Take a row the answer holds undelivered, or null when none is waiting. */
    public function takeRow(Pending $pending): ?\Mnemic\Protocol\Row
    {
        if ($pending->rows->isEmpty()) {
            return null;
        }
        [$row, $size] = $pending->rows->dequeue();
        $pending->heldBytes -= $size;
        return $row;
    }

    /** A subscription stops being routed, as once its UNSUBSCRIBE was answered. */
    public function release(Subscription $subscription): void
    {
        unset($this->subscriptions[$subscription->id()]);
        $this->core->releaseSubscription($subscription->id());
        $this->readsMayResume();
    }

    /**
     * Wake the fiber that runs the connection, so it decides again whether to read: a request awaiting its answer, or
     * a subscription with room below its bound, lets one whose reads paused read on.
     */
    public function readsMayResume(): void
    {
        if ($this->pumping) {
            $this->waiter->notify($this->runner);
        }
    }

    /**
     * Run `$task` once nothing runs the connection or routes its events, at once when nothing does: a task that uses
     * the connection, such as giving a lease back, never runs inside the routing of an event.
     */
    public function afterwards(\Closure $task): void
    {
        $this->after[] = $task;
        $this->runAfter();
    }

    /**
     * Run the connection until `$done` holds, `$deadline` passes or `$cancel` is cancelled; whether `$done` holds.
     *
     * @param \Closure(): bool $done
     */
    public function await(\Closure $done, ?float $deadline = null, ?CancelHandle $cancel = null): bool
    {
        while (true) {
            if (self::holds($done) || !$this->isOpen()) {
                return self::holds($done);
            }
            $this->startGraces();
            $this->expireGraces();
            if (self::holds($done) || !$this->isOpen()) {
                return self::holds($done);
            }
            if (($deadline !== null && $this->waiter->now() >= $deadline) || $cancel?->isCancelled() === true) {
                return false;
            }
            if ($this->pumping) {
                try {
                    // Another fiber runs the connection; what it routes wakes this one.
                    $this->waiter->wait(null, 0, $this->wakeAt($deadline), $cancel, $this->waiting);
                } catch (\FiberError) {
                    // A destructor on PHP 8.3 cannot let the fiber that runs the connection go on, so it runs the
                    // connection itself, blocking, while that fiber stays suspended in its wait.
                    $this->step($deadline, $cancel);
                    $this->waiter->notify($this->waiting);
                    $this->waiter->notify($this->runner);
                }
                continue;
            }
            $this->pumping = true;
            try {
                $this->step($deadline, $cancel);
            } finally {
                $this->pumping = false;
                $this->waiter->notify($this->waiting);
                $this->runAfter();
            }
        }
    }

    /**
     * Close the connection here: every request still awaiting its answer fails, the subscriptions end, quietly or
     * with `$why` when a failure closed it, and the stream closes after a TLS close_notify.
     */
    public function close(?MnemicException $why = null): void
    {
        // Closed by whoever holds it, it says nothing of the server.
        $this->closedHere = $why === null || $why instanceof ConnectionClosedException;
        if ($why !== null) {
            $this->end ??= $why;
            foreach ($this->subscriptions as $subscription) {
                $subscription->end($why);
            }
            $this->subscriptions = [];
        }
        if ($this->core->state() === ConnectionState::Open || $this->core->state() === ConnectionState::Terminated) {
            $this->dispatch($this->core->close($why));
        }
        $this->shut();
        $this->runAfter();
    }

    /** What a connection nothing runs waits for, until `$until`, before `flush` has it go on. */
    public function waitsFor(float $until): StreamWait
    {
        return new StreamWait([$this->socket->stream()], Waiter::READ | ($this->hasOutput() ? Waiter::WRITE : 0), $until);
    }

    /** Hand the core's queued frames to the stream, after reading what already arrived, which may be its end. */
    public function flush(): void
    {
        if (!$this->open) {
            return;
        }
        // A stream the server already ended fails the requests not written yet as never sent, rather than unknown.
        $this->readAvailable();
        if (!$this->open) {
            return;
        }
        $this->take();
        $this->writeSome();
        if ($this->pumping && $this->hasOutput()) {
            $this->waiter->notify($this->runner);
        }
        $this->runAfter();
    }

    /**
     * @param \Closure(): bool $done
     */
    private static function holds(\Closure $done): bool
    {
        return $done();
    }

    /**
     * Whether a statement sent now commits in a transaction of its own: the session holds no transaction, joined
     * transaction or migration, as the answer read last reports it, and no request awaits its answer, which could change
     * what the session holds before the statement runs. A named statement the session runs inside a transaction is
     * refused and ends it, and a statement's text never decides.
     */
    private function commitsAlone(): bool
    {
        return $this->core->pendingRequests() === 0 && $this->holdsNothing();
    }

    /** Whether the session holds no transaction, joined transaction or migration, as the last answer reports it. */
    private function holdsNothing(): bool
    {
        return ($this->core->sessionState()->bits & (SessionState::TRANSACTION | SessionState::JOINED_TRANSACTION | SessionState::MIGRATION)) === 0;
    }

    /**
     * The transaction the session holds, one it began, as the answers read so far name it, or null when it holds none, also
     * when it only joined one. A `COMMIT` sent now, with no request unanswered, ends that one.
     */
    public function heldTransaction(): ?Uuid
    {
        return $this->core->sessionState()->holdsTransaction() ? $this->ownTransaction : null;
    }

    /** A random identifier, a UUID of version 4. */
    private static function freshTransaction(): Uuid
    {
        $bytes = random_bytes(16);
        $bytes[6] = \chr((\ord($bytes[6]) & 0x0F) | 0x40);
        $bytes[8] = \chr((\ord($bytes[8]) & 0x3F) | 0x80);
        return Uuid::fromBytes($bytes);
    }

    private function track(Pending $pending, bool $read = true): Pending
    {
        if ($this->pending === []) {
            $this->awaitsSince = $this->waiter->now();
            $this->probed = false;
        }
        $this->pending[$pending->id] = $pending;
        if ($read) {
            $this->flush();
        } else {
            $this->send();
        }
        $this->readsMayResume();
        return $pending;
    }

    /** A left answer's grace starts once the connection is run again. */
    private function startGraces(): void
    {
        foreach ($this->pending as $pending) {
            if ($pending->leftFor !== null && $pending->graceDeadline === null) {
                $pending->graceDeadline = $this->waiter->now() + $pending->leftFor;
            }
        }
    }

    /**
     * Close the connection as a left statement's Error is routed, before any answer behind it is delivered: every
     * request still awaiting its answer fails, those whose answers came in the same read included, with an unknown
     * outcome, since the session's end undoes what they did.
     */
    private function closeBehind(ConnectionClosedException $why): void
    {
        $this->close($why);
        foreach ($this->pending as $id => $pending) {
            unset($this->pending[$id]);
            $pending->written = true;
            $pending->failure = new ConnectionClosedException('The connection was closed before the request was answered, so its outcome is unknown.', 0, $why);
            $this->settled($pending);
        }
    }

    /** A request settled: what waits for its end runs once nothing runs the connection or routes its events. */
    private function settled(Pending $pending): void
    {
        if ($pending->kind === RequestKind::ExecuteMql) {
            $this->observer?->settled($pending);
        }
        $hook = $pending->whenSettled;
        if ($hook === null) {
            return;
        }
        $pending->whenSettled = null;
        $this->afterwards(static function () use ($hook, $pending): void {
            $hook($pending);
        });
    }

    private function take(): void
    {
        $data = $this->core->dataToSend();
        if ($data === '') {
            return;
        }
        if ($this->outOffset > 0 && $this->outOffset >= \strlen($this->out)) {
            $this->out = $data;
            $this->outOffset = 0;
            return;
        }
        $this->out .= $data;
    }

    /** Hand the core's queued frames to the stream, as far as it takes them now, reading nothing. */
    private function send(): void
    {
        if (!$this->open) {
            return;
        }
        $this->take();
        $this->writeSome();
        if ($this->pumping && $this->hasOutput()) {
            $this->waiter->notify($this->runner);
        }
    }

    private function hasOutput(): bool
    {
        return $this->outOffset < \strlen($this->out);
    }

    /** In a process forked from the one that opened it, a connection is lost: it stays its parent's, and nothing is sent on it. */
    private function leaveToParent(): void
    {
        if ($this->open && $this->socket->isInherited()) {
            $this->lost(new \RuntimeException('The connection belongs to the process this one was forked from.'));
        }
    }

    private function writeSome(): void
    {
        $this->leaveToParent();
        while ($this->open && $this->hasOutput()) {
            try {
                $written = $this->socket->write(substr($this->out, $this->outOffset, self::WRITE_CHUNK));
            } catch (\RuntimeException $error) {
                $this->lost($error);
                return;
            }
            if ($written <= 0) {
                $this->fullAt ??= $this->waiter->now();
                return;
            }
            $this->fullAt === null ? $this->swallowed += $written : $this->drained += $written;
            $this->outOffset += $written;
            $this->lastSend = $this->waiter->now();
            if ($this->probed && $this->taken < $this->probeLeaves) {
                // The time for its Pong runs from when the last of the Ping left.
                $this->countedAt = $this->lastSend;
                $this->silence = 0.0;
            }
            $this->taken += $written;
        }
        if (!$this->hasOutput()) {
            if ($this->fullAt !== null) {
                // What the system took at first goes as fast as the rest went, by an estimate that is doubled to be safe,
                // and bounded, so that a server that died meanwhile is found out all the same.
                $waits = 2 * $this->swallowed * ($this->lastSend - $this->fullAt) / max(1, $this->drained);
                $this->leavesUntil = $this->lastSend + min($waits, self::MOST_WAITS * $this->pongWithin);
                $this->silence = $this->probed ? min($this->silence, $this->lastSend - $this->leavesUntil) : 0.0;
                $this->fullAt = null;
            }
            $this->swallowed = $this->drained = 0;
            $this->out = '';
            $this->outOffset = 0;
        }
    }

    private function readAvailable(): void
    {
        $this->leaveToParent();
        $read = 0;
        while ($this->open && $read < self::READ_STEP) {
            try {
                $data = $this->socket->read();
            } catch (\RuntimeException $error) {
                $this->lost($error);
                return;
            }
            if ($data === null) {
                $this->dispatch($this->core->receiveEof());
                $this->shut();
                return;
            }
            if ($data === '') {
                return;
            }
            $read += \strlen($data);
            $this->lastReceive = $this->waiter->now();
            $this->heard++;
            // Whatever it sent shows that the server answers. One that another took over from is asked on until its Pong comes,
            // since what it sent may have been on its way for a while.
            $this->probed = $this->probed && $this->patience < $this->pongWithin && $this->asked?->answeredAt === null;
            $this->countedAt = $this->lastReceive;
            $this->silence = min(0.0, $this->lastReceive - $this->leavesUntil);
            $this->dispatch($this->core->receiveData($data));
            if ($this->core->state() !== ConnectionState::Open) {
                // A client that faulted, read the notice of its session's end or saw its reset fail reads nothing more.
                $this->shut();
                return;
            }
        }
    }

    /** One wait for the stream, its writes and reads, and the heartbeat. */
    private function step(?float $deadline, ?CancelHandle $cancel): void
    {
        $this->take();
        $this->writeSome();
        if (!$this->open) {
            return;
        }
        $wake = $this->wakeAt($deadline);
        $heartbeat = null;
        if ($this->options->heartbeatInterval > 0) {
            $heartbeat = $this->lastSend + $this->options->heartbeatInterval;
            $wake = $wake === null ? $heartbeat : min($wake, $heartbeat);
        }
        $silent = $this->silentUntil();
        $wake = $silent === null ? $wake : min($wake ?? $silent, $silent);
        $events = ($this->readPaused() ? 0 : Waiter::READ) | ($this->hasOutput() ? Waiter::WRITE : 0);
        $ready = $this->waiter->wait($events === 0 ? null : $this->socket->stream(), $events, $wake, $cancel, $this->runner);
        if (($ready & Waiter::WRITE) !== 0) {
            $this->writeSome();
        }
        if (($ready & Waiter::READ) !== 0) {
            $this->readAvailable();
        }
        if ($silent !== null && $this->waiter->now() >= $silent) {
            $this->askWhetherItAnswers();
        }
        if ($heartbeat !== null && $this->open && $this->waiter->now() >= $heartbeat && $this->core->state() === ConnectionState::Open) {
            $this->ping();
        }
    }

    /** When a server that stays silent is next asked whether it answers, or given up, or null while nobody asks. */
    private function silentUntil(): ?float
    {
        if ($this->pongWithin <= 0.0 || !$this->isBusy()) {
            return null;
        }
        if (!$this->probed) {
            return max($this->awaitsSince, $this->lastReceive) + $this->pingEvery;
        }
        return $this->countedAt + max(0.0, min($this->patience / self::STEPS, $this->mostSilence() - $this->silence));
    }

    /**
     * How long the server may be silent once it was asked: longer while the Ping waits behind a statement that is being
     * sent, which the stream takes in lumps.
     */
    private function mostSilence(): float
    {
        return $this->patience + ($this->taken < $this->probeLeaves ? $this->pingEvery : 0.0);
    }

    private function askWhetherItAnswers(): void
    {
        $this->readAvailable();
        $silent = $this->silentUntil();
        if (!$this->open || $silent === null || $this->waiter->now() < $silent) {
            return;
        }
        if (!$this->probed) {
            $this->probe();
            return;
        }
        $now = $this->waiter->now();
        $this->silence += min($now - $this->countedAt, $this->patience / self::STEPS);
        $this->countedAt = $now;
        if ($this->silence < $this->mostSilence() - 1e-6) {
            return;
        }
        $this->close(new ConnectionLostException(\sprintf('The server answered no Ping within %.3F s while a request awaited its answer, so the connection is closed.', $this->patience)));
    }

    /** A heartbeat of a waiter with timers: a Ping once the connection sent nothing for the interval, when nothing runs it. */
    private function idleTick(): void
    {
        if (!$this->open || $this->pumping || $this->core->state() !== ConnectionState::Open) {
            return;
        }
        if ($this->waiter->now() - $this->lastSend >= $this->options->heartbeatInterval) {
            $this->ping();
        }
    }

    /** The earlier of a deadline and the end of the first grace still running. */
    private function wakeAt(?float $deadline): ?float
    {
        $wake = $deadline;
        foreach ($this->pending as $pending) {
            if ($pending->graceDeadline !== null) {
                $wake = $wake === null ? $pending->graceDeadline : min($wake, $pending->graceDeadline);
            }
        }
        return $wake;
    }

    /**
     * Whether the connection stops reading: a subscription holds its bound of notifications unread while no request
     * awaits its answer, which the notifications would hold up otherwise.
     */
    private function readPaused(): bool
    {
        if ($this->core->pendingRequests() > 0) {
            return false;
        }
        foreach ($this->subscriptions as $subscription) {
            if ($subscription->unread() >= $this->options->subscriptionBuffer) {
                return true;
            }
        }
        return false;
    }

    /** A cancelled or abandoned request whose answer did not end within the grace closes the connection. */
    private function expireGraces(): void
    {
        $now = $this->waiter->now();
        foreach ($this->pending as $pending) {
            if ($pending->graceDeadline !== null && $now >= $pending->graceDeadline) {
                $grace = $pending->leftFor ?? $this->options->cancelGrace;
                $pending->written = true;
                $pending->failure = new ConnectionLostException(
                    \sprintf('The statement\'s answer did not end within the cancellation grace of %.3F s, so the connection is closed and the statement\'s outcome is unknown.', $grace),
                    0,
                    new TimeoutException(\sprintf('The cancellation grace of %.3F s passed.', $grace)),
                );
                unset($this->pending[$pending->id]);
                $this->settled($pending);
                $this->close($pending->failure);
                return;
            }
        }
    }

    /**
     * @param list<Event> $events
     */
    private function dispatch(array $events): void
    {
        $this->dispatching++;
        try {
            $this->route($events);
        } finally {
            $this->dispatching--;
        }
    }

    /**
     * @param list<Event> $events
     */
    private function route(array $events): void
    {
        foreach ($events as $event) {
            if ($event instanceof RowReceived) {
                $this->row($event);
            } elseif ($event instanceof SchemaReceived) {
                $pending = $this->pending[$event->requestId] ?? null;
                if ($pending !== null) {
                    $pending->schema = $event->schema;
                }
            } elseif ($event instanceof ConnectOk || $event instanceof ResetOk || $event instanceof ResultEnd || $event instanceof ErrorFrame || $event instanceof MqlOk) {
                $pending = $this->pending[$event->requestId] ?? null;
                if ($pending === null) {
                    continue;
                }
                unset($this->pending[$event->requestId]);
                $pending->terminal = $event;
                if (($event instanceof MqlOk || $event instanceof ResultEnd) && !$event->sessionState->holdsTransaction()) {
                    $this->ownTransaction = null;
                } elseif ($event instanceof MqlOk && $event->txId !== null) {
                    $this->ownTransaction = $event->txId;
                }
                $this->answered($pending);
                $this->settled($pending);
                if ($event instanceof ErrorFrame && $pending->closesOnError !== null) {
                    $error = $event->toException();
                    if ($pending->tolerates === null || !($pending->tolerates)($error)) {
                        $this->closeBehind(new ConnectionClosedException($pending->closesOnError, 0, $error));
                        return;
                    }
                }
                if ($event instanceof MqlOk && $pending->subscribe && $event->subscriptionId !== null && $event->subscriptionKind !== null) {
                    // Routed before the next event: the subscription's first push can follow at once.
                    $subscription = new Subscription($this, $event->subscriptionId, $event->subscriptionKind);
                    $this->subscriptions[$event->subscriptionId] = $subscription;
                    $pending->subscription = $subscription;
                }
            } elseif ($event instanceof StatementAnnotations) {
                $pending = $this->pending[$event->requestId] ?? null;
                if ($pending !== null) {
                    $pending->annotations = $event->annotations;
                }
            } elseif ($event instanceof ConnectRepeated) {
                // The Connect went again without what its server does not know: its answer is the second one's.
                $pending = $this->pending[$event->requestId] ?? null;
                unset($this->pending[$event->requestId]);
                if ($pending !== null) {
                    $this->pending[$event->repeatedAs] = $pending;
                }
            } elseif ($event instanceof RequestFailed) {
                $pending = $this->pending[$event->requestId] ?? null;
                if ($pending === null) {
                    continue;
                }
                unset($this->pending[$event->requestId]);
                $pending->failure = $event->error;
                $pending->written = $event->written;
                $this->settled($pending);
            } elseif ($event instanceof ChangeNotification || $event instanceof PluginNotification) {
                ($this->subscriptions[$event->subscriptionId] ?? null)?->deliver($event);
            } elseif ($event instanceof SubscriptionEnded) {
                $subscription = $this->subscriptions[$event->subscriptionId] ?? null;
                unset($this->subscriptions[$event->subscriptionId]);
                $subscription?->end($event->toException());
            } elseif ($event instanceof RouteClosed) {
                $subscription = $this->subscriptions[$event->subscriptionId] ?? null;
                unset($this->subscriptions[$event->subscriptionId]);
                $subscription?->end($event->error);
            } elseif ($event instanceof ServerGroup) {
                $this->observer?->reported($event);
            } elseif ($event instanceof Pong) {
                if (!$this->pings->isEmpty()) {
                    $answered = $this->pings->dequeue();
                    $answered->answered($this->waiter->now());
                    $this->probed = $this->probed && $answered !== $this->asked;
                }
            } elseif ($event instanceof ConnectionClosed) {
                $this->end ??= $event->error;
                $this->shut();
            }
        }
    }

    /**
     * Refuse a request the handler of statement answers makes on the connection that calls it: its answer would wait for
     * frames nobody reads until the handler returns.
     */
    private function refuseHandler(): void
    {
        if (\in_array(\Fiber::getCurrent(), $this->reporting, true)) {
            throw new InvalidOperationException('The handler of statement answers cannot use the connection that calls it: note what the answer says, return, and use the connection afterwards.');
        }
    }

    /** Tell the application of a statement's answer, before the caller that awaits it is released. */
    private function answered(Pending $pending): void
    {
        if ($pending->text === null || $this->options->onStatementAnswered === null) {
            return;
        }
        $this->reporting = [\Fiber::getCurrent()];
        try {
            ($this->options->onStatementAnswered)(new StatementAnswer($pending->text, !$pending->terminal instanceof ErrorFrame, $pending->annotations));
        } catch (\Throwable) {
            // What a handler throws never fails the answer.
        } finally {
            $this->reporting = [];
        }
    }

    private function row(RowReceived $event): void
    {
        $pending = $this->pending[$event->requestId] ?? null;
        if ($pending === null) {
            return;
        }
        $pending->rowCount++;
        if ($pending->discard) {
            return;
        }
        if ($pending->cancelled !== null && $pending->heldBytes + $event->size > $this->options->cancelledRowBytes) {
            // The bound counts the bodies of the rows received and not delivered, until the terminal frame.
            unset($this->pending[$pending->id]);
            $pending->written = true;
            $pending->failure = new ConnectionLostException(\sprintf(
                'The rows of the cancelled statement\'s answer passed the %d bytes the client holds before its terminal frame, so the connection is closed and the statement\'s outcome is unknown.',
                $this->options->cancelledRowBytes,
            ));
            $this->settled($pending);
            $this->close($pending->failure);
            return;
        }
        $pending->rows->enqueue([$event->row, $event->size]);
        $pending->heldBytes += $event->size;
    }

    private function lost(\RuntimeException $error): void
    {
        $this->dispatch($this->core->connectionLost($error));
        $this->shut();
    }

    private function shut(): void
    {
        if (!$this->open) {
            return;
        }
        $this->open = false;
        $this->socket->close();
        $this->out = '';
        $this->outOffset = 0;
        if ($this->heartbeat !== null) {
            $this->waiter->cancelRepeat($this->heartbeat);
            $this->heartbeat = null;
        }
        while (!$this->pings->isEmpty()) {
            $this->pings->dequeue();
        }
        $this->waiter->notify($this->waiting);
        $this->waiter->notify($this->runner);
        if (!$this->closedHere) {
            $this->observer?->ended();
        }
    }

    private function runAfter(): void
    {
        if ($this->pumping || $this->dispatching > 0 || $this->runningAfter) {
            return;
        }
        $this->runningAfter = true;
        try {
            while ($this->after !== []) {
                $task = array_shift($this->after);
                $task();
            }
        } finally {
            $this->runningAfter = false;
        }
    }
}
