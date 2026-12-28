<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

/**
 * What a pool knows of its own writes: for each database the highest position any answer told, and whether the position of
 * a write is unknown, since when.
 *
 * @internal
 */
final class OwnWrites
{
    /** @var array<string, int> by the database's name in lower case behind a letter, which keeps a name of digits text */
    private array $highest = [];
    /** @var array<string, int> when the position of a write was last lost */
    private array $lostAt = [];
    private ?int $forgotAt = null;
    private int $lastStamp = 0;

    /**
     * A moment of `$now`, later than every moment given before: two things of one millisecond still have an order, by which
     * a statement was sent before the loss of a write was known, or after it.
     */
    public function stamp(int $now): int
    {
        return $this->lastStamp = max(self::stampOf($now), $this->lastStamp + 1);
    }

    /** The first moment of a millisecond. */
    public static function stampOf(int $now): int
    {
        return $now << 20;
    }

    /**
     * An answer to a statement sent at the moment `$sentAt` told a position. A position asked for before every position was
     * forgotten is one of a group that started again, and says nothing.
     */
    public function told(string $database, int $value, bool $current, int $sentAt): void
    {
        if ($this->forgotAt !== null && $sentAt < $this->forgotAt) {
            return;
        }
        $key = self::key($database);
        $this->highest[$key] = max($this->highest[$key] ?? -1, $value);
        // The answer to a statement already under way when the loss was known may not cover the write.
        if ($current && isset($this->lostAt[$key]) && $sentAt > $this->lostAt[$key]) {
            unset($this->lostAt[$key]);
        }
    }

    /** Nobody told the position of a write. */
    public function lost(int $now, string $database): void
    {
        $this->lostAt[self::key($database)] = $this->stamp($now);
    }

    public function isLost(string $database): bool
    {
        return isset($this->lostAt[self::key($database)]);
    }

    /** The highest position any answer told, or null while none did. */
    public function highest(string $database): ?int
    {
        return $this->highest[self::key($database)] ?? null;
    }

    public function forget(int $now): void
    {
        $this->highest = [];
        $this->lostAt = [];
        $this->forgotAt = $this->stamp($now);
    }

    private static function key(string $database): string
    {
        return 'd' . strtolower($database);
    }
}
