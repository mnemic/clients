<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

use Mnemic\Exception\ValueException;

/**
 * A `BYTES` value: an opaque byte string, the empty one a present value distinct from NULL. PHP's strings are bytes,
 * and a string binds as `STRING`, so a byte string binds as `BYTES` only inside this wrapper, and a `BYTES` value
 * decodes into one.
 */
final readonly class Bytes
{
    public function __construct(
        /** The bytes, unchanged. */
        public string $bytes,
    ) {}

    /** The bytes of hexadecimal text, two digits a byte, in either case. */
    public static function fromHex(string $hex): self
    {
        if (preg_match('/\A(?:[0-9A-Fa-f]{2})*\z/', $hex) !== 1) {
            throw new ValueException(\sprintf('"%s" is no hexadecimal text of whole bytes.', $hex));
        }
        $bytes = hex2bin($hex);
        \assert($bytes !== false);
        return new self($bytes);
    }

    /** The bytes as lowercase hexadecimal text, two digits a byte. */
    public function toHex(): string
    {
        return bin2hex($this->bytes);
    }

    public function length(): int
    {
        return \strlen($this->bytes);
    }

    public function equals(self $other): bool
    {
        return $this->bytes === $other->bytes;
    }
}
