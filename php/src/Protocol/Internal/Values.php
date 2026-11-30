<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol\Internal;

use Mnemic\DateOnly;
use Mnemic\DateTime;
use Mnemic\Decimal;
use Mnemic\Exception\ProtocolException;
use Mnemic\Internal\Binary;
use Mnemic\Internal\Calendar;
use Mnemic\TimeOnly;
use Mnemic\Vector;

/**
 * The bytes of each scalar MQL type in both directions, with every range rule the values page sets; a value outside
 * its range is malformed.
 *
 * @internal
 */
final class Values
{
    public const int MAX_DECIMAL_SCALE = 28;
    public const int MAX_VECTOR_DIMENSIONS = 32_768;
    /** Bits 0 to 15 and 24 to 30 of a DECIMAL's flags word, which are zero. */
    private const int DECIMAL_RESERVED = 0x7F00FFFF;

    private function __construct() {}

    public static function decodeDecimal(string $data, int $offset, string $what): Decimal
    {
        $flags = Binary::u32($data, $offset + 12);
        if (($flags & self::DECIMAL_RESERVED) !== 0) {
            throw new ProtocolException($what . ': a DECIMAL sets a reserved flag bit.');
        }
        $scale = ($flags >> 16) & 0xFF;
        if ($scale > self::MAX_DECIMAL_SCALE) {
            throw new ProtocolException(\sprintf('%s: a DECIMAL has the scale %d, above 28.', $what, $scale));
        }
        return Decimal::fromWords(
            Binary::u32($data, $offset),
            Binary::u32($data, $offset + 4),
            Binary::u32($data, $offset + 8),
            $scale,
            ($flags >> 31) === 1,
        );
    }

    /** The 16 bytes of a DECIMAL: its unscaled magnitude's three words, then its scale and its sign. */
    public static function encodeDecimal(Decimal $value): string
    {
        [$low, $middle, $high] = $value->words();
        return pack('VVVV', $low, $middle, $high, ($value->scale << 16) | ($value->negative ? 0x80000000 : 0));
    }

    public static function decodeDateTime(string $data, int $offset, string $what): DateTime
    {
        $ticks = Binary::i64($data, $offset);
        $minutes = Binary::i16($data, $offset + 8);
        if (!DateTime::isValid($ticks, $minutes)) {
            throw new ProtocolException(\sprintf('%s: a DATETIME of %d ticks at offset %d is outside its range.', $what, $ticks, $minutes));
        }
        return new DateTime($ticks, $minutes);
    }

    public static function encodeDateTime(DateTime $value): string
    {
        return Binary::packI64($value->utcTicks) . Binary::packI16($value->offsetMinutes);
    }

    public static function decodeDate(string $data, int $offset, string $what): DateOnly
    {
        $day = Binary::i32($data, $offset);
        if ($day < 0 || $day > Calendar::MAX_DAY) {
            throw new ProtocolException(\sprintf('%s: a DATEONLY day number %d is outside 0 to 3652058.', $what, $day));
        }
        return new DateOnly($day);
    }

    public static function encodeDate(DateOnly $value): string
    {
        return Binary::packI32($value->dayNumber);
    }

    public static function decodeTime(string $data, int $offset, string $what): TimeOnly
    {
        $ticks = Binary::i64($data, $offset);
        if ($ticks < 0 || $ticks >= Calendar::TICKS_PER_DAY) {
            throw new ProtocolException(\sprintf('%s: a TIMEONLY of %d ticks is outside 0 to 863999999999.', $what, $ticks));
        }
        return new TimeOnly($ticks);
    }

    public static function encodeTime(TimeOnly $value): string
    {
        return Binary::packI64($value->ticks);
    }

    /** `$count` finite binary32 components, little-endian, from `$offset`; the caller checked the bytes are there. */
    public static function decodeVector(string $data, int $offset, int $count, string $what): Vector
    {
        \assert($count >= 1);
        $unpacked = unpack('g' . $count, $data, $offset);
        \assert(\is_array($unpacked));
        $components = [];
        foreach ($unpacked as $component) {
            \assert(\is_float($component));
            if (!is_finite($component)) {
                throw new ProtocolException($what . ': a VECTOR component is NaN or infinite.');
            }
            $components[] = $component;
        }
        return new Vector($components);
    }

    public static function decodeBool(string $data, int $offset, string $what): bool
    {
        $value = \ord($data[$offset]);
        if ($value > 1) {
            throw new ProtocolException(\sprintf('%s: a BOOL is %d, not 0 or 1.', $what, $value));
        }
        return $value === 1;
    }
}
