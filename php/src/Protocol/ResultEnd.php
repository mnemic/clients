<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol;

use Mnemic\Protocol\Event\Answer;
use Mnemic\Protocol\Internal\FrameFields;
use Mnemic\Protocol\Internal\Reader;
use Mnemic\SessionState;

/**
 * The frame that ends an answer with rows, exactly 14 bytes.
 */
final readonly class ResultEnd implements Answer
{
    public function __construct(
        public int $requestId,
        public SessionState $sessionState,
        /**
         * False: the rows of a query, a prefix a client that cancelled the request discards. True: the rows of a
         * statement that ran to completion, such as a write's `RETURNING`, reported even when it was cancelled.
         */
        public bool $statementOutcome,
        /** The total count when the request asked for it, or -1 for none. */
        public int $totalCount,
    ) {}

    public static function parse(string $body): self
    {
        $reader = new Reader($body, 'A ResultEnd');
        $requestId = $reader->u32('the request identifier');
        $state = FrameFields::sessionState($reader);
        $outcome = $reader->u8('the statement outcome');
        if ($outcome > 1) {
            throw $reader->malformed(\sprintf('the statement outcome is %d.', $outcome));
        }
        $total = $reader->i64('the total count');
        if ($total < -1) {
            throw $reader->malformed(\sprintf('the total count is %d.', $total));
        }
        $reader->finish();
        return new self($requestId, $state, $outcome === 1, $total);
    }

    public function requestId(): int
    {
        return $this->requestId;
    }
}
