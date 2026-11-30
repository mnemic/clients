<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

use Mnemic\Exception\ValueException;

/**
 * A `GUID`: the 16 bytes of an RFC 9562 UUID in network byte order, as the wire carries it everywhere, so byte i is
 * the i-th pair of hexadecimal digits of its text. Every 16-byte pattern is a value, the nil UUID included.
 */
final readonly class Uuid implements \Stringable
{
    private function __construct(
        /** The 16 bytes, most significant first. */
        public string $bytes,
    ) {}

    public static function fromBytes(string $bytes): self
    {
        if (\strlen($bytes) !== 16) {
            throw new ValueException(\sprintf('A GUID is 16 bytes, not %d.', \strlen($bytes)));
        }
        return new self($bytes);
    }

    /**
     * The UUID text names: 32 hexadecimal digits in either case, in groups of 8, 4, 4, 4 and 12 separated by hyphens,
     * or without the hyphens.
     */
    public static function parse(string $text): self
    {
        if (preg_match('/\A[0-9A-Fa-f]{8}(-?)[0-9A-Fa-f]{4}\1[0-9A-Fa-f]{4}\1[0-9A-Fa-f]{4}\1[0-9A-Fa-f]{12}\z/', $text) !== 1) {
            throw new ValueException(\sprintf('"%s" is no UUID.', $text));
        }
        $bytes = hex2bin(str_replace('-', '', $text));
        \assert($bytes !== false);
        return new self($bytes);
    }

    /** The nil UUID, all 16 bytes zero. */
    public static function nil(): self
    {
        return new self(str_repeat("\0", 16));
    }

    public function isNil(): bool
    {
        return $this->bytes === str_repeat("\0", 16);
    }

    /** The canonical text: 36 lowercase characters, as the server prints a GUID. */
    public function toString(): string
    {
        $hex = bin2hex($this->bytes);
        return substr($hex, 0, 8) . '-' . substr($hex, 8, 4) . '-' . substr($hex, 12, 4) . '-'
            . substr($hex, 16, 4) . '-' . substr($hex, 20);
    }

    public function __toString(): string
    {
        return $this->toString();
    }

    public function equals(self $other): bool
    {
        return $this->bytes === $other->bytes;
    }

    /** -1, 0 or 1 by the bytes in order, which is how UUIDv7 keys order by their time. */
    public function compareTo(self $other): int
    {
        return strcmp($this->bytes, $other->bytes) <=> 0;
    }
}
