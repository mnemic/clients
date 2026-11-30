<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal;

use Mnemic\RoundingMode;

/**
 * Day numbers of the proleptic Gregorian calendar, counted from 0001-01-01 as day 0, and the ticks of 100 ns every
 * temporal value counts, in integer arithmetic alone.
 *
 * The conversions are Howard Hinnant's days_from_civil and civil_from_days ("chrono-Compatible Low-Level Date
 * Algorithms", https://howardhinnant.github.io/date_algorithms.html), shifted to count from 0001-01-01.
 *
 * @internal
 */
final class Calendar
{
    public const int TICKS_PER_MICROSECOND = 10;
    public const int TICKS_PER_SECOND = 10_000_000;
    public const int TICKS_PER_MINUTE = 600_000_000;
    public const int TICKS_PER_HOUR = 36_000_000_000;
    public const int TICKS_PER_DAY = 864_000_000_000;
    /** 9999-12-31T23:59:59.9999999 in ticks since 0001-01-01. */
    public const int MAX_TICKS = 3_155_378_975_999_999_999;
    /** 9999-12-31 as days since 0001-01-01. */
    public const int MAX_DAY = 3_652_058;
    /** 1970-01-01 as days since 0001-01-01. */
    public const int UNIX_EPOCH_DAY = 719_162;
    /** 1970-01-01T00:00:00Z in ticks since 0001-01-01. */
    public const int UNIX_EPOCH_TICKS = 621_355_968_000_000_000;
    /** 0001-01-01T00:00:00Z in Unix seconds. */
    public const int MIN_UNIX_SECONDS = -62_135_596_800;
    /** 9999-12-31T23:59:59Z in Unix seconds. */
    public const int MAX_UNIX_SECONDS = 253_402_300_799;
    /** The largest offset from UTC a DATETIME holds, ±14:00, in minutes. */
    public const int MAX_OFFSET_MINUTES = 840;

    private function __construct() {}

    /**
     * The day number of a date, which the caller checked is a date of years 1 to 9999.
     */
    public static function dayNumber(int $year, int $month, int $day): int
    {
        $year -= $month <= 2 ? 1 : 0;
        $era = intdiv($year, 400);
        $yearOfEra = $year - $era * 400;
        $dayOfYear = intdiv(153 * ($month > 2 ? $month - 3 : $month + 9) + 2, 5) + $day - 1;
        $dayOfEra = $yearOfEra * 365 + intdiv($yearOfEra, 4) - intdiv($yearOfEra, 100) + $dayOfYear;
        return $era * 146_097 + $dayOfEra - 719_468 + self::UNIX_EPOCH_DAY;
    }

    /**
     * The year, month and day of a day number from 0 on.
     *
     * @return array{int, int, int}
     */
    public static function date(int $dayNumber): array
    {
        $days = $dayNumber - self::UNIX_EPOCH_DAY + 719_468;
        $era = intdiv($days, 146_097);
        $dayOfEra = $days - $era * 146_097;
        $yearOfEra = intdiv(
            $dayOfEra - intdiv($dayOfEra, 1460) + intdiv($dayOfEra, 36_524) - intdiv($dayOfEra, 146_096),
            365,
        );
        $year = $yearOfEra + $era * 400;
        $dayOfYear = $dayOfEra - (365 * $yearOfEra + intdiv($yearOfEra, 4) - intdiv($yearOfEra, 100));
        $shifted = intdiv(5 * $dayOfYear + 2, 153);
        $day = $dayOfYear - intdiv(153 * $shifted + 2, 5) + 1;
        $month = $shifted < 10 ? $shifted + 3 : $shifted - 9;
        return [$month <= 2 ? $year + 1 : $year, $month, $day];
    }

    /** Whether a year, month and day name a date of years 1 to 9999. */
    public static function isDate(int $year, int $month, int $day): bool
    {
        return $year >= 1 && $year <= 9999 && $month >= 1 && $month <= 12 && $day >= 1
            && $day <= self::daysInMonth($year, $month);
    }

    public static function daysInMonth(int $year, int $month): int
    {
        if ($month === 2) {
            return ($year % 4 === 0 && $year % 100 !== 0) || $year % 400 === 0 ? 29 : 28;
        }
        return $month === 4 || $month === 6 || $month === 9 || $month === 11 ? 30 : 31;
    }

    /**
     * `$numerator ÷ $divisor` for a positive divisor: exact, or rounded by `$mode`; null when the division is not
     * exact and no mode was given.
     */
    public static function divide(int $numerator, int $divisor, ?RoundingMode $mode): ?int
    {
        \assert($divisor > 0);
        $quotient = intdiv($numerator, $divisor);
        $remainder = $numerator % $divisor;
        if ($remainder === 0) {
            return $quotient;
        }
        if ($mode === null) {
            return null;
        }
        $negative = $numerator < 0;
        if ($mode->roundsUp(abs($remainder) * 2 <=> $divisor, $negative, $quotient % 2 !== 0)) {
            $quotient += $negative ? -1 : 1;
        }
        return $quotient;
    }

    /**
     * The text of a fraction of a second in ticks, seven digits.
     */
    public static function fraction(int $ticks): string
    {
        return str_pad((string) $ticks, 7, '0', STR_PAD_LEFT);
    }

    /**
     * The ticks of a fraction of a second written as 1 to 7 decimal digits.
     */
    public static function fractionTicks(string $digits): int
    {
        return (int) str_pad($digits, 7, '0');
    }
}
