<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

use Mnemic\Protocol\MqlOk;
use Mnemic\Protocol\ResultEnd;
use Mnemic\Protocol\ResultKind;
use Mnemic\Protocol\SubscriptionKind;

/**
 * A statement's outcome: an affected count, done, or the rows it answered with, which `execute` reads and counts and
 * `Rows` delivers; with the transaction or subscription its answer names and what the session held once it settled.
 */
final readonly class Outcome
{
    public function __construct(
        public OutcomeKind $kind,
        /** The documents a statement that counts them changed, or null when it reported no count. */
        public ?int $affectedCount,
        /** How many rows the answer carried. */
        public int $rowCount,
        /** Whether the rows are the outcome of a statement that ran to completion, such as a write's `RETURNING`. */
        public bool $statementOutcome,
        /** The statement's row count when the request asked for it, or null. */
        public ?int $totalCount,
        /** The server's message for people, never parsed for meaning. */
        public string $message,
        /** The transaction `BEGIN TRANSACTION` began or `JOIN TRANSACTION` joined. */
        public ?Uuid $transactionId,
        /** The subscription `SUBSCRIBE` made, and its kind. */
        public ?string $subscriptionId,
        public ?SubscriptionKind $subscriptionKind,
        public SessionState $sessionState,
        /**
         * The position of the server group's data the answer told, for a read to go after wherever it runs, in this process
         * or another; null from a server alone. An application passes the text on and reads nothing from it.
         */
        public ?string $position = null,
    ) {}

    /** @internal */
    public static function ofMqlOk(MqlOk $ok, ?string $position = null): self
    {
        $affected = $ok->resultKind === ResultKind::AffectedCount;
        return new self(
            $affected ? OutcomeKind::Affected : OutcomeKind::Done,
            $affected ? $ok->affectedCount : null,
            0,
            false,
            null,
            $ok->message,
            $ok->txId,
            $ok->subscriptionId,
            $ok->subscriptionKind,
            $ok->sessionState,
            $position,
        );
    }

    /** @internal */
    public static function ofRows(ResultEnd $end, int $rowCount, ?string $position = null): self
    {
        return new self(
            OutcomeKind::Rows,
            null,
            $rowCount,
            $end->statementOutcome,
            $end->totalCount < 0 ? null : $end->totalCount,
            '',
            null,
            null,
            null,
            $end->sessionState,
            $position,
        );
    }
}
