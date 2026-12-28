<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

use Mnemic\Connection;
use Mnemic\Exception\ServerException;
use Mnemic\Internal\Background;
use Mnemic\Internal\Observer;
use Mnemic\Internal\Pending;
use Mnemic\Internal\PingWait;
use Mnemic\Protocol\ServerGroup;
use Mnemic\ServerAddress;

/**
 * A pool's watch on one server: a connection without a database, read as its server writes, whose Pings show that the
 * server answers and how fast. No fiber waits for it: the event loop reads it, and nothing of it keeps the loop running.
 *
 * @internal
 */
final class Watch implements Observer
{
    /** How long after its time a timer may run before it tells of a loop that stood still, in milliseconds. */
    private const int LATE_MS = 500;

    private ?string $reading;
    private ?string $timer = null;
    private ?PingWait $ping = null;
    private bool $closed = false;

    /**
     * @param float $pongWithin the seconds a Pong may take
     */
    public function __construct(
        private readonly Servers $servers,
        private readonly Background $loop,
        private readonly KnownServer $server,
        private readonly ServerAddress $address,
        private readonly Connection $connection,
        private readonly float $pongWithin,
    ) {
        $connection->link()->observedBy($this);
        $this->reading = $loop->readable($connection->link()->stream(), $this->read(...));
    }

    /** Send a Ping, unless one still awaits its Pong. */
    public function ping(): void
    {
        if ($this->closed || $this->ping !== null || $this->connection->isEnded()) {
            return;
        }
        $this->ping = $this->connection->link()->ping();
        $this->expect();
    }

    /** Read what the server wrote, as before anything is judged after the loop stood still. */
    public function read(): void
    {
        if ($this->closed) {
            return;
        }
        $this->connection->link()->readNow();
        $answeredAt = $this->ping?->answeredAt;
        if ($this->ping === null || $answeredAt === null) {
            return;
        }
        $roundTrip = ($answeredAt - $this->ping->sentAt) * 1000;
        $this->ping = null;
        $this->stopTimer();
        $this->servers->tell(fn(GroupRules $rules, int $now) => $rules->ponged($now, $this->server, $roundTrip));
    }

    /** Close the watch, which says nothing of its server. */
    public function close(): void
    {
        $this->stop();
        $this->connection->link()->observedBy(null);
        $this->connection->close();
    }

    public function reported(ServerGroup $report): void
    {
        $kept = $this->servers->note(fn(GroupRules $rules, int $now): ?KnownServer => $rules->reported($now, $this->opened(), $report));
        if ($kept !== $this->server) {
            // Another server answers here now, so each of the two is to have a watch of its own.
            $this->end(Failure::WatchEnded);
            return;
        }
        $this->connection->link()->afterwards($this->servers->carryOut(...));
    }

    public function sent(Pending $statement): void {}

    public function settled(Pending $statement): void {}

    public function givenUp(Pending $statement): void {}

    public function ended(): void
    {
        $end = $this->connection->link()->end();
        $this->servers->failed($this->server, $end);
        $this->end($this->ping !== null || $end instanceof ServerException ? Failure::Ended : Failure::WatchEnded);
    }

    private function end(Failure $failure): void
    {
        if ($this->closed) {
            return;
        }
        $this->stop();
        $this->servers->unwatched($this->server, $this);
        $this->servers->note(fn(GroupRules $rules, int $now) => $rules->failed($now, $this->opened(), $failure));
        $this->connection->link()->afterwards(function (): void {
            $this->close();
            $this->servers->carryOut();
        });
    }

    private function expect(): void
    {
        $due = $this->servers->now() + $this->pongWithin * 1000;
        $this->timer = $this->loop->delay($this->pongWithin, function () use ($due): void {
            $this->timer = null;
            $this->read();
            if ($this->closed || $this->ping === null) {
                return;
            }
            if ($this->servers->now() - $due > self::LATE_MS) {
                // The loop stood still, and with it whatever would have read the Pong: it gets its time once more.
                $this->expect();
                return;
            }
            $this->servers->failed($this->server, new \RuntimeException(\sprintf('no Pong within %.3F s', $this->pongWithin)));
            $this->end(Failure::Ping);
        });
    }

    private function opened(): Opened
    {
        return new Opened($this->server, $this->address);
    }

    private function stop(): void
    {
        $this->closed = true;
        $this->stopTimer();
        if ($this->reading !== null) {
            $this->loop->cancel($this->reading);
            $this->reading = null;
        }
    }

    private function stopTimer(): void
    {
        if ($this->timer !== null) {
            $this->loop->cancel($this->timer);
            $this->timer = null;
        }
    }
}
