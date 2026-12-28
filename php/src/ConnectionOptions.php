<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

use Mnemic\Exception\ValueException;
use Mnemic\Internal\HoldsSecret;
use Mnemic\Telemetry\Telemetry;
use Mnemic\Transport\SelectWaiter;
use Mnemic\Transport\Waiter;

/**
 * What a connection needs beyond its URL: credentials and a database in place of the URL's, its TLS, the bounds of
 * opening it, its heartbeat and cancellation grace, how much it holds unread, the waiter it waits through, its telemetry,
 * the session parameters its session starts with and who is told of its statements' answers. The defaults are the conventions' every client starts from.
 *
 * @property-read ?string $password the password the Connect carries, in place of the URL's; no dump, export or
 *                                  serialization of the options shows it
 */
final readonly class ConnectionOptions
{
    use HoldsSecret;

    private const string SECRET = 'password';
    public const float DEFAULT_CONNECT_TIMEOUT = 5.0;
    public const float DEFAULT_TLS_HANDSHAKE_TIMEOUT = 10.0;
    /** The server's own authentication deadline. */
    public const float DEFAULT_CONNECT_ANSWER_TIMEOUT = 30.0;
    public const float DEFAULT_HEARTBEAT_INTERVAL = 20.0;
    public const float DEFAULT_CANCEL_GRACE = 5.0;
    public const int DEFAULT_CANCELLED_ROW_BYTES = 1_048_576;
    public const int DEFAULT_SUBSCRIPTION_BUFFER = 1024;

    public Waiter $waiter;
    /** @var list<SessionParameter> the session parameters given, in the order of their names */
    public array $sessionParameters;

    /**
     * @param ?\Closure(StatementAnswer): void  $onStatementAnswered
     * @param array<array-key, SessionParameter> $sessionParameters
     */
    public function __construct(
        /** The user name the Connect carries, in place of the URL's. */
        public ?string $user = null,
        /** The password the Connect carries, in place of the URL's. */
        #[\SensitiveParameter]
        ?string $password = null,
        /** The database to bind, in place of the URL's; empty or white space alone opens a server-level connection. */
        public ?string $database = null,
        /** How a `tcps://` connection trusts its server; refused on a `tcp://` URL. */
        public ?TlsOptions $tls = null,
        /**
         * Seconds to open the TCP connection: resolving the host and trying every address it resolves to, together. PHP
         * resolves a name only by a call that takes no timeout, so the bound holds the attempts to connect and not a
         * lookup that hangs. A bound of opening that passes fails with a `ConnectionFailedException` whose cause is a
         * `TimeoutException`.
         */
        public float $connectTimeout = self::DEFAULT_CONNECT_TIMEOUT,
        /** Seconds for the TLS handshake of a `tcps://` connection. */
        public float $tlsHandshakeTimeout = self::DEFAULT_TLS_HANDSHAKE_TIMEOUT,
        /** Seconds for the server's answer to the Connect, after which the connection closes. */
        public float $connectAnswerTimeout = self::DEFAULT_CONNECT_ANSWER_TIMEOUT,
        /** Seconds a connection may send nothing before it sends a Ping; zero turns the heartbeat off. */
        public float $heartbeatInterval = self::DEFAULT_HEARTBEAT_INTERVAL,
        /** Seconds a cancelled request's answer may take before the connection closes, its outcome then unknown. */
        public float $cancelGrace = self::DEFAULT_CANCEL_GRACE,
        /** Bytes of row frames a cancelled request's answer may hold undelivered before the connection closes. */
        public int $cancelledRowBytes = self::DEFAULT_CANCELLED_ROW_BYTES,
        /** Notifications one subscription holds unread before the connection stops reading. */
        public int $subscriptionBuffer = self::DEFAULT_SUBSCRIPTION_BUFFER,
        /** How the connection waits for its socket: `SelectWaiter` by default, `RevoltWaiter` on an event loop. */
        ?Waiter $waiter = null,
        /** Where each statement's and batch's measurement goes; none records nothing. */
        public ?Telemetry $telemetry = null,
        /**
         * The session parameters each session starts with, joined with those the URL's `set.` parameters give: at most 64,
         * each named once whatever its case. One the URL gives too must have the same value and be required.
         */
        array $sessionParameters = [],
        /**
         * Told of every statement whose answer the connection read, once each, a transaction's, a batch's and a
         * subscription's own among them, before the call that sent it returns. It runs while the connection reads, so
         * it returns at once and never uses the connection, and what it throws is dropped.
         */
        public ?\Closure $onStatementAnswered = null,
        /**
         * A `COMMIT`, or a statement sent on its own, that was written and never answered fails with a
         * `TransactionOutcomeUnknownException` naming its transaction, in place of the connection's failure, which the
         * exception holds as its previous one. Each statement then asks for its commit's outcome and names the
         * transaction it commits in, which servers of the 1.0 releases refuse with `MALFORMED_REQUEST`. A read is
         * reported so too, since the client never reads a statement's text to decide.
         */
        public bool $reportUnknownCommitOutcomes = false,
    ) {
        $this->secret = self::hidden($password);
        $this->waiter = $waiter ?? new SelectWaiter();
        $this->sessionParameters = SessionParameter::ordered($sessionParameters);
        foreach (['connect timeout' => $connectTimeout, 'TLS handshake timeout' => $tlsHandshakeTimeout, 'Connect answer timeout' => $connectAnswerTimeout, 'cancellation grace' => $cancelGrace] as $what => $seconds) {
            if (!($seconds > 0) || is_infinite($seconds)) {
                throw new ValueException(\sprintf('The %s is a number of seconds above zero.', $what));
            }
        }
        if (!($heartbeatInterval >= 0) || is_infinite($heartbeatInterval)) {
            throw new ValueException('The heartbeat interval is a number of seconds, zero turning it off.');
        }
        if ($cancelledRowBytes < 1 || $subscriptionBuffer < 1) {
            throw new ValueException('The cancelled-row bound and the subscription buffer are at least 1.');
        }
        if ($user === '') {
            throw new ValueException('A user name is never empty.');
        }
    }

    /** @return array<string, mixed> */
    public function __debugInfo(): array
    {
        $info = [];
        foreach (get_object_vars($this) as $name => $value) {
            if ($name !== 'secret') {
                $info[(string) $name] = $value;
            }
        }
        return $info;
    }
}
