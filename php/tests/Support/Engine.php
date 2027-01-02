<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support;

use Mnemic\Mql\Scanner;
use Revolt\EventLoop;

/**
 * A loopback server in the test's own process whose statements are commands, for the transport, pool, transaction,
 * batch and subscription tests. It answers each connection's requests in order, as a server runs them:
 *
 *     SET …           MqlOk, session state Settings
 *     BEGIN …         MqlOk with a transaction identity, 16 times 0x11 for the connection's first, 0x12 for its second
 *                     and so on, over again behind 0x21, session state Transaction
 *     BEGIN MIGRATION …, ABORT …  MqlOk; session state Migration from the one until the other, a COMMIT or a ROLLBACK
 *     JOIN …          MqlOk with a transaction identity of threes, session state JoinedTransaction
 *     COMMIT          MqlOk; a Conflict error while conflicts remain; SessionTerminated and the end while
 *                     terminations remain; the end, without an answer, while commit drops remain
 *     ROLLBACK        MqlOk; Internal/INTERNAL_ERROR while rollback failures remain; the end while drops remain
 *     CONFLICT        a Conflict error while conflicts remain, otherwise an affected count
 *     FAIL            User/COLLECTION_NOT_FOUND
 *     CLEANUP         Transient/ROLLBACK_CLEANUP_FAILED
 *     HANG            no answer until a CancelRequest, then Cancellation/CANCELLED
 *     DEAF            no answer, a CancelRequest included
 *     DROP            the connection's end, and HALF a result's schema before it
 *     DOUBT           Transient/WAL_FLUSH_FAILED, which leaves the commit of a transaction of twos in doubt
 *     TERMINATE       SessionTerminated, and the connection's end
 *     END             SessionEnded with the reason MAINTENANCE, and the connection's end
 *     FROM …          a result of three rows of [Id] INT32
 *     MANY n          a result of n rows
 *     STREAM          a result's schema and first row, then Cancellation/CANCELLED once a CancelRequest arrives
 *     PREFIX          a result's schema and first row, then its end, a query's prefix, once a CancelRequest arrives
 *     RETURNING       a result's schema and first row, then two rows more and an end marking a statement's outcome
 *                     once a CancelRequest arrives
 *     BURST n         a result's schema and n rows at once, then an end marking a statement's outcome once a
 *                     CancelRequest arrives
 *     ROWSCONFLICT    a result's schema and first row, then a Conflict error while conflicts remain, else its end
 *     FLOOD           a result's schema and first row, then 64 rows more once a CancelRequest arrives, and no end
 *     SUBSCRIBE …     an MqlOk naming sub_N of the kind the statement's second word names, session state
 *                     Subscriptions; PLUGIN for a plugin subscription, DEPENDENCY for a dependency one
 *     UNSUBSCRIBE …   MqlOk
 *     NOTE …          an affected count of 1, NOTEROWS a result of three rows and NOTEFAIL a User/UNIQUE_VIOLATION error,
 *                     each behind a StatementAnnotations whose kit.note is the statement's text
 *     anything else   an affected count of 1
 *
 * A statement's command is its first word in any case, past comments and the white space MQL skips. Under the select
 * waiter it runs while the client waits, through `EngineWaiter`; under the Revolt waiter its sockets are watched on
 * the loop.
 */
final class Engine
{
    public int $conflicts = 0;
    public int $terminations = 0;
    public int $rollbackFailures = 0;
    public int $rollbackDrops = 0;
    public int $commitDrops = 0;
    public bool $failReset = false;
    /** What a HANG is answered with once it is cancelled: the code of an error, or END or TERMINATE, the end of the session. */
    public string $stops = 'CANCELLED';
    /** How many `COMMIT`s are answered Cancellation/COMMIT_OUTCOME_UNKNOWN, before those the drops meet. */
    public int $doubts = 0;
    /** How many `COMMIT`s are answered as usual before the doubts and the drops count. */
    public int $commitsBefore = 0;
    /** How many `COMMIT`s that run are answered in one write with the statement behind them. */
    public int $commitsWait = 0;
    /** Whether a `COMMIT` gets no answer, a CancelRequest included, but for those answered as usual before. */
    public bool $deafCommits = false;
    /** @var ?\Closure(string): void what runs as a statement's turn comes, before its answer, with its command */
    public ?\Closure $onStatement = null;
    /** Whether the next BEGIN ends the connection without an answer. */
    public bool $dropsBegin = false;
    /** State bits every answer reports beside the session's own. */
    public int $extraState = 0;
    /** @var list<array{int, ?string}> the flags of each ExecuteMql received, and the 16 bytes of the transaction it names */
    public array $named = [];
    /** The command whose next statement the session ends at with a SessionEnded, or null. */
    public ?string $endsAt = null;
    /** The engine refuses a ConnectWithSessionParameters, whose opcode an older server does not know. */
    public bool $predatesParameters = false;
    /** The engine refuses a Connect that asks for features as malformed, as a server of the 1.0 releases does. */
    public bool $predatesFeatures = false;
    /** @var list<array{features: int, parameters: array<string, array{string, bool}>}> what each Connect asked for and gave */
    public array $asked = [];
    public bool $muteConnect = false;
    public bool $mutePings = false;
    public int $connects = 0;
    public int $resets = 0;
    public int $pings = 0;
    public int $cancels = 0;
    /** @var list<string> every statement's text, in the order the engine ran them */
    public array $texts = [];
    /** @var list<EngineConnection> */
    public array $connections = [];
    public readonly int $port;
    /** @var resource */
    private mixed $listener;
    /** @var list<string> */
    private array $callbacks = [];
    private bool $looped = false;
    private bool $closed = false;

    /**
     * @param array<string, mixed>|null $tls the server's TLS context, or null for plain TCP
     */
    public function __construct(public readonly ?array $tls = null)
    {
        $context = stream_context_create(['ssl' => $tls ?? []]);
        $errorCode = 0;
        $errorText = '';
        $listener = stream_socket_server('tcp://127.0.0.1:0', $errorCode, $errorText, \STREAM_SERVER_BIND | \STREAM_SERVER_LISTEN, $context);
        if ($listener === false) {
            throw new \RuntimeException('The engine could not listen: ' . $errorText);
        }
        stream_set_blocking($listener, false);
        $this->listener = $listener;
        $name = (string) stream_socket_get_name($listener, false);
        $this->port = (int) substr($name, (int) strrpos($name, ':') + 1);
    }

    public function url(string $database = 'shop', bool $tls = false): string
    {
        return ($tls ? 'tcps' : 'tcp') . '://app:secret@127.0.0.1:' . $this->port . '/' . $database;
    }

    /** Watch the engine's sockets on the Revolt event loop, for clients on the Revolt waiter. */
    public function attachToLoop(): void
    {
        $this->looped = true;
        $this->callbacks[] = EventLoop::unreference(EventLoop::onReadable($this->listener, function (): void {
            $this->accept();
        }));
    }

    /**
     * The streams the engine waits on, for `EngineWaiter`.
     *
     * @return array{list<resource>, list<resource>}
     */
    public function streams(): array
    {
        $read = $this->closed ? [] : [$this->listener];
        $write = [];
        foreach ($this->connections as $connection) {
            if ($connection->isOpen()) {
                $read[] = $connection->stream;
                if ($connection->hasOutput()) {
                    $write[] = $connection->stream;
                }
            }
        }
        return [$read, $write];
    }

    /**
     * Act on the streams that are ready.
     *
     * @param list<resource> $read
     * @param list<resource> $write
     */
    public function serve(array $read, array $write): void
    {
        foreach ($read as $stream) {
            if ($stream === $this->listener) {
                $this->accept();
            }
        }
        foreach ($this->connections as $connection) {
            if (\in_array($connection->stream, $write, true)) {
                $connection->flush();
            }
            if (\in_array($connection->stream, $read, true)) {
                $connection->readable();
            }
        }
    }

    /** Push a frame to a connection, the last one opened by default. */
    public function push(string $frame, ?int $connection = null): void
    {
        $target = $this->connections[$connection ?? \count($this->connections) - 1];
        $target->send($frame);
    }

    /**
     * Forget every connection and count and stop watching the loop, keeping the listener: closing a listening socket
     * takes PHP on Windows half a second, so the tests share one engine.
     */
    public function reset(): void
    {
        foreach ($this->callbacks as $callback) {
            EventLoop::cancel($callback);
        }
        $this->callbacks = [];
        $this->looped = false;
        foreach ($this->connections as $connection) {
            $connection->close();
        }
        $this->connections = [];
        $this->texts = [];
        $this->conflicts = $this->terminations = $this->rollbackFailures = $this->rollbackDrops = $this->commitDrops = $this->commitsBefore = 0;
        $this->connects = $this->resets = $this->pings = $this->cancels = 0;
        $this->asked = [];
        $this->stops = 'CANCELLED';
        $this->doubts = $this->extraState = $this->commitsWait = 0;
        $this->dropsBegin = $this->deafCommits = false;
        $this->onStatement = null;
        $this->named = [];
        $this->endsAt = null;
        $this->predatesParameters = $this->predatesFeatures = false;
        $this->failReset = $this->muteConnect = $this->mutePings = false;
    }

    public function close(): void
    {
        $this->closed = true;
        foreach ($this->callbacks as $callback) {
            EventLoop::cancel($callback);
        }
        $this->callbacks = [];
        foreach ($this->connections as $connection) {
            $connection->close();
        }
        if (\is_resource($this->listener)) {
            fclose($this->listener);
        }
    }

    /**
     * The commands the engine ran, upper-cased, in order.
     *
     * @return list<string>
     */
    public function commands(): array
    {
        return array_map(static fn(string $text): string => strtoupper(Scanner::leadingWord($text) ?? ''), $this->texts);
    }

    private function accept(): void
    {
        $stream = @stream_socket_accept($this->listener, 0);
        if ($stream === false) {
            return;
        }
        stream_set_blocking($stream, false);
        $connection = new EngineConnection($this, $stream, $this->tls !== null);
        $this->connections[] = $connection;
        if ($this->looped) {
            $connection->watch();
        }
    }
}
