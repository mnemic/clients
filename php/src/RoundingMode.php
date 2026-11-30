<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

/**
 * How a conversion that may lose digits rounds, when the caller asks it to; without one it refuses such a value. The
 * cases are those of PHP 8.4's own `\RoundingMode`, which PHP 8.3 lacks.
 */
enum RoundingMode
{
    /** To the nearer neighbour, a tie away from zero. */
    case HalfAwayFromZero;
    /** To the nearer neighbour, a tie towards zero. */
    case HalfTowardsZero;
    /** To the nearer neighbour, a tie to the even one. */
    case HalfEven;
    /** To the nearer neighbour, a tie to the odd one. */
    case HalfOdd;
    /** Towards zero, dropping what does not fit. */
    case TowardsZero;
    /** Away from zero, whenever anything does not fit. */
    case AwayFromZero;
    /** Towards negative infinity, the floor. */
    case NegativeInfinity;
    /** Towards positive infinity, the ceiling. */
    case PositiveInfinity;

    /**
     * Whether a magnitude rounds up, away from zero, given what was dropped compared with half a unit.
     *
     * @param int $dropped -1 when what was dropped is below half a unit but not zero, 0 at exactly half, 1 above half,
     *                     and null when nothing was dropped
     *
     * @internal
     */
    public function roundsUp(?int $dropped, bool $negative, bool $odd): bool
    {
        if ($dropped === null) {
            return false;
        }
        return match ($this) {
            self::HalfAwayFromZero => $dropped >= 0,
            self::HalfTowardsZero => $dropped > 0,
            self::HalfEven => $dropped > 0 || ($dropped === 0 && $odd),
            self::HalfOdd => $dropped > 0 || ($dropped === 0 && !$odd),
            self::TowardsZero => false,
            self::AwayFromZero => true,
            self::NegativeInfinity => $negative,
            self::PositiveInfinity => !$negative,
        };
    }
}
