<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

use Mnemic\Exception\ServerException;
use Mnemic\Internal\Link;
use Mnemic\Internal\Observer;
use Mnemic\Internal\Pending;
use Mnemic\Mql\Scanner;
use Mnemic\Protocol\ErrorFrame;
use Mnemic\Protocol\MqlOk;
use Mnemic\Protocol\ResultEnd;
use Mnemic\Protocol\ServerGroup;
use Mnemic\ServerAddress;

/**
 * A connection of a pool, in what it tells of its server: each report, each answer and its position, and its end.
 *
 * @internal
 */
final class Member implements Observer
{
    /** Whether somebody uses the connection, so that its end is a failure of its server. */
    public bool $inUse = false;
    /** Whether the server behind the connection is no longer the one it was opened to, so it serves nobody else. */
    public bool $stale = false;

    public function __construct(
        private readonly Servers $servers,
        public readonly KnownServer $server,
        public readonly ServerAddress $address,
        public readonly ServerConnections $home,
        public readonly bool $through,
        private readonly Link $link,
    ) {}

    /** Where the connection leads, as the rules name it. */
    public function opened(): Opened
    {
        return new Opened($this->server, $this->address, 0, $this->through);
    }

    /** Whether the server takes writes, as far as the client believes it. */
    public function takesWrites(): bool
    {
        return $this->servers->note(fn(GroupRules $rules): bool => $this->server->claims($rules->known->epoch));
    }

    /** What a read of a lease on this connection is declared with. */
    public function bounds(Reads $reads, ?int $stalenessMs, ?Position $after): ?ReadBounds
    {
        $call = new GroupCall($reads, $stalenessMs, $this->servers->database(), $after);
        $call->server = $this->server;
        return $this->servers->note(static fn(GroupRules $rules): ?ReadBounds => $rules->bounds($call));
    }

    public function reported(ServerGroup $report): void
    {
        $kept = $this->servers->note(fn(GroupRules $rules, int $now): ?KnownServer => $rules->reported($now, $this->opened(), $report));
        $this->stale = $this->stale || $kept !== $this->server;
        $this->carryOut();
    }

    public function sent(Pending $statement): void
    {
        $statement->sentAt = $this->servers->note(static fn(GroupRules $rules, int $now): int => $rules->ownWrites->stamp($now));
    }

    public function settled(Pending $statement): void
    {
        $answered = $statement->terminal !== null;
        $lost = !$statement->declared && $this->losesItsPosition($statement);
        $this->servers->note(function (GroupRules $rules, int $now) use ($statement, $answered, $lost): void {
            if ($answered) {
                $rules->heard($now, $this->server);
            }
            $position = $statement->annotations['mnemic.position'] ?? null;
            if (\is_int($position) && $position >= 0) {
                $rules->ownWrites->told($statement->database, $position, ($statement->annotations['mnemic.current'] ?? null) === true, $statement->sentAt);
            }
            if ($lost) {
                $rules->ownWrites->lost($now, $statement->database);
            }
        });
        $this->carryOut();
    }

    public function givenUp(Pending $statement): void
    {
        if (!$statement->declared && !$statement->followedUp && $statement->wasSent() && ($statement->lasts || self::endedByHand($statement))) {
            $this->servers->note(static fn(GroupRules $rules, int $now) => $rules->ownWrites->lost($now, $statement->database));
        }
    }

    public function ended(): void
    {
        // A server closes a connection nobody uses for reasons of its own, unless it says that it ends the session.
        if (!$this->inUse && !$this->link->end() instanceof ServerException) {
            return;
        }
        $this->servers->note(fn(GroupRules $rules, int $now) => $rules->failed($now, $this->opened(), Failure::Ended));
        $this->servers->failed($this->server, $this->link->end());
        $this->carryOut();
    }

    /** Whether the statement may have written, and nobody told where in the group's data that is. */
    private function losesItsPosition(Pending $statement): bool
    {
        $terminal = $statement->terminal;
        if ($terminal instanceof MqlOk || $terminal instanceof ResultEnd) {
            return !\is_int($statement->annotations['mnemic.position'] ?? null) && !$terminal->sessionState->holdsTransaction()
                && ($statement->lasts || self::endedByHand($statement));
        }
        if ($statement->followedUp || !($statement->lasts || self::endedByHand($statement))) {
            return false;
        }
        if ($terminal instanceof ErrorFrame) {
            return $terminal->outcome === 1 || $terminal->code === ServerException::COMMIT_OUTCOME_UNKNOWN;
        }
        // The notice that ends a session fails only what never ran.
        return $statement->wasSent() && $statement->failure !== null && !$statement->failure instanceof ServerException;
    }

    /** Whether the statement is the `COMMIT` an application wrote itself, which ends the transaction the session held. */
    private static function endedByHand(Pending $statement): bool
    {
        return $statement->held && $statement->text !== null && strtoupper((string) Scanner::leadingWord($statement->text)) === 'COMMIT';
    }

    /** Has what the rules decided done once nothing runs the connection, since some of it uses connections. */
    private function carryOut(): void
    {
        $this->link->afterwards($this->servers->carryOut(...));
    }
}
