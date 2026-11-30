<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol\Event;

use Mnemic\Protocol\Row;

/**
 * One row of an answer, decoded by its schema.
 */
final readonly class RowReceived implements Answer
{
    public function __construct(
        public int $requestId,
        public Row $row,
        /** The length of the row's frame body, which a client holding rows counts against its bound. */
        public int $size,
    ) {}

    public function requestId(): int
    {
        return $this->requestId;
    }
}
