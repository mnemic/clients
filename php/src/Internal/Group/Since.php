<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

use Mnemic\Transport\Waiter;

/**
 * How long ago something began, by two clocks: the one timers use may stand still while the machine sleeps, and the wall
 * clock may be set back, so the longer time is never too short.
 *
 * @internal
 */
final readonly class Since
{
    private float $began;
    private float $wall;

    public function __construct(
        private Waiter $waiter,
    ) {
        $this->began = $waiter->now();
        $this->wall = microtime(true);
    }

    /** The milliseconds, rounded up. */
    public function milliseconds(): int
    {
        return (int) ceil(max($this->waiter->now() - $this->began, microtime(true) - $this->wall, 0.0) * 1000) + 1;
    }
}
