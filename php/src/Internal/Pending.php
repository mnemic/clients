<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal;

use Mnemic\Exception\CancelledException;
use Mnemic\Exception\MnemicException;
use Mnemic\Exception\RequestTimeoutException;
use Mnemic\Exception\ServerException;
use Mnemic\Exception\TransactionOutcomeUnknownException;
use Mnemic\Internal\Group\Position;
use Mnemic\Outcome;
use Mnemic\Protocol\ConnectOk;
use Mnemic\Protocol\ErrorFrame;
use Mnemic\Protocol\MqlOk;
use Mnemic\Protocol\RequestKind;
use Mnemic\Protocol\ResetOk;
use Mnemic\Protocol\ResultEnd;
use Mnemic\Protocol\Row;
use Mnemic\Protocol\Schema\ResultSchema;
use Mnemic\SessionState;
use Mnemic\Subscription;
use Mnemic\Uuid;

/**
 * One request's answer as it arrives: its result schema, the rows not delivered yet, its terminal frame or the
 * failure that ended it, and whether and why it was cancelled, from which `outcome` reports it by the requests page's
 * cancellation table.
 *
 * @internal
 */
final class Pending
{
    public const string TIMEOUT = 'timeout';
    public const string HANDLE = 'handle';
    public const string STOPPED = 'stopped';
    public const string BATCH = 'batch';

    public ?ResultSchema $schema = null;
    /** @var \SplQueue<array{Row, int}> each undelivered row and the length of its frame's body */
    public readonly \SplQueue $rows;
    /** The bodies of the undelivered rows, which a cancelled request holds only up to its bound. */
    public int $heldBytes = 0;
    /** The rows the answer carried, delivered or dropped. */
    public int $rowCount = 0;
    public ConnectOk|ResetOk|MqlOk|ResultEnd|ErrorFrame|null $terminal = null;
    public ?MnemicException $failure = null;
    /** Whether the request's frame was taken to be written: from its answer, or from the failure that ended it. */
    public bool $written = false;
    /** Why the request was cancelled, one of the constants, or null while it is not. */
    public ?string $cancelled = null;
    /** Whether a cancelled request was withdrawn before it was written, so it never reached the server. */
    public bool $withdrawn = false;
    /** When a cancelled or abandoned request's answer must have ended, or the connection closes. */
    public ?float $graceDeadline = null;
    /**
     * For an answer a destructor or a generator's cleanup left, which nothing reads there, how long it may take once
     * the connection is next run: its grace starts then.
     */
    public ?float $leftFor = null;
    /**
     * What runs once the request settled, outside the routing of its answer, as a left answer's owner learns its end;
     * it reads nothing.
     *
     * @var ?\Closure(self): void
     */
    public ?\Closure $whenSettled = null;
    /**
     * For a statement nobody awaits, such as a dropped transaction's ROLLBACK: why an Error answering it closes the
     * connection, as the Error is routed, before any answer behind it is delivered; null for one that closes nothing.
     */
    public ?string $closesOnError = null;
    /**
     * Which Errors answering it leave the connection serving, as an UNSUBSCRIBE's UNKNOWN_OBJECT does.
     *
     * @var ?\Closure(ServerException): bool
     */
    public ?\Closure $tolerates = null;
    /** Rows nobody will read are counted and dropped as they arrive. */
    public bool $discard = false;
    /** A SUBSCRIBE whose MqlOk makes `$subscription`. */
    public bool $subscribe = false;
    public ?Subscription $subscription = null;
    /**
     * The transaction the request may commit: the one a `COMMIT` ends, or, on a connection that reports unknown commit
     * outcomes, the one the statement names.
     */
    public ?Uuid $commits = null;
    /** Whether such a commit written and never answered is reported as one of unknown outcome. */
    public bool $reportsUnanswered = false;
    /** Whether the caller reads the rows as they arrive, so rows cut short are the connection's failure. */
    public bool $streams = false;
    /** A statement's text. */
    public ?string $text = null;
    /** @var array<string, string|int|bool> the values the server's plugins set on the answer, by name */
    public array $annotations = [];
    /** Whether the statement is a declared read. */
    public bool $declared = false;
    /** Whether the session held a transaction as it was sent. */
    public bool $held = false;
    /** Whether its effect lasts once it is answered: it commits alone, or it is the `COMMIT` of a transaction. */
    public bool $lasts = false;
    /** Whether whoever sent it finds out what became of it, and notes the position of what it wrote. */
    public bool $followedUp = false;
    /** When it was sent, by the clock of the pool's own writes. */
    public int $sentAt = 0;
    /** What the position of its answer is of: the group of the server, and the database. */
    public ?Uuid $group = null;
    public string $database = '';
    private ?ServerException $serverError = null;

    public function __construct(
        public readonly int $id,
        public readonly RequestKind $kind,
    ) {
        $this->rows = new \SplQueue();
    }

    public function isSettled(): bool
    {
        return $this->terminal !== null || $this->failure !== null;
    }

    /**
     * Whether the request reached the stream: an answer arrived, or the failure of a written request ended it.
     */
    public function wasSent(): bool
    {
        return $this->written || $this->terminal !== null || $this->schema !== null;
    }

    /**
     * The settled answer by the committed-outcome rule: an MqlOk, or rows a ResultEnd marks a statement's outcome, are
     * the result even when the request was cancelled; the rows of a cancelled query, an error answering a cancelled
     * request that says it stopped without an outcome, the notice that ended its session, which never ran it to one, and a
     * request withdrawn before it was written are a `CancelledException`, a `RequestTimeoutException` when a timeout
     * cancelled it; any other error is that error, and one that leaves the commit of a transaction the client knows in
     * doubt names it in a `TransactionOutcomeUnknownException`.
     *
     * @throws MnemicException
     */
    public function outcome(): Outcome
    {
        $terminal = $this->terminal;
        if ($terminal instanceof MqlOk) {
            return Outcome::ofMqlOk($terminal, $this->position());
        }
        if ($terminal instanceof ResultEnd) {
            if ($this->cancelled !== null && !$terminal->statementOutcome) {
                throw $this->cancellation(true, null, $terminal->sessionState);
            }
            return Outcome::ofRows($terminal, $this->rowCount, $this->position());
        }
        if ($terminal instanceof ErrorFrame) {
            $error = $this->serverError ??= $this->answeredError($terminal);
            if ($this->cancelled !== null && Failures::answersCancellation($error)) {
                throw $this->cancellation(true, $error, $terminal->sessionState);
            }
            throw $error;
        }
        if ($this->withdrawn) {
            throw $this->cancellation(false, null, null);
        }
        if ($this->failure !== null) {
            if ($this->cancelled !== null && $this->failure instanceof ServerException) {
                throw $this->cancellation($this->written, $this->failure, null);
            }
            // The notice that ends a session fails only requests that never ran.
            if ($this->reportsUnanswered && $this->commits !== null && $this->written && !$this->failure instanceof ServerException && !($this->streams && $this->schema !== null && $this->group === null)) {
                throw TransactionOutcomeUnknownException::unanswered($this->commits, $this->failure);
            }
            throw $this->failure;
        }
        throw new \LogicException('The request has not settled.');
    }

    /** The position its answer told, as text an application passes on, or null when it told none. */
    public function position(): ?string
    {
        $value = $this->annotations['mnemic.position'] ?? null;
        return $this->group === null || !\is_int($value) || $value < 0 || $this->database === ''
            ? null
            : (string) new Position($this->group, $value, $this->database);
    }

    /** The server's error answering the request, when one did. */
    public function serverError(): ?ServerException
    {
        if ($this->terminal instanceof ErrorFrame) {
            return $this->serverError ??= $this->answeredError($this->terminal);
        }
        return null;
    }

    /** The server's error, which names the transaction of a `COMMIT` whose outcome the server cannot know. */
    private function answeredError(ErrorFrame $error): ServerException
    {
        return $this->commits !== null && $error->txId === null && $error->code === ServerException::COMMIT_OUTCOME_UNKNOWN
            ? new TransactionOutcomeUnknownException($error->message, $error->errorClass, $error->code, $this->commits, $error->sessionState)
            : $error->toException();
    }

    private function cancellation(bool $written, ?ServerException $server, ?SessionState $state): CancelledException
    {
        $what = match ($this->cancelled) {
            self::TIMEOUT => 'its timeout passed',
            self::STOPPED => 'its rows were closed before their end',
            self::BATCH => 'its batch stopped at an earlier statement',
            default => 'its cancel handle was cancelled',
        };
        $message = $written
            ? \sprintf('The statement was cancelled: %s.', $what)
            : \sprintf('The statement was withdrawn before it was sent, so it had no effect: %s.', $what);
        return $this->cancelled === self::TIMEOUT
            ? new RequestTimeoutException($message, $written, $server, $state)
            : new CancelledException($message, $written, $server, $state);
    }
}
