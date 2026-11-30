<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal;

/**
 * A Ping awaiting its Pong, which Pongs answer in the order of the Pings.
 *
 * @internal
 */
final class PingWait
{
    public ?float $answeredAt = null;

    public function __construct(
        public readonly float $sentAt,
    ) {}

    public function answered(float $at): void
    {
        $this->answeredAt = $at;
    }
}
