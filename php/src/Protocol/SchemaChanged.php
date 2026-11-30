<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol;

use Mnemic\Protocol\Event\Push;
use Mnemic\Protocol\Internal\Reader;

/**
 * A committed migration raised the bound database's schema level.
 */
final readonly class SchemaChanged implements Push
{
    public function __construct(
        public int $schemaLevel,
    ) {}

    public static function parse(string $body): self
    {
        $reader = new Reader($body, 'A SchemaChanged');
        $level = $reader->i32('the schema level');
        if ($level < 0) {
            throw $reader->malformed(\sprintf('the schema level %d is negative.', $level));
        }
        $reader->finish();
        return new self($level);
    }
}
