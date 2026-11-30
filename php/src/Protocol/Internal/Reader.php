<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol\Internal;

use Mnemic\Exception\ProtocolException;
use Mnemic\Internal\Binary;
use Mnemic\Protocol\Text;
use Mnemic\Uuid;

/**
 * A cursor over one frame body: every read past its end, and every byte left at `finish`, is malformed, and so is text
 * that is not strict UTF-8.
 *
 * @internal
 */
final class Reader
{
    private int $position;
    private readonly int $end;

    public function __construct(
        private readonly string $data,
        private readonly string $what,
        int $start = 0,
        ?int $end = null,
    ) {
        $this->position = $start;
        $this->end = $end ?? \strlen($data);
    }

    public function position(): int
    {
        return $this->position;
    }

    public function remaining(): int
    {
        return $this->end - $this->position;
    }

    public function u8(string $field): int
    {
        return \ord($this->data[$this->need(1, $field)]);
    }

    public function marker(string $field): bool
    {
        $value = $this->u8($field);
        if ($value > 1) {
            throw $this->malformed(\sprintf('%s is %d, but a marker is 0 or 1.', $field, $value));
        }
        return $value === 1;
    }

    public function u16(string $field): int
    {
        return Binary::u16($this->data, $this->need(2, $field));
    }

    public function i16(string $field): int
    {
        return Binary::i16($this->data, $this->need(2, $field));
    }

    public function u32(string $field): int
    {
        return Binary::u32($this->data, $this->need(4, $field));
    }

    public function i32(string $field): int
    {
        return Binary::i32($this->data, $this->need(4, $field));
    }

    public function i64(string $field): int
    {
        return Binary::i64($this->data, $this->need(8, $field));
    }

    public function float64(string $field): float
    {
        return Binary::float64($this->data, $this->need(8, $field));
    }

    public function take(int $count, string $field): string
    {
        return substr($this->data, $this->need($count, $field), $count);
    }

    public function skip(int $count, string $field): void
    {
        $this->need($count, $field);
    }

    /** `$count` bytes of strict UTF-8. */
    public function text(int $count, string $field): string
    {
        $text = $this->take($count, $field);
        if (!Text::isUtf8($text)) {
            throw $this->malformed(\sprintf('%s is not strict UTF-8.', $field));
        }
        return $text;
    }

    /** Text behind a one-byte unsigned length. */
    public function textU8(string $field): string
    {
        return $this->text($this->u8($field), $field);
    }

    /** Text behind a two-byte unsigned length. */
    public function textU16(string $field): string
    {
        return $this->text($this->u16($field), $field);
    }

    /** A short string of a result schema: a signed 16-bit length, 0 to 32,767, then strict UTF-8. */
    public function textI16(string $field): string
    {
        $count = $this->i16($field);
        if ($count < 0) {
            throw $this->malformed(\sprintf('%s has the negative length %d.', $field, $count));
        }
        return $this->text($count, $field);
    }

    /** A signed 32-bit length, never negative. */
    public function lengthI32(string $field): int
    {
        $count = $this->i32($field);
        if ($count < 0) {
            throw $this->malformed(\sprintf('%s has the negative length %d.', $field, $count));
        }
        return $count;
    }

    public function textI32(string $field): string
    {
        return $this->text($this->lengthI32($field), $field);
    }

    public function bytesI32(string $field): string
    {
        return $this->take($this->lengthI32($field), $field);
    }

    public function guid(string $field): Uuid
    {
        return Uuid::fromBytes($this->take(16, $field));
    }

    /** A GUID that is never all zeros. */
    public function nonzeroGuid(string $field): Uuid
    {
        $guid = $this->guid($field);
        if ($guid->isNil()) {
            throw $this->malformed(\sprintf('%s is the all-zero GUID.', $field));
        }
        return $guid;
    }

    public function finish(): void
    {
        if ($this->position !== $this->end) {
            throw new ProtocolException(\sprintf(
                '%s has %d bytes after its last field.',
                $this->what,
                $this->end - $this->position,
            ));
        }
    }

    public function malformed(string $message): ProtocolException
    {
        return new ProtocolException($this->what . ': ' . $message);
    }

    /** The offset of the next `$count` bytes, which the cursor then moves past. */
    private function need(int $count, string $field): int
    {
        $start = $this->position;
        if ($count < 0 || $this->end - $start < $count) {
            throw $this->malformed(\sprintf('%s runs past the end of its body.', $field));
        }
        $this->position = $start + $count;
        return $start;
    }
}
