<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support;

use Mnemic\ServerMemory;

/**
 * What one process leaves for the next, in an array.
 */
final class ArrayMemory implements ServerMemory
{
    /** @var array<string, string> */
    public array $holds = [];
    public int $recalls = 0;
    public int $writes = 0;
    /** Whether the cache behind it is gone. */
    public bool $broken = false;

    public function recall(string $key): ?string
    {
        $this->recalls++;
        $this->check();
        return $this->holds[$key] ?? null;
    }

    public function remember(string $key, string $value): void
    {
        $this->writes++;
        $this->check();
        $this->holds[$key] = $value;
    }

    private function check(): void
    {
        if ($this->broken) {
            throw new \RuntimeException('The cache does not answer.');
        }
    }
}
