<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol;

use Mnemic\Exception\ProtocolException;
use Mnemic\Internal\Binary;

/**
 * Cuts the frames of a byte stream: it buffers until it has a frame's four length bytes, checks the length at once,
 * below 1 or above 16,777,216 being malformed, and then waits for exactly that many bytes. One read may hold part of a
 * frame or several frames.
 */
final class FrameReader
{
    /** The largest `length` of a server frame, and of a client frame once a Connect succeeded. */
    public const int MAX_FRAME_LENGTH = 16_777_216;
    /** The largest `length` of a client frame before a Connect succeeded. */
    public const int MAX_UNAUTHENTICATED_FRAME_LENGTH = 16_384;
    /** How far the consumed head of the buffer may grow before it is cut off. */
    private const int COMPACT_AFTER = 65_536;

    private string $buffer = '';
    private int $offset = 0;

    public function feed(string $data): void
    {
        if ($this->offset > 0 && $this->offset === \strlen($this->buffer)) {
            $this->buffer = $data;
            $this->offset = 0;
            return;
        }
        $this->buffer .= $data;
    }

    /** The bytes read but not cut into a frame yet. */
    public function buffered(): int
    {
        return \strlen($this->buffer) - $this->offset;
    }

    /**
     * The next complete frame's opcode and body, or null until one has arrived.
     *
     * @return array{int, string}|null
     */
    public function next(): ?array
    {
        if ($this->buffered() < 4) {
            return null;
        }
        $length = Binary::i32($this->buffer, $this->offset);
        if ($length < 1 || $length > self::MAX_FRAME_LENGTH) {
            throw new ProtocolException(\sprintf('A frame has the length %d, outside 1 to 16777216.', $length));
        }
        if ($this->buffered() < 4 + $length) {
            return null;
        }
        $opcode = \ord($this->buffer[$this->offset + 4]);
        $body = substr($this->buffer, $this->offset + 5, $length - 1);
        $this->offset += 4 + $length;
        if ($this->offset > self::COMPACT_AFTER && $this->offset * 2 > \strlen($this->buffer)) {
            $this->buffer = substr($this->buffer, $this->offset);
            $this->offset = 0;
        }
        return [$opcode, $body];
    }

    /** The stream ended: malformed unless it ended between frames. */
    public function endOfStream(): void
    {
        if ($this->buffered() > 0) {
            throw new ProtocolException(\sprintf('The stream ended inside a frame, %d bytes into it.', $this->buffered()));
        }
    }
}
