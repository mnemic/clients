<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

use Mnemic\Exception\ValueException;
use Mnemic\Protocol\RequestOptions;

/**
 * How old the data of a declared read may be: seconds, as every time the client's options take, that are whole
 * milliseconds from 1 to an hour, as the wire carries them.
 *
 * @internal
 */
final class Staleness
{
    private function __construct() {}

    /** The milliseconds, or null for an age no declared read has. */
    public static function milliseconds(float $seconds): ?int
    {
        $ms = $seconds * 1000;
        if (!($ms >= 0.5) || $ms > RequestOptions::MAX_STALENESS_MS) {
            return null;
        }
        $whole = (int) round($ms);
        // A fraction of a millisecond is refused rather than rounded; what a float leaves of a decimal fraction is not one.
        return abs($ms - $whole) < 1e-6 ? $whole : null;
    }

    /** The milliseconds of an option or a call's own `staleness`. */
    public static function of(float $seconds): int
    {
        return self::milliseconds($seconds)
            ?? throw new ValueException('The age of a declared read is 0.001 to 3600 seconds, in whole milliseconds.');
    }
}
