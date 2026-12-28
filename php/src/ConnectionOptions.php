<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

use Mnemic\Exception\ValueException;
use Mnemic\Internal\Group\ApcuMemory;
use Mnemic\Internal\Group\Reads;
use Mnemic\Internal\Group\Staleness;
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
    public const float DEFAULT_SELECT_TIMEOUT = 15.0;

    public Waiter $waiter;
    /** @var list<ServerAddress> the addresses given */
    public array $addresses;
    /** The only server group the client accepts. */
    public ?Uuid $group;
    /** @var list<SessionParameter> the session parameters given, in the order of their names */
    public array $sessionParameters;

    /**
     * @param ?\Closure(StatementAnswer): void  $onStatementAnswered
     * @param array<array-key, SessionParameter> $sessionParameters
     * @param list<string|ServerAddress>         $addresses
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
        /**
         * The servers that hold the same data, the URL's among them, each `host` or `host:port`, where the URL does not
         * name them all.
         */
        array $addresses = [],
        /**
         * Which server a query may go to, when the servers are of one group: `writable`, the one that takes writes, by
         * default, `prefer-writable`, `read-only`, `prefer-read-only` or `nearest`.
         */
        public ?string $reads = null,
        /** Seconds the data of such a query may be behind, 0.001 to 3600 in whole milliseconds; null for current data. */
        public ?float $staleness = null,
        /** Whether the client stays on its one address, whatever that server tells of a group. */
        public ?bool $direct = null,
        /** The only server group the client accepts. */
        Uuid|string|null $group = null,
        /** Seconds a call waits for a server it may go to, every opening of a connection in them. */
        public float $selectTimeout = self::DEFAULT_SELECT_TIMEOUT,
        /**
         * Where a process without an event loop leaves word for the next which of several addresses to ask first, so
         * that a server that is gone slows down one request and not each: the APCu extension by default, where it is on, a memory
         * of the application's own, or `false` for none.
         */
        public ServerMemory|bool $serverMemory = true,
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
        $this->addresses = array_map(static fn(string|ServerAddress $address): ServerAddress => \is_string($address) ? ServerAddress::parse($address) : $address, $addresses);
        $this->group = \is_string($group) ? Uuid::parse($group) : $group;
        if ($this->group?->isNil() === true) {
            throw new ValueException('A server group is never the all-zero GUID.');
        }
        if ($reads !== null) {
            Reads::of($reads);
        }
        if ($staleness !== null) {
            Staleness::of($staleness);
        }
        if (!($selectTimeout > 0) || is_infinite($selectTimeout)) {
            throw new ValueException('The time to choose a server is a number of seconds above zero.');
        }
    }

    /**
     * The addresses a client of `$url` begins at: the URL's, and those given beside it, which name the URL's again.
     *
     * @internal
     *
     * @return non-empty-list<ServerAddress>
     */
    public function addressesOf(ConnectionUrl $url): array
    {
        $keys = array_map(static fn(ServerAddress $address): string => $address->key(), $this->addresses);
        $named = array_map(static fn(ServerAddress $address): string => $address->key(), $url->addresses);
        if ($keys === []) {
            return $url->addresses;
        }
        if (\count(array_unique($keys)) !== \count($keys) || \count($keys) > ConnectionUrl::MAX_ADDRESSES) {
            throw new ValueException(\sprintf('The addresses of several servers are each given once, and %d at most.', ConnectionUrl::MAX_ADDRESSES));
        }
        if (array_diff($named, $keys) !== [] || (\count($named) > 1 && \count($named) !== \count($keys))) {
            throw new ValueException('The URL and the options name different addresses: give them once, or the same ones in both.');
        }
        return [...$url->addresses, ...array_values(array_filter($this->addresses, static fn(ServerAddress $address): bool => !\in_array($address->key(), $named, true)))];
    }

    /** @internal */
    public function memory(): ?ServerMemory
    {
        return match (true) {
            $this->serverMemory instanceof ServerMemory => $this->serverMemory,
            $this->serverMemory && ApcuMemory::isOn() => new ApcuMemory(),
            default => null,
        };
    }

    /** @internal */
    public function directOf(ConnectionUrl $url): bool
    {
        $direct = self::once($url->direct, $this->direct, 'direct') ?? false;
        if ($direct && \count($this->addressesOf($url)) > 1) {
            throw new ValueException('A client stays on one address, so direct is given with one alone.');
        }
        return $direct;
    }

    /** @internal */
    public function groupOf(ConnectionUrl $url): ?Uuid
    {
        $group = self::once($url->group?->toString(), $this->group?->toString(), 'group');
        return $group === null ? null : Uuid::parse($group);
    }

    /** @internal */
    public function readsOf(ConnectionUrl $url): Reads
    {
        return Reads::of(self::once($url->reads, $this->reads, 'reads') ?? Reads::Writable->value);
    }

    /** @internal */
    public function stalenessMsOf(ConnectionUrl $url): ?int
    {
        $staleness = self::once($url->staleness === null ? null : Staleness::of($url->staleness), $this->staleness === null ? null : Staleness::of($this->staleness), 'staleness');
        return $staleness;
    }

    /**
     * The options of a pool's watch, which runs no statement: who signs in and how fast, with `$answer` seconds for the
     * server to answer its Connect.
     *
     * @internal
     */
    public function forWatch(float $answer): self
    {
        return new self(
            user: $this->user,
            password: $this->password,
            tls: $this->tls,
            connectTimeout: $this->connectTimeout,
            tlsHandshakeTimeout: $this->tlsHandshakeTimeout,
            connectAnswerTimeout: $answer,
            heartbeatInterval: 0.0,
            waiter: $this->waiter,
        );
    }

    /**
     * What the URL or the options give, or both the same.
     *
     * @template T of string|int|bool
     *
     * @param ?T $url
     * @param ?T $option
     *
     * @return ?T
     */
    private static function once(string|int|bool|null $url, string|int|bool|null $option, string $what): string|int|bool|null
    {
        if ($url !== null && $option !== null && $url !== $option) {
            throw new ValueException(\sprintf('The URL and the options give a different %s: give it once, or the same in both.', $what));
        }
        return $option ?? $url;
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
