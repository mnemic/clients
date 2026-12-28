<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

use Mnemic\CancelHandle;
use Mnemic\Connection;
use Mnemic\Exception\CancelledException;
use Mnemic\Exception\ConnectionFailedException;
use Mnemic\Exception\PoolExhaustedException;
use Mnemic\Exception\TimeoutException;
use Mnemic\Internal\Pending;
use Mnemic\Internal\PoolWait;
use Mnemic\Internal\Socket;
use Mnemic\PoolOptions;
use Mnemic\Protocol\ResetOk;
use Mnemic\ServerAddress;
use Mnemic\Telemetry\PoolTelemetry;
use Mnemic\Transport\Waiter;

/**
 * A pool's connections to one server, each leased to one holder at a time, with the lease guarantees of `Pool`.
 *
 * @internal
 */
final class ServerConnections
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
    /** Whether the pool uses the server no more: what comes back is closed. */
    private bool $retired = false;
    private readonly Waiter $waiter;

    public function __construct(
        private readonly Servers $servers,
        public readonly KnownServer $server,
        /** Whether the connections are for the server to carry the session on to the one that takes writes. */
        public readonly bool $through,
        private readonly PoolOptions $options,
        private readonly ?PoolTelemetry $telemetry,
    ) {
        $this->leased = new \SplObjectStorage();
        $this->resetting = new \SplObjectStorage();
        $this->waiter = $options->connection->waiter;
    }

    /** @return array{int, int, int, int, int} idle, leased, opening and resetting connections, and the acquires that wait */
    public function counts(): array
    {
        return [\count($this->idle), \count($this->leased), $this->opening, \count($this->resetting), \count($this->waiters)];
    }

    /** Whether nothing of the server is left in anybody's hands. */
    public function isDrained(): bool
    {
        return \count($this->leased) + $this->opening + \count($this->resetting) === 0;
    }

    /**
     * A connection leased to the caller, an idle one or a new one to `$address`, or null when the caller is to look again: a
     * new one turned out to be of another server, whose pool has it then, or the server is silent. An acquire that finds every connection leased waits, in arrival order, until
     * `$until`, and one that waits for its turn to open a connection until `$deadline`. One given up while it waits for a
     * place fails as one whose wait ended, which the caller may make its own failure.
     */
    public function acquire(ServerAddress $address, float $started, float $until, ?float $deadline, CancelHandle $giveUp): ?Connection
    {
        $first = true;
        while (true) {
            try {
                $taken = $this->take($address, $started, $until, $deadline, $giveUp, $first);
            } catch (PoolExhaustedException $error) {
                if (!$giveUp->isCancelled()) {
                    $this->telemetry?->timedOut();
                }
                throw $error;
            }
            if ($taken === null) {
                return null;
            }
            [$connection, $fresh] = $taken;
            $first = false;
            $healthy = $fresh ? true : $this->healthy($connection);
            if ($healthy === true) {
                $this->leased[$connection] = $this->waiter->now();
                return $connection;
            }
            unset($this->leased[$connection]);
            $this->counted();
            $connection->close();
            $this->serve();
            if ($healthy === null) {
                $this->servers->silent($this->server, $address);
                return null;
            }
        }
    }

    /**
     * Take a leased connection back, reading nothing, since a lease dropped in a destructor gives it back: one that
     * cannot serve again, or on which a request still awaits its answer, is closed; one whose session holds state comes
     * back through a ResetSession written now, whose answer the pool reads before it leases the connection again.
     */
    public function giveBack(Connection $connection, Member $member): void
    {
        if (!isset($this->leased[$connection])) {
            return;
        }
        $since = $this->leased[$connection];
        unset($this->leased[$connection]);
        $this->counted();
        $member->inUse = false;
        $this->telemetry?->used($this->waiter->now() - $since);
        if ($this->retired || $member->stale || !$this->reusable($connection) || $connection->link()->isBusy()) {
            $connection->close();
        } elseif ($connection->link()->core->isSessionDirty()) {
            $this->resetOnReturn($connection);
        } else {
            $this->idle[] = [$connection, $this->waiter->now()];
        }
        $this->serve();
        $this->servers->mayBeDrained();
    }

    /** Give back a connection that was leased and never used. */
    public function putBack(Connection $connection): void
    {
        unset($this->leased[$connection]);
        $this->counted();
        $this->keep($connection);
    }

    /** Take in a connection nobody uses, or close it when the pool has no room for it. */
    public function keep(Connection $connection): void
    {
        if ($this->retired || $this->size() >= $this->options->maxConnections || !$this->reusable($connection)) {
            $connection->close();
        } else {
            $this->idle[] = [$connection, $this->waiter->now()];
        }
        $this->serve();
    }

    /** Whether there is room for one more connection. */
    public function hasRoom(): bool
    {
        return !$this->retired && $this->size() < $this->options->maxConnections;
    }

    /** Take out the idle connection to `$address` given back last, or null. */
    public function takeIdle(ServerAddress $address): ?Connection
    {
        foreach (array_reverse($this->idle, true) as $place => [$connection]) {
            $member = $connection->link()->observer();
            if ($member instanceof Member && $member->address->key() === $address->key() && $this->reusable($connection)) {
                array_splice($this->idle, $place, 1);
                return $connection;
            }
        }
        return null;
    }

    /** Whether there is a connection the server can push to. */
    public function hears(): bool
    {
        return $this->idle !== [] || \count($this->leased) + \count($this->resetting) > 0;
    }

    /** Read what the server pushed on the connections nobody uses, and drop those that ended. */
    public function readIdle(): void
    {
        foreach ([...array_column($this->idle, 0), ...array_column($this->returning(), 0)] as $connection) {
            $connection->link()->readNow();
        }
        $this->idle = array_values(array_filter($this->idle, fn(array $entry): bool => $this->reusable($entry[0])));
    }

    /** Close idle connections past the idle timeout, and those whose session ended while they sat idle. */
    public function evict(float $now): void
    {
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

    /** Ask on every connection that awaits an answer whether the server still answers. */
    public function probe(?float $within = null): void
    {
        foreach ($this->connections() as $connection) {
            $connection->link()->probe($within);
        }
    }

    /** The pool follows a server group from now on, which concerns each connection it has. */
    public function follow(): void
    {
        foreach ([...array_column($this->idle, 0), ...$this->connections(), ...array_column($this->returning(), 0)] as $connection) {
            $this->servers->follow($connection);
        }
    }

    /** Close every connection nobody uses. */
    public function closeIdle(): void
    {
        $idle = $this->idle;
        $this->idle = [];
        foreach ($idle as [$connection]) {
            $connection->close();
        }
        foreach ($this->returning() as [$connection]) {
            $connection->close();
        }
        $this->serve();
    }

    /** Use the server no more: the idle connections close now, and each leased one as it comes back. */
    public function retire(): void
    {
        $this->retired = true;
        $this->closeIdle();
    }

    /** Close every connection still leased. */
    public function closeLeased(): void
    {
        foreach ($this->connections() as $connection) {
            $connection->close();
        }
    }

    /**
     * Read the answers of the resets on return still pending, so that no lease meets one; false when the server is silent,
     * which closes the connection.
     */
    private function readResets(): bool
    {
        $silentAfter = $this->servers->silentAfter();
        foreach ($this->returning() as [$connection, $pending]) {
            try {
                $connection->link()->await(static fn(): bool => $pending->isSettled(), $silentAfter === null ? null : $this->waiter->now() + $silentAfter);
                if (!$pending->isSettled()) {
                    $connection->close();
                    return false;
                }
            } catch (\Throwable) {
                $connection->close();
            }
        }
        return true;
    }

    /** Hand idle connections, or room for new ones, to the acquires waiting, in the order they came. */
    public function serve(): void
    {
        while ($this->waiters !== [] && !$this->retired) {
            $idle = array_pop($this->idle);
            $wait = $this->waiters[0];
            if ($idle !== null) {
                $this->leased[$idle[0]] = $this->waiter->now();
                $this->counted();
                $wait->connection = $idle[0];
            } elseif ($this->mayOpen()) {
                // Room for one more, reserved now so the next waiter cannot be counted into the same room.
                $this->opening++;
            } else {
                return;
            }
            array_shift($this->waiters);
            $wait->handed = true;
            $this->waiter->notify($wait);
        }
    }

    /**
     * A reserved connection, an idle one or room to open one, or a place in the queue: acquires queued earlier come
     * first, so a new one takes no idle connection, and opens none, ahead of them.
     *
     * @return ?array{Connection, bool} the connection, and whether it was opened for this acquire, or null as `acquire` has it
     */
    private function take(ServerAddress $address, float $started, float $until, ?float $deadline, CancelHandle $giveUp, bool $first): ?array
    {
        if (!$this->readResets()) {
            $this->servers->silent($this->server, $address);
            return null;
        }
        $this->checkNotGivenUp($giveUp);
        if ($this->waiters === [] || !$first) {
            $idle = array_pop($this->idle);
            if ($idle !== null) {
                $this->leased[$idle[0]] = $this->waiter->now();
                $this->counted();
                return [$idle[0], false];
            }
            if ($this->mayOpen()) {
                $this->opening++;
                return $this->open($address, $deadline, $giveUp);
            }
        }
        if (!$this->waiter->isConcurrent()) {
            throw $this->exhausted($started);
        }
        $wait = new PoolWait();
        $this->waiters[] = $wait;
        $blocked = false;
        while (!$wait->handed) {
            $full = $this->size() >= $this->options->maxConnections;
            $end = $full || $deadline === null ? $until : $deadline;
            if ($giveUp->isCancelled() || $blocked || $this->waiter->now() >= $end) {
                $this->withdraw($wait);
                if (!$full) {
                    $this->checkNotGivenUp($giveUp);
                }
                throw $full ? $this->exhausted($started) : new ConnectionFailedException(
                    \sprintf('No connection to %s could be opened in time, since others were being opened.', $address),
                    0,
                    new TimeoutException(\sprintf('The wait took %.3F s.', $this->waiter->now() - $started)),
                );
            }
            try {
                $this->waiter->wait(null, 0, $end, $giveUp, $wait);
            } catch (\FiberError) {
                // A destructor on PHP 8.3, where no fiber may switch, so none could give a connection back meanwhile.
                $blocked = true;
            }
        }
        if ($giveUp->isCancelled()) {
            $this->handBack($wait);
            $this->checkNotGivenUp($giveUp);
        }
        return $wait->connection !== null ? [$wait->connection, false] : $this->open($address, $deadline, $giveUp);
    }

    /** @return ?array{Connection, bool} */
    private function open(ServerAddress $address, ?float $deadline, CancelHandle $giveUp): ?array
    {
        $started = $this->waiter->now();
        $connection = null;
        try {
            $connection = $this->servers->open($this, $address, $deadline, $giveUp);
            if ($connection !== null) {
                $this->telemetry?->created($this->waiter->now() - $started);
                if ($this->retired) {
                    $connection->close();
                    $connection = null;
                } else {
                    $this->leased[$connection] = $this->waiter->now();
                    $this->counted();
                }
            }
        } finally {
            $this->opening--;
            $this->serve();
            $this->servers->mayBeDrained();
        }
        return $connection === null ? null : [$connection, true];
    }

    /**
     * Whether an idle connection may be leased: it is reusable, and it answers a Ping unless the server spoke within the
     * bypass. Null when it kept the call waiting for so long that the server is silent.
     */
    private function healthy(Connection $connection): ?bool
    {
        if ($this->servers->follows()) {
            // What the server told of its group since the connection was used last counts before the call is sent.
            $connection->link()->readNow();
        }
        if (!$this->reusable($connection)) {
            return false;
        }
        $bypass = $this->options->healthCheckBypass;
        if (!$this->options->healthCheck || ($bypass > 0 && $connection->link()->quietFor() < $bypass)) {
            return true;
        }
        $silentAfter = $this->servers->silentAfter();
        $isLess = $silentAfter !== null && $silentAfter <= $this->options->healthCheckTimeout;
        try {
            $connection->ping($isLess ? $silentAfter : $this->options->healthCheckTimeout);
            return true;
        } catch (TimeoutException) {
            return $isLess ? null : false;
        } catch (\Throwable) {
            return false;
        }
    }

    private function reusable(Connection $connection): bool
    {
        $member = $connection->link()->observer();
        return !$connection->isEnded() && !$connection->link()->core->isExhausted() && !($member instanceof Member && $member->stale);
    }

    private function mayOpen(): bool
    {
        return $this->size() < $this->options->maxConnections && $this->opening < $this->servers->openingsAtOnce();
    }

    private function withdraw(PoolWait $wait): void
    {
        $this->waiters = array_values(array_filter($this->waiters, static fn(PoolWait $other): bool => $other !== $wait));
        if ($wait->handed) {
            $this->handBack($wait);
        }
    }

    /** Give back what an acquire was handed after it gave up. */
    private function handBack(PoolWait $wait): void
    {
        if ($wait->connection !== null) {
            unset($this->leased[$wait->connection]);
            $this->counted();
            $this->idle[] = [$wait->connection, $this->waiter->now()];
        } else {
            $this->opening--;
        }
        $this->serve();
    }

    private function size(): int
    {
        return \count($this->idle) + \count($this->leased) + $this->opening + \count($this->resetting);
    }

    /** The rules send a read to the server with fewer connections in use. */
    private function counted(): void
    {
        if (!$this->through) {
            $this->server->inUse = \count($this->leased);
        }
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
        $this->waiter->defer(static function () use ($connection, $pending): void {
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
        if ($pending->terminal instanceof ResetOk && !$this->retired && $this->reusable($connection)) {
            $this->idle[] = [$connection, $this->waiter->now()];
        } else {
            $connection->close();
        }
        $this->serve();
        $this->servers->mayBeDrained();
    }

    /** @return list<Connection> the leased connections */
    private function connections(): array
    {
        $connections = [];
        foreach ($this->leased as $connection) {
            $connections[] = $connection;
        }
        return $connections;
    }

    /** @return list<array{Connection, Pending}> */
    private function returning(): array
    {
        $returning = [];
        foreach ($this->resetting as $connection) {
            $returning[] = [$connection, $this->resetting[$connection]];
        }
        return $returning;
    }

    private function checkNotGivenUp(CancelHandle $giveUp): void
    {
        if ($giveUp->isCancelled()) {
            throw new CancelledException('The acquire was cancelled before a connection was leased.', false);
        }
    }

    private function exhausted(float $started): PoolExhaustedException
    {
        $address = $this->server->address();
        return new PoolExhaustedException(
            Socket::authority($address->host, $address->port),
            $this->servers->database(),
            $this->options->maxConnections,
            $this->waiter->now() - $started,
        );
    }
}
