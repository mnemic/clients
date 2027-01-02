<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

use Mnemic\CancelHandle;
use Mnemic\Exception\ConnectionException;
use Mnemic\Exception\NoServerException;
use Mnemic\Exception\PoolExhaustedException;
use Mnemic\Exception\ServerException;
use Mnemic\Internal\Failures;
use Mnemic\Protocol\ServerGroup;
use Mnemic\RetryPolicy;
use Mnemic\TransactionOutcome;
use Mnemic\Transport\Waiter;
use Mnemic\Uuid;

/**
 * Asks the server that takes writes what became of a transaction whose `COMMIT` nobody answered, until somebody knows or
 * the time for it ends.
 *
 * @internal
 */
final readonly class Settling
{
    /** The pauses are the protocol's: those an application sets are for conflicts. */
    private RetryPolicy $retry;

    /** The longest age a server takes, a day: past it nobody can tell. */
    private const int MOST_AGE_MS = 86_400_000;
    private const int MOST_WAIT_MS = 5_000;

    public function __construct(
        private Servers $servers,
        private Waiter $waiter,
        private float $acquire,
        private ?CancelHandle $cancel,
    ) {
        $timers = $servers->settings->timers;
        $this->retry = new RetryPolicy(initialDelay: $timers->pauseFirstMs / 1000, maxDelay: $timers->pauseMostMs / 1000);
    }

    /** What the transaction function does now: returns, runs its work again, or fails with an unknown outcome. */
    public function of(Uuid $transaction, Since $since): Settled
    {
        $until = $this->waiter->now() + $this->servers->settings->timers->settleMs / 1000;
        for ($number = 1;; $number++) {
            $next = $this->waiter->now() + $this->retry->delay($number);
            if ($next >= $until || $this->isOver()) {
                return Settled::Unknown;
            }
            $this->servers->pause($next, $this->cancel);
            if ($this->isOver() || $since->milliseconds() > self::MOST_AGE_MS) {
                return Settled::Unknown;
            }
            try {
                $answer = $this->ask($transaction, $since, $until);
            } catch (NoServerException|ConnectionException|PoolExhaustedException) {
                // Nobody answered: it is asked again, as long as there is time.
                continue;
            } catch (ServerException $error) {
                if (Failures::endedSession($error) || SentAgain::afterRefusal($error->errorClass) === Settled::Ask) {
                    continue;
                }
                return Settled::Unknown;
            } catch (\Throwable) {
                return Settled::Unknown;
            }
            $settled = $answer === null ? Settled::Unknown : SentAgain::afterAnswer($answer->state);
            if ($settled === Settled::Return && $answer !== null) {
                $this->remember($answer);
            }
            if ($settled !== Settled::Ask) {
                return $settled;
            }
        }
    }

    /** The transaction may have written, and nobody will tell where: the pool's next read waits for nothing older. */
    public function nobodyKnows(): void
    {
        $database = $this->servers->database();
        $this->servers->note(static fn(GroupRules $rules, int $now) => $rules->ownWrites->lost($now, $database));
    }

    /** Whether the pool closed, which ends every question. */
    public function isClosed(): bool
    {
        return $this->servers->isClosed();
    }

    /** Ask once; null when the server does not answer such questions. */
    private function ask(Uuid $transaction, Since $since, float $until): ?TransactionOutcome
    {
        $connection = $this->servers->connection(new GroupCall(database: $this->servers->database(), draw: [Servers::unit(), Servers::unit()]), $this->acquire, $until, $this->cancel, false);
        try {
            if ($connection->link()->core->serverGroup()?->has(ServerGroup::OUTCOMES) !== true) {
                return null;
            }
            $left = max(1, (int) (($until - $this->waiter->now()) * 1000));
            return $connection->transactionOutcome($transaction, $since->milliseconds(), min(self::MOST_WAIT_MS, $left), $left / 1000, $this->cancel);
        } finally {
            $this->servers->giveBack($connection);
        }
    }

    /** The answer tells where in the group's data the write is, which its own answer was to tell. */
    private function remember(TransactionOutcome $answer): void
    {
        $position = $answer->position === null ? null : Position::tryParse($answer->position);
        if ($position === null) {
            $this->nobodyKnows();
            return;
        }
        $database = $this->servers->database();
        $this->servers->note(static function (GroupRules $rules, int $now) use ($position, $database): void {
            $rules->ownWrites->told($database, $position->value, false, $rules->ownWrites->stamp($now));
        });
    }

    private function isOver(): bool
    {
        return $this->cancel?->isCancelled() === true || $this->servers->isClosed();
    }
}
