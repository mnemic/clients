<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol\Event;

use Mnemic\Protocol\Schema\ResultSchema;

/**
 * The ResultSchema that opens an answer with rows.
 */
final readonly class SchemaReceived implements Answer
{
    public function __construct(
        public int $requestId,
        public ResultSchema $schema,
    ) {}

    public function requestId(): int
    {
        return $this->requestId;
    }
}
