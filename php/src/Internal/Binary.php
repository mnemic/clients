<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal;

/**
 * Little-endian integers and IEEE 754 floats at an offset of a byte string, in both directions. A reader's caller has
 * checked that the bytes are there.
 *
 * @internal
 */
final class Binary
{
    private function __construct() {}

    public static function u16(string $data, int $offset): int
    {
        $value = unpack('v', $data, $offset);
        \assert(\is_array($value) && \is_int($value[1]));
        return $value[1];
    }

    public static function i16(string $data, int $offset): int
    {
        $value = self::u16($data, $offset);
        return $value >= 0x8000 ? $value - 0x10000 : $value;
    }

    public static function u32(string $data, int $offset): int
    {
        $value = unpack('V', $data, $offset);
        \assert(\is_array($value) && \is_int($value[1]));
        return $value[1];
    }

    public static function i32(string $data, int $offset): int
    {
        $value = self::u32($data, $offset);
        return $value >= 0x80000000 ? $value - 0x100000000 : $value;
    }

    /** A signed 64-bit integer: PHP's int holds the bits of the unsigned form, which is the signed value. */
    public static function i64(string $data, int $offset): int
    {
        $value = unpack('P', $data, $offset);
        \assert(\is_array($value) && \is_int($value[1]));
        return $value[1];
    }

    /** A binary64 value, its bits unchanged. */
    public static function float64(string $data, int $offset): float
    {
        $value = unpack('e', $data, $offset);
        \assert(\is_array($value) && \is_float($value[1]));
        return $value[1];
    }

    /** A binary32 value, held exactly in a binary64 float. */
    public static function float32(string $data, int $offset): float
    {
        $value = unpack('g', $data, $offset);
        \assert(\is_array($value) && \is_float($value[1]));
        return $value[1];
    }

    public static function packU16(int $value): string
    {
        return pack('v', $value);
    }

    public static function packI16(int $value): string
    {
        return pack('v', $value & 0xFFFF);
    }

    public static function packU32(int $value): string
    {
        return pack('V', $value);
    }

    public static function packI32(int $value): string
    {
        return pack('V', $value & 0xFFFFFFFF);
    }

    public static function packI64(int $value): string
    {
        return pack('P', $value);
    }

    public static function packFloat64(float $value): string
    {
        return pack('e', $value);
    }

    public static function packFloat32(float $value): string
    {
        return pack('g', $value);
    }
}
