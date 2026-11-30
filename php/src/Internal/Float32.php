<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal;

/**
 * IEEE 754 binary32 values held in PHP's binary64 float, which holds every one of them exactly.
 *
 * @internal
 */
final class Float32
{
    private function __construct() {}

    /** The binary32 value nearest `$value`, ties to even, as the platform's float conversion rounds. */
    public static function nearest(float $value): float
    {
        return Binary::float32(pack('g', $value), 0);
    }

    /** Whether a float is a binary32 value exactly, NaN and the infinities included. */
    public static function isExact(float $value): bool
    {
        return is_nan($value) || self::nearest($value) === $value;
    }
}
