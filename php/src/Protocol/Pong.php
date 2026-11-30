<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol;

use Mnemic\Exception\ProtocolException;
use Mnemic\Protocol\Event\Push;

/**
 * The answer to a Ping: its payload, cut to the first 64 bytes.
 */
final readonly class Pong implements Push
{
    public const int MAX_ECHO = 64;

    public function __construct(
        /** The echoed bytes. */
        public string $echo,
    ) {}

    public static function parse(string $body): self
    {
        if (\strlen($body) > self::MAX_ECHO) {
            throw new ProtocolException(\sprintf('A Pong echoes %d bytes, more than the 64 the server keeps.', \strlen($body)));
        }
        return new self($body);
    }
}
