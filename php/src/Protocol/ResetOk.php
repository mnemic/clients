<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol;

use Mnemic\Protocol\Event\Answer;
use Mnemic\Protocol\Internal\Reader;

/**
 * The Ok frame answering a successful ResetSession, exactly eight bytes: the request identifier and the schema level.
 */
final readonly class ResetOk implements Answer
{
    public function __construct(
        public int $requestId,
        public int $schemaLevel,
    ) {}

    public static function parse(string $body): self
    {
        $reader = new Reader($body, 'A Reset-Ok');
        $requestId = $reader->u32('the request identifier');
        $schemaLevel = $reader->i32('the schema level');
        if ($schemaLevel < 0) {
            throw $reader->malformed(\sprintf('the schema level %d is negative.', $schemaLevel));
        }
        $reader->finish();
        return new self($requestId, $schemaLevel);
    }

    public function requestId(): int
    {
        return $this->requestId;
    }
}
