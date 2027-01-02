<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

use Mnemic\Exception\ValueException;
use Mnemic\Uuid;

/**
 * A position of one database of one group, which an application passes on as text and reads nothing from:
 * `group:position:database`.
 *
 * @internal
 */
final readonly class Position implements \Stringable
{
    public function __construct(
        public Uuid $group,
        public int $value,
        public string $database,
    ) {}

    public static function parse(string $text): self
    {
        return self::tryParse($text) ?? throw new ValueException('A position to read after is the text a client gave as the position of an answer.');
    }

    public static function tryParse(string $text): ?self
    {
        if (preg_match('/\A([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}):(0|[1-9][0-9]{0,18}):(.+)\z/s', $text, $match) !== 1) {
            return null;
        }
        $group = Uuid::parse($match[1]);
        // PHP reads digits beyond an INT64 as its greatest, so the text is what tells the two apart.
        $value = (int) $match[2];
        return $group->isNil() || (string) $value !== $match[2] ? null : new self($group, $value, $match[3]);
    }

    /** Whether it is a position of `$group` and of `$database`, whose name has no case of its ASCII letters. */
    public function isOf(Uuid $group, string $database): bool
    {
        return $this->group->equals($group) && strtolower($this->database) === strtolower($database);
    }

    public function __toString(): string
    {
        return $this->group->toString() . ':' . $this->value . ':' . $this->database;
    }
}
