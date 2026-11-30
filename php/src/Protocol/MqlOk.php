<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol;

use Mnemic\Protocol\Event\Answer;
use Mnemic\Protocol\Internal\FrameFields;
use Mnemic\Protocol\Internal\Reader;
use Mnemic\SessionState;
use Mnemic\Uuid;

/**
 * The frame answering a statement that returns no rows: an affected count or done, a message for people, the
 * transaction a `BEGIN TRANSACTION` or `JOIN TRANSACTION` names, and the subscription and its kind a `SUBSCRIBE` names.
 */
final readonly class MqlOk implements Answer
{
    public function __construct(
        public int $requestId,
        public SessionState $sessionState,
        public ResultKind $resultKind,
        public int $affectedCount,
        public string $message,
        public ?Uuid $txId,
        public ?string $subscriptionId,
        /** The kind of the subscription `$subscriptionId` names; present exactly when it is. */
        public ?SubscriptionKind $subscriptionKind,
    ) {}

    public static function parse(string $body): self
    {
        $reader = new Reader($body, 'An MqlOk');
        $requestId = $reader->u32('the request identifier');
        $state = FrameFields::sessionState($reader);
        $kindByte = $reader->u8('the result kind');
        $kind = ResultKind::tryFrom($kindByte) ?? throw $reader->malformed(\sprintf('the result kind is %d.', $kindByte));
        $count = $reader->i64('the affected count');
        if ($count < 0) {
            throw $reader->malformed(\sprintf('the affected count %d is negative.', $count));
        }
        if ($kind === ResultKind::Done && $count !== 0) {
            throw $reader->malformed('an MqlOk of kind done has a nonzero count.');
        }
        $message = $reader->textU16('the message');
        $txId = $reader->marker('the transaction marker') ? $reader->guid('the transaction identifier') : null;
        $subscriptionId = null;
        $subscriptionKind = null;
        if ($reader->marker('the subscription marker')) {
            $subscriptionId = FrameFields::subscriptionId($reader);
            $value = $reader->u8('the subscription kind');
            $subscriptionKind = SubscriptionKind::tryFrom($value)
                ?? throw $reader->malformed(\sprintf('the subscription kind %d is none of 1, 2 and 3.', $value));
        }
        $reader->finish();
        return new self($requestId, $state, $kind, $count, $message, $txId, $subscriptionId, $subscriptionKind);
    }

    public function requestId(): int
    {
        return $this->requestId;
    }
}
