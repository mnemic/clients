<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol;

use Mnemic\ErrorClass;
use Mnemic\Exception\ConnectionClosedException;
use Mnemic\Exception\ConnectionLostException;
use Mnemic\Exception\InvalidOperationException;
use Mnemic\Exception\MnemicException;
use Mnemic\Exception\ProtocolException;
use Mnemic\Exception\ValueException;
use Mnemic\Internal\Binary;
use Mnemic\Protocol\Event\ConnectionClosed;
use Mnemic\Protocol\Event\ConnectRepeated;
use Mnemic\Protocol\Event\Event;
use Mnemic\Protocol\Event\RequestFailed;
use Mnemic\Protocol\Event\RouteClosed;
use Mnemic\Protocol\Event\RowReceived;
use Mnemic\Protocol\Event\SchemaReceived;
use Mnemic\Protocol\Internal\ConnectRequest;
use Mnemic\Protocol\Internal\PendingRequest;
use Mnemic\Protocol\Schema\SchemaDecoder;
use Mnemic\SessionParameter;
use Mnemic\SessionState;

/**
 * The state of one client connection, without I/O: requests become bytes to write, and bytes read become events.
 *
 * It owns no socket, timer, fiber or thread, so the same core serves a blocking transport and one that suspends a
 * fiber. A transport calls `connect`, `execute`, `resetSession`, `cancel` and `ping`, writes what `dataToSend` returns,
 * feeds what it reads to `receiveData`, the end of the stream to `receiveEof` and a failure of the stream to
 * `connectionLost`, and acts on the events they return; `close` ends the connection here. A request is written once
 * `dataToSend` returned its frame: one the connection's end meets before that never reached the server.
 *
 * The core keeps every rule of the protocol pages: nonzero request identifiers counting up from 1 and never reused,
 * the pending-request window of 64 requests and 16 MiB of bodies, the frame size limit before and after a Connect
 * succeeded, the answer grammar of each request and the order answers arrive in, the session-state byte and whether
 * any answer since the last Connect or reset reported state, a refused ResetSession, which closes the connection,
 * Pongs matched to the oldest Ping's first 64 bytes, push routing by subscription identifier and the kind its MqlOk
 * named, schema levels that never fall below one read for the bound database, the newest report of the server's group,
 * SessionTerminated and SessionEnded, the
 * answers a server sends only to a session that asked for them, the Connect that goes again without what its server does
 * not know, and the faults that end a connection.
 */
final class ClientProtocol
{
    public const int MAX_PENDING_REQUESTS = 64;
    public const int MAX_PENDING_BYTES = 16_777_216;
    public const int MAX_REQUEST_ID = 0xFFFFFFFF;
    public const string QUEUE_FULL = 'REQUEST_QUEUE_FULL';

    private readonly FrameReader $reader;
    private string $out = '';
    private int $nextId = 1;
    /** @var array<int, PendingRequest> the requests in the window, written or queued in `$out`, oldest first */
    private array $inFlight = [];
    private int $inFlightBytes = 0;
    /** @var \SplQueue<PendingRequest> the requests waiting for room in the window */
    private readonly \SplQueue $deferred;
    /** @var list<PendingRequest> the requests whose frames are in `$out`, which the transport has not taken yet */
    private array $queued = [];
    private ConnectionState $state = ConnectionState::Open;
    private ?MnemicException $end = null;
    /** The notice that ended the session, which fails every later request. */
    private SessionTerminated|SessionEnded|null $notice = null;
    private bool $authenticated = false;
    private bool $bound = false;
    /** The features the last successful Connect asked for, a bit each. */
    private int $features = 0;
    /** The database the last Connect-Ok bound, byte for byte as its Connect named it. */
    private ?string $dbName = null;
    private ?string $serverVersion = null;
    private int $schemaLevel = 0;
    private int $schemaFloor = 0;
    /** The newest report of its group the server that serves the session told. */
    private ?ServerGroup $serverGroup = null;
    private SessionState $sessionState;
    private bool $sessionDirty = false;
    /** @var array<array-key, SubscriptionKind> */
    private array $routes = [];
    /** @var \SplQueue<string> the echoes the Pings awaiting a Pong expect, oldest first */
    private readonly \SplQueue $pings;

    public function __construct()
    {
        $this->reader = new FrameReader();
        $this->deferred = new \SplQueue();
        $this->pings = new \SplQueue();
        $this->sessionState = SessionState::none();
    }

    public function state(): ConnectionState
    {
        return $this->state;
    }

    /** Whether a Connect succeeded on this connection. */
    public function isAuthenticated(): bool
    {
        return $this->authenticated;
    }

    /** Whether the last successful Connect bound a database, rather than opening a server-level connection. */
    public function isBound(): bool
    {
        return $this->bound;
    }

    /** The database the last successful Connect named, as it named it, or null before one succeeded. */
    public function database(): ?string
    {
        return $this->dbName;
    }

    /**
     * The features the last successful Connect asked for, a `Feature` bit each: none once a server refused them and it went
     * again without them.
     */
    public function features(): int
    {
        return $this->features;
    }

    /** The server's release from the last Connect-Ok, for diagnostics only. */
    public function serverVersion(): ?string
    {
        return $this->serverVersion;
    }

    /** The bound database's schema level: from the Connect-Ok, raised by every SchemaChanged and Reset-Ok. */
    public function schemaLevel(): int
    {
        return $this->schemaLevel;
    }

    /**
     * The newest report the server that serves the session told of its group, or null when it told of none: from the
     * Connect-Ok, and from every ServerGroup after it.
     */
    public function serverGroup(): ?ServerGroup
    {
        return $this->serverGroup;
    }

    /** The session state the last terminal answer reported. */
    public function sessionState(): SessionState
    {
        return $this->sessionState;
    }

    /**
     * Whether any answer since the last successful Connect or ResetSession reported a nonzero session state, so a pool
     * resets the session before it hands the connection to another user.
     */
    public function isSessionDirty(): bool
    {
        return $this->sessionDirty;
    }

    /** The requests still awaiting their terminal answer, written or waiting for room in the window. */
    public function pendingRequests(): int
    {
        return \count($this->inFlight) + \count($this->deferred);
    }

    /** Whether every request identifier was used, so the connection can send no further request. */
    public function isExhausted(): bool
    {
        return $this->nextId > self::MAX_REQUEST_ID;
    }

    /**
     * The subscriptions the core routes pushes for, by identifier, with the kind each one's MqlOk named; an identifier
     * that is an integer's decimal text is an int key.
     *
     * @return array<array-key, SubscriptionKind>
     */
    public function subscriptions(): array
    {
        return $this->routes;
    }

    /** Why the connection is no longer open, when it ended on a failure. */
    public function error(): ?MnemicException
    {
        return $this->end;
    }

    /**
     * Queue a Connect, asking for `$features`, a `Feature` bit each, and giving the session parameters the session starts
     * with, any of which make it a ConnectWithSessionParameters; an empty or white-space database name opens a
     * server-level connection. One the server refuses for something it does not know goes again without it, as the event
     * `ConnectRepeated` says. A Connect is refused for what it holds, text that is not strict UTF-8 or too long, or session
     * parameters no server takes, before whether the connection ended.
     *
     * @param array<array-key, SessionParameter> $sessionParameters
     */
    public function connect(string $dbName, string $user, #[\SensitiveParameter] string $password, int $features = 0, array $sessionParameters = []): int
    {
        $connect = new ConnectRequest($dbName, $user, $password, $features, $sessionParameters);
        $body = $connect->body(1);
        $this->checkSize(\strlen($body));
        $this->checkOpen();
        $requestId = $this->allocate();
        return $this->submit(new PendingRequest($requestId, RequestKind::Connect, $connect->opcode()->value, self::withId($body, $requestId), 0, $connect));
    }

    /** Queue a ResetSession, which returns the session to the state a successful Connect leaves. */
    public function resetSession(): int
    {
        $this->checkOpen();
        $requestId = $this->allocate();
        $body = ClientFrames::resetSession($requestId);
        return $this->submit(new PendingRequest($requestId, RequestKind::ResetSession, Opcode::ResetSession->value, $body));
    }

    /**
     * Queue an ExecuteMql, written as soon as the pending-request window has room for it.
     *
     * A statement is refused for what it holds, as `check` refuses it, before whether the connection ended: one the
     * client could never send fails as itself on a connection that ended too, so a transaction never takes it for the
     * connection's end.
     *
     * @param array<array-key, mixed> $parameters each name without its `@`, and its value
     */
    public function execute(string $mql, array $parameters = [], ?RequestOptions $options = null): int
    {
        $body = ClientFrames::executeMql(1, $mql, $parameters, $options);
        $this->checkSize(\strlen($body));
        $this->checkOpen();
        $requestId = $this->allocate();
        return $this->submit(new PendingRequest(
            $requestId,
            RequestKind::ExecuteMql,
            Opcode::ExecuteMql->value,
            self::withId($body, $requestId),
            $options?->flags() ?? 0,
        ));
    }

    /**
     * Ask the server to stop an ExecuteMql still awaiting its answer; whether a CancelRequest was queued.
     *
     * Nothing is sent for a request that is settled, unknown, already cancelled, or a Connect or ResetSession, which
     * cannot be cancelled. The request's own terminal answer settles it. Before a Connect succeeded a CancelRequest
     * would close the connection, so it is refused.
     */
    public function cancel(int $requestId): bool
    {
        $this->checkOpen();
        if (!$this->authenticated) {
            throw new InvalidOperationException('A request cannot be cancelled before a Connect succeeded.');
        }
        $request = $this->inFlight[$requestId] ?? null;
        if ($request === null) {
            foreach ($this->deferred as $waiting) {
                if ($waiting->id === $requestId) {
                    $request = $waiting;
                    break;
                }
            }
        }
        if ($request === null || $request->kind !== RequestKind::ExecuteMql || $request->cancelled) {
            return false;
        }
        $request->cancelled = true;
        if (isset($this->inFlight[$requestId])) {
            // Its frame is queued or written already, so the CancelRequest follows it.
            $this->write(Opcode::CancelRequest->value, ClientFrames::cancelRequest($requestId));
        }
        return true;
    }

    /**
     * Refuse a statement for what it holds, exactly as `execute` refuses it, without queuing it or taking an identifier:
     * text that is not strict UTF-8, a value no parameter carries or a frame over the limit in force. A batch checks
     * every statement so before it sends anything.
     *
     * @param array<array-key, mixed> $parameters each name without its `@`, and its value
     */
    public function check(string $mql, array $parameters = [], ?RequestOptions $options = null): void
    {
        $this->checkSize(\strlen(ClientFrames::executeMql(1, $mql, $parameters, $options)));
    }

    /**
     * Withdraw an ExecuteMql still waiting for room in the pending-request window, which therefore never reaches the
     * server; whether it was withdrawn. It gets no event: its request is over once this returns true. A request in the
     * window was written, or is about to be, and only `cancel` stops it.
     */
    public function withdraw(int $requestId): bool
    {
        $kept = new \SplQueue();
        $found = false;
        foreach ($this->deferred as $waiting) {
            if (!$found && $waiting->id === $requestId && $waiting->kind === RequestKind::ExecuteMql) {
                $found = true;
                continue;
            }
            $kept->enqueue($waiting);
        }
        if ($found) {
            while (!$this->deferred->isEmpty()) {
                $this->deferred->dequeue();
            }
            foreach ($kept as $waiting) {
                $this->deferred->enqueue($waiting);
            }
        }
        return $found;
    }

    /** Queue a Ping; its Pong echoes the payload's first 64 bytes, and Pongs arrive in the order of the Pings. */
    public function ping(string $payload = ''): void
    {
        $this->checkOpen();
        $body = ClientFrames::ping($payload);
        $this->checkSize(\strlen($body));
        $this->pings->enqueue(substr($body, 0, Pong::MAX_ECHO));
        $this->write(Opcode::Ping->value, $body);
    }

    /** Stop routing a subscription, as once its UNSUBSCRIBE was answered; later pushes for it are ignored. */
    public function releaseSubscription(string $subscriptionId): bool
    {
        if (!isset($this->routes[$subscriptionId])) {
            return false;
        }
        unset($this->routes[$subscriptionId]);
        return true;
    }

    /**
     * The bytes to write, in order, which accumulated since the last call. The requests whose frames they hold are
     * written from now on: the transport writes them whatever it reads meanwhile, so a request the connection's end
     * fails afterwards may have run.
     */
    public function dataToSend(): string
    {
        foreach ($this->queued as $request) {
            $request->written = true;
        }
        $this->queued = [];
        $data = $this->out;
        $this->out = '';
        return $data;
    }

    /**
     * Close the connection here: every request still awaiting its answer fails, the subscriptions end without an
     * error, and nothing more is sent. `$why`, the failure the transport closed it for, such as a bound of its own that
     * passed, is what every later request is refused with, as its previous exception; null when the application closed
     * it.
     *
     * @return list<Event>
     */
    public function close(?MnemicException $why = null): array
    {
        if ($this->state !== ConnectionState::Open && $this->state !== ConnectionState::Terminated) {
            return [];
        }
        $this->end ??= $why;
        $events = [];
        // Closing here ends the session's subscriptions as the application's own doing, without an error.
        $this->dropRoutes($events, null);
        $error = new ConnectionClosedException('The connection was closed before the request was answered.');
        $this->failAll(
            $events,
            static fn(): MnemicException => new ConnectionClosedException($error->getMessage()),
            $error,
            static fn(): MnemicException => new ConnectionClosedException('The connection was closed before the request was written.'),
        );
        $this->state = ConnectionState::Closed;
        $this->out = '';
        $events[] = new ConnectionClosed(null);
        return $events;
    }

    /**
     * Feed bytes read from the stream; the events of every frame they complete.
     *
     * @return list<Event>
     */
    public function receiveData(string $data): array
    {
        $events = [];
        if ($this->state === ConnectionState::Faulted || $this->state === ConnectionState::Closed) {
            return $events;
        }
        $this->reader->feed($data);
        try {
            // A connection a frame closed, such as a failed reset, reads nothing behind that frame.
            while ($this->state === ConnectionState::Open || $this->state === ConnectionState::Terminated) {
                $frame = $this->reader->next();
                if ($frame === null) {
                    break;
                }
                $this->receiveFrame($frame[0], $frame[1], $events);
            }
        } catch (ProtocolException $error) {
            $this->fault($error, $events);
        }
        return $events;
    }

    /**
     * The server's stream ended.
     *
     * @return list<Event>
     */
    public function receiveEof(): array
    {
        $events = [];
        if ($this->state === ConnectionState::Faulted || $this->state === ConnectionState::Closed) {
            return $events;
        }
        try {
            $this->reader->endOfStream();
        } catch (ProtocolException $error) {
            $this->fault($error, $events);
            return $events;
        }
        if ($this->state === ConnectionState::Terminated) {
            $this->state = ConnectionState::Closed;
            $events[] = new ConnectionClosed(null);
            return $events;
        }
        $this->endStream(new ConnectionLostException('The server closed the connection before the request was answered.'), $events);
        return $events;
    }

    /**
     * The transport failed: the stream can no longer be read or written.
     *
     * @return list<Event>
     */
    public function connectionLost(\Throwable $cause): array
    {
        $events = [];
        if ($this->state === ConnectionState::Faulted || $this->state === ConnectionState::Closed) {
            return $events;
        }
        $lost = new ConnectionLostException('The connection failed before the request was answered: ' . $cause->getMessage(), 0, $cause);
        $this->endStream($lost, $events);
        return $events;
    }

    private function checkOpen(): void
    {
        // The notice fails every later request, whatever came after it: the stream's end, a fault, the transport's
        // failure or a close.
        if ($this->notice !== null) {
            throw $this->notice->toException();
        }
        if ($this->state === ConnectionState::Open) {
            return;
        }
        if ($this->state === ConnectionState::Faulted) {
            throw new ConnectionClosedException('The connection faulted and is closed.', 0, $this->end);
        }
        throw new ConnectionClosedException('The connection is closed.', 0, $this->end);
    }

    private function allocate(): int
    {
        $requestId = $this->nextId;
        if ($requestId > self::MAX_REQUEST_ID) {
            throw new InvalidOperationException('The connection used every request identifier; open a new connection.');
        }
        $this->nextId = $requestId + 1;
        return $requestId;
    }

    private function checkSize(int $bodyLength): void
    {
        $limit = $this->authenticated ? FrameReader::MAX_FRAME_LENGTH : FrameReader::MAX_UNAUTHENTICATED_FRAME_LENGTH;
        if ($bodyLength + 1 > $limit) {
            throw new ValueException(\sprintf('The frame would be %d bytes long, above the %d in force.', $bodyLength + 1, $limit));
        }
    }

    /**
     * A request's body with its identifier in place of the placeholder it was built with: a request is built, and so
     * refused for what it holds, before it takes an identifier, so a refused request uses none.
     */
    private static function withId(string $body, int $requestId): string
    {
        return Binary::packU32($requestId) . substr($body, 4);
    }

    private function submit(PendingRequest $request): int
    {
        $this->checkSize($request->size);
        $this->deferred->enqueue($request);
        $this->pump();
        return $request->id;
    }

    /** Move waiting requests into the window while it has room, writing each one's frame. */
    private function pump(): void
    {
        while (!$this->deferred->isEmpty() && $this->state === ConnectionState::Open) {
            $request = $this->deferred->bottom();
            if (\count($this->inFlight) >= self::MAX_PENDING_REQUESTS
                || ($this->inFlight !== [] && $this->inFlightBytes + $request->size > self::MAX_PENDING_BYTES)) {
                return;
            }
            $this->deferred->dequeue();
            $this->queued[] = $request;
            $this->inFlight[$request->id] = $request;
            $this->inFlightBytes += $request->size;
            $this->write($request->opcode, $request->body);
            $request->body = '';
            if ($request->cancelled) {
                $this->write(Opcode::CancelRequest->value, ClientFrames::cancelRequest($request->id));
            }
        }
    }

    private function write(int $opcode, string $body): void
    {
        $this->out .= ClientFrames::frame($opcode, $body);
    }

    private function settle(PendingRequest $request, ?SessionState $state): void
    {
        unset($this->inFlight[$request->id]);
        $this->inFlightBytes -= $request->size;
        if ($state !== null) {
            $this->sessionState = $state;
            if (!$state->isEmpty()) {
                $this->sessionDirty = true;
            }
        }
        $this->pump();
    }

    /**
     * @param list<Event> $events
     */
    private function receiveFrame(int $opcode, string $body, array &$events): void
    {
        if ($this->state === ConnectionState::Terminated) {
            throw new ProtocolException(\sprintf('A frame with the opcode 0x%02x follows the notice that ended the session.', $opcode));
        }
        $known = Opcode::tryFrom($opcode);
        if ($known !== null && $known->isCorrelated()) {
            $this->receiveAnswer($known, $body, $events);
            return;
        }
        switch ($known) {
            case Opcode::Pong:
                $pong = Pong::parse($body);
                if ($this->pings->isEmpty()) {
                    throw new ProtocolException('A Pong answers no Ping.');
                }
                if ($pong->echo !== $this->pings->dequeue()) {
                    throw new ProtocolException('A Pong does not echo the payload of the Ping it answers.');
                }
                $events[] = $pong;
                return;
            case Opcode::ChangeNotification:
                $notification = ChangeNotification::parse($body);
                $kind = $notification->sourceCollection === null ? SubscriptionKind::Change : SubscriptionKind::Dependency;
                if ($this->route($notification->subscriptionId, $kind)) {
                    $events[] = $notification;
                }
                return;
            case Opcode::PluginNotification:
                $plugin = PluginNotification::parse($body);
                if ($this->route($plugin->subscriptionId, SubscriptionKind::Plugin)) {
                    $events[] = $plugin;
                }
                return;
            case Opcode::SubscriptionEnded:
                $ended = SubscriptionEnded::parse($body);
                $routed = $this->routes[$ended->subscriptionId] ?? null;
                if ($routed === SubscriptionKind::Plugin) {
                    throw new ProtocolException('A SubscriptionEnded names a plugin subscription, which never gets one.');
                }
                if ($routed !== null) {
                    unset($this->routes[$ended->subscriptionId]);
                    $events[] = $ended;
                }
                return;
            case Opcode::SchemaChanged:
                $changed = SchemaChanged::parse($body);
                if (!$this->bound) {
                    throw new ProtocolException('A SchemaChanged arrived on a connection bound to no database.');
                }
                if ($changed->schemaLevel <= $this->schemaFloor) {
                    throw new ProtocolException(\sprintf(
                        'A SchemaChanged reports level %d, not above the %d already reported.',
                        $changed->schemaLevel,
                        $this->schemaFloor,
                    ));
                }
                $this->schemaFloor = $changed->schemaLevel;
                $this->schemaLevel = $changed->schemaLevel;
                $events[] = $changed;
                return;
            case Opcode::ServerGroup:
                $report = ServerGroup::parse($body);
                if (!$this->asked(Feature::ServerGroup)) {
                    throw new ProtocolException('A ServerGroup arrived on a session that did not ask for it.');
                }
                // A report that is not newer breaks no rule, and says nothing.
                if ($this->serverGroup === null || $this->serverGroup->instance !== $report->instance || $this->serverGroup->number < $report->number) {
                    $this->serverGroup = $report;
                    $events[] = $report;
                }
                return;
            case Opcode::SessionTerminated:
                $this->endSession(SessionTerminated::parse($body), $events);
                return;
            case Opcode::SessionEnded:
                $ended = SessionEnded::parse($body);
                if (!$this->asked(Feature::SessionEnded)) {
                    throw new ProtocolException('A SessionEnded arrived on a session that did not ask for it.');
                }
                $this->endSession($ended, $events);
                return;
            default:
                throw new ProtocolException(\sprintf('0x%02x is no opcode a server sends.', $opcode));
        }
    }

    /**
     * The notice of a session the server ended: every request awaiting its answer fails with it, and no frame follows it.
     *
     * @param list<Event> $events
     */
    private function endSession(SessionTerminated|SessionEnded $notice, array &$events): void
    {
        $this->notice = $notice;
        $events[] = $notice;
        $failure = static fn(): MnemicException => $notice->toException();
        $this->failAll($events, $failure, $notice->toException(), $failure);
        $this->state = ConnectionState::Terminated;
        $this->out = '';
    }

    /** Whether the session's Connect, the last that succeeded, asked for a feature. */
    private function asked(Feature $feature): bool
    {
        return ($this->features & $feature->value) !== 0;
    }

    /** Whether a push reaches a routed subscription; one its subscription's kind does not allow is malformed. */
    private function route(string $subscriptionId, SubscriptionKind $kind): bool
    {
        $known = $this->routes[$subscriptionId] ?? null;
        if ($known === null) {
            return false;
        }
        if ($known !== $kind) {
            throw new ProtocolException(\sprintf('The %s subscription "%s" got a %s push.', $known->name, $subscriptionId, $kind->name));
        }
        return true;
    }

    /**
     * @param list<Event> $events
     */
    private function receiveAnswer(Opcode $opcode, string $body, array &$events): void
    {
        if ($opcode === Opcode::StatementAnnotations && !$this->asked(Feature::StatementAnnotations)) {
            throw new ProtocolException('A StatementAnnotations arrived on a session that did not ask for it.');
        }
        if (\strlen($body) < 4) {
            throw new ProtocolException('An answer is too short to carry a request identifier.');
        }
        $requestId = Binary::u32($body, 0);
        $request = $this->inFlight[$requestId]
            ?? throw new ProtocolException(\sprintf('An answer names request %d, which awaits no answer.', $requestId));
        $error = $opcode === Opcode::Error ? ErrorFrame::parse($body, ($request->flags & 0x08) !== 0) : null;
        if ($requestId !== array_key_first($this->inFlight) && !(
            $error !== null && $error->errorClass === ErrorClass::ResourcePressure && $error->code === self::QUEUE_FULL
        )) {
            throw new ProtocolException(\sprintf('Request %d was answered before the requests sent ahead of it.', $requestId));
        }
        if ($error !== null) {
            $repeated = $this->repeatConnect($request, $error);
            $this->settle($request, $error->sessionState);
            if ($repeated !== null) {
                $events[] = $repeated;
                return;
            }
            $events[] = $error;
            if ($request->kind === RequestKind::ResetSession) {
                $this->resetFailed($error, $events);
            }
            return;
        }
        if ($request->kind === RequestKind::ExecuteMql) {
            $this->receiveStatementAnswer($request, $opcode, $body, $events);
        } elseif ($opcode !== Opcode::Ok) {
            throw new ProtocolException(\sprintf('A %s is answered with the opcode 0x%02x.', $request->kind->name, $opcode->value));
        } elseif ($request->kind === RequestKind::Connect) {
            $asked = (($request->connect->features ?? 0) & Feature::ServerGroup->value) !== 0;
            $this->connected($request, ConnectOk::parse($body, $asked), $events);
        } else {
            $this->reset($request, ResetOk::parse($body), $events);
        }
    }

    /**
     * Queue, ahead of every waiting request, the Connect that goes in place of one the server refused for something it does
     * not know; null when the refusal is the answer.
     */
    private function repeatConnect(PendingRequest $request, ErrorFrame $refusal): ?ConnectRepeated
    {
        $connect = $request->connect?->withoutRefused($refusal);
        if ($connect === null || $this->isExhausted()) {
            return null;
        }
        $requestId = $this->allocate();
        $this->deferred->unshift(new PendingRequest($requestId, RequestKind::Connect, $connect->opcode()->value, $connect->body($requestId), 0, $connect));
        return new ConnectRepeated($request->id, $requestId);
    }

    /**
     * @param list<Event> $events
     */
    private function receiveStatementAnswer(PendingRequest $request, Opcode $opcode, string $body, array &$events): void
    {
        if ($request->annotated && $opcode !== Opcode::ResultEnd && $opcode !== Opcode::MqlOk) {
            throw new ProtocolException(\sprintf('A frame with the opcode 0x%02x follows a StatementAnnotations, behind which only the answer\'s end comes.', $opcode->value));
        }
        switch ($opcode) {
            case Opcode::StatementAnnotations:
                $annotations = StatementAnnotations::parse($body);
                $request->annotated = true;
                $events[] = $annotations;
                return;
            case Opcode::Row:
                $decoder = $request->decoder ?? throw new ProtocolException('A Row arrived before its ResultSchema.');
                $events[] = new RowReceived($request->id, $decoder->decode($body, 4), \strlen($body));
                return;
            case Opcode::ResultSchema:
                if ($request->decoder !== null) {
                    throw new ProtocolException('A second ResultSchema arrived for one request.');
                }
                $schema = SchemaDecoder::decode($body, 4);
                $request->decoder = new RowDecoder($schema);
                $events[] = new SchemaReceived($request->id, $schema);
                return;
            case Opcode::ResultEnd:
                if ($request->decoder === null) {
                    throw new ProtocolException('A ResultEnd arrived before its ResultSchema.');
                }
                $end = ResultEnd::parse($body);
                if (($request->flags & 0x01) === 0 && $end->totalCount !== -1) {
                    throw new ProtocolException('A ResultEnd carries a total count the request did not ask for.');
                }
                $this->settle($request, $end->sessionState);
                $events[] = $end;
                return;
            case Opcode::MqlOk:
                if ($request->decoder !== null) {
                    throw new ProtocolException('An MqlOk arrived after a ResultSchema.');
                }
                $ok = MqlOk::parse($body);
                if ($ok->subscriptionId !== null && $ok->subscriptionKind !== null) {
                    if (isset($this->routes[$ok->subscriptionId])) {
                        throw new ProtocolException(\sprintf('An MqlOk names the subscription "%s", which is routed already.', $ok->subscriptionId));
                    }
                    // Route the subscription, with its kind, before the next frame is read: its first push can
                    // follow at once.
                    $this->routes[$ok->subscriptionId] = $ok->subscriptionKind;
                }
                $this->settle($request, $ok->sessionState);
                $events[] = $ok;
                return;
            default:
                throw new ProtocolException(\sprintf('An ExecuteMql is answered with the opcode 0x%02x.', $opcode->value));
        }
    }

    /**
     * @param list<Event> $events
     */
    private function connected(PendingRequest $request, ConnectOk $ok, array &$events): void
    {
        // A Connect naming, byte for byte, the database the connection is bound to binds it again, whose level never
        // falls; any other binding starts its levels anew.
        $connect = $request->connect ?? throw new \LogicException('A Connect keeps what it carries.');
        $again = $this->bound && $connect->dbName === $this->dbName;
        if ($again && $ok->schemaLevel < $this->schemaFloor) {
            throw new ProtocolException(\sprintf(
                'A Connect-Ok of the database already bound reports level %d, below the %d read before it.',
                $ok->schemaLevel,
                $this->schemaFloor,
            ));
        }
        $this->settle($request, null);
        $this->sessionState = SessionState::none();
        $this->sessionDirty = false;
        $this->authenticated = true;
        $this->features = $connect->features;
        $this->bound = !Text::isBlank($connect->dbName);
        $this->dbName = $connect->dbName;
        $this->serverVersion = $ok->serverVersion;
        $this->serverGroup = $ok->serverGroup;
        $this->schemaLevel = $ok->schemaLevel;
        $this->schemaFloor = $again ? max($this->schemaFloor, $ok->schemaLevel) : $ok->schemaLevel;
        $events[] = $ok;
        // The new session replaces the old one, whose subscriptions end without SubscriptionEnded.
        $this->dropRoutes($events, null);
    }

    /**
     * @param list<Event> $events
     */
    private function reset(PendingRequest $request, ResetOk $ok, array &$events): void
    {
        if ($this->bound && $ok->schemaLevel < $this->schemaFloor) {
            throw new ProtocolException(\sprintf('A Reset-Ok reports level %d, below the %d read before it.', $ok->schemaLevel, $this->schemaFloor));
        }
        $this->settle($request, null);
        $this->sessionState = SessionState::none();
        $this->sessionDirty = false;
        $this->schemaLevel = max($this->schemaLevel, $ok->schemaLevel);
        $this->schemaFloor = max($this->schemaFloor, $ok->schemaLevel);
        $events[] = $ok;
        $this->dropRoutes($events, null);
    }

    /**
     * A refused ResetSession leaves a session no one can trust, so the client closes the connection at once.
     *
     * @param list<Event> $events
     */
    private function resetFailed(ErrorFrame $error, array &$events): void
    {
        $reason = new ConnectionClosedException(
            'The session reset failed, so the connection is closed: ' . $error->message,
            0,
            $error->toException(),
        );
        $this->failAll($events, static fn(): MnemicException => new ConnectionClosedException($reason->getMessage(), 0, $reason), $reason);
        $this->state = ConnectionState::Closed;
        $this->end = $reason;
        $this->out = '';
        $events[] = new ConnectionClosed($reason);
    }

    /**
     * @param list<Event> $events
     */
    private function dropRoutes(array &$events, ?MnemicException $error): void
    {
        foreach (array_keys($this->routes) as $subscriptionId) {
            $events[] = new RouteClosed((string) $subscriptionId, $error);
        }
        $this->routes = [];
    }

    /**
     * Fail every request still awaiting its answer: a written one with `$make()`, which may leave its outcome unknown,
     * and one never written, which never ran, with `$unwritten()`, by default the `ConnectionClosedException` of a
     * request the end kept from being sent; then end every subscription with `$error`.
     *
     * @param list<Event>                     $events
     * @param \Closure(): MnemicException      $make
     * @param (\Closure(): MnemicException)|null $unwritten
     */
    private function failAll(array &$events, \Closure $make, MnemicException $error, ?\Closure $unwritten = null): void
    {
        $requests = array_values($this->inFlight);
        foreach ($this->deferred as $request) {
            $requests[] = $request;
        }
        foreach ($requests as $request) {
            if ($request->written) {
                $failure = $make();
            } elseif ($unwritten !== null) {
                $failure = $unwritten();
            } else {
                $failure = new ConnectionClosedException('The connection ended before the request was written, so it never ran.', 0, $error);
            }
            $events[] = new RequestFailed($request->id, $failure, $request->written);
        }
        $this->inFlight = [];
        while (!$this->deferred->isEmpty()) {
            $this->deferred->dequeue();
        }
        $this->queued = [];
        $this->inFlightBytes = 0;
        while (!$this->pings->isEmpty()) {
            $this->pings->dequeue();
        }
        $this->dropRoutes($events, $error);
    }

    /**
     * @param list<Event> $events
     */
    private function fault(ProtocolException $error, array &$events): void
    {
        $this->failAll($events, static fn(): MnemicException => new ProtocolException($error->getMessage(), 0, $error), $error);
        $this->state = ConnectionState::Faulted;
        $this->end = $error;
        $this->out = '';
        $events[] = new ConnectionClosed($error);
    }

    /**
     * @param list<Event> $events
     */
    private function endStream(ConnectionLostException $lost, array &$events): void
    {
        $this->failAll(
            $events,
            static fn(): MnemicException => new ConnectionLostException($lost->getMessage(), 0, $lost->getPrevious()),
            $lost,
        );
        $this->state = ConnectionState::Closed;
        $this->end = $lost;
        $this->out = '';
        $events[] = new ConnectionClosed($lost);
    }
}
