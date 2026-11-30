<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

use Mnemic\Exception\ValueException;
use Mnemic\Internal\Calendar;

/**
 * A `DATETIME`: an instant in ticks of 100 ns since 0001-01-01T00:00:00Z and the UTC offset in whole minutes it was
 * written with, both exactly as the wire holds them.
 *
 * PHP's `\DateTimeInterface` stops at microseconds, so the conversions to it are explicit calls that refuse a value
 * with ticks below a microsecond unless they are given a rounding mode, and the conversion from it refuses a value it
 * cannot hold: an offset with seconds or beyond ±14:00, or an instant or wall clock outside years 1 to 9999.
 */
final readonly class DateTime implements \Stringable
{
    /**
     * @param int $utcTicks      the instant, 0 to 3,155,378,975,999,999,999 (9999-12-31T23:59:59.9999999Z)
     * @param int $offsetMinutes the offset of the wall clock from UTC, -840 to 840, whose wall clock lies in the same
     *                           range as the instant
     */
    public function __construct(
        public int $utcTicks,
        public int $offsetMinutes = 0,
    ) {
        if (!self::isValid($utcTicks, $offsetMinutes)) {
            throw new ValueException(\sprintf(
                'A DATETIME of %d ticks at offset %d minutes lies outside 0001-01-01 to 9999-12-31 or ±14:00.',
                $utcTicks,
                $offsetMinutes,
            ));
        }
    }

    /** Whether an instant and an offset make a DATETIME: both in range, and the wall clock too. */
    public static function isValid(int $utcTicks, int $offsetMinutes): bool
    {
        if ($utcTicks < 0 || $utcTicks > Calendar::MAX_TICKS || abs($offsetMinutes) > Calendar::MAX_OFFSET_MINUTES) {
            return false;
        }
        $local = $utcTicks + $offsetMinutes * Calendar::TICKS_PER_MINUTE;
        return $local >= 0 && $local <= Calendar::MAX_TICKS;
    }

    /**
     * The DATETIME of ISO 8601 text with its offset: `2024-06-15T10:30:45.1234567+02:00`, with up to seven fraction
     * digits, and `Z` for offset 0.
     */
    public static function parse(string $text): self
    {
        $pattern = '/\A([0-9]{4})-([0-9]{2})-([0-9]{2})T([0-9]{2}):([0-9]{2}):([0-9]{2})(?:\.([0-9]{1,7}))?(?:(Z)|([+-])([0-9]{2}):([0-9]{2}))\z/';
        if (preg_match($pattern, $text, $match) !== 1) {
            throw new ValueException(\sprintf('"%s" is no DATETIME text such as 2024-06-15T10:30:45.1234567+02:00.', $text));
        }
        [$year, $month, $day, $hour, $minute, $second] = array_map(intval(...), \array_slice($match, 1, 6));
        $offset = 0;
        if (($match[8] ?? '') === '') {
            $offsetHours = (int) ($match[10] ?? '');
            $offsetMinutes = (int) ($match[11] ?? '');
            if ($offsetMinutes > 59) {
                throw new ValueException(\sprintf('"%s" has an offset of %d minutes past the hour.', $text, $offsetMinutes));
            }
            $offset = (($match[9] ?? '') === '-' ? -1 : 1) * ($offsetHours * 60 + $offsetMinutes);
        }
        if (!Calendar::isDate($year, $month, $day) || $hour > 23 || $minute > 59 || $second > 59) {
            throw new ValueException(\sprintf('"%s" names no date and time of years 1 to 9999.', $text));
        }
        $local = Calendar::dayNumber($year, $month, $day) * Calendar::TICKS_PER_DAY
            + $hour * Calendar::TICKS_PER_HOUR + $minute * Calendar::TICKS_PER_MINUTE + $second * Calendar::TICKS_PER_SECOND
            + Calendar::fractionTicks($match[7] ?? '');
        return new self($local - $offset * Calendar::TICKS_PER_MINUTE, $offset);
    }

    /**
     * The DATETIME a PHP date and time holds exactly, its instant and its offset at that instant: microseconds become
     * ticks, and a value the type cannot hold is refused.
     */
    public static function fromDateTimeInterface(\DateTimeInterface $value): self
    {
        $seconds = $value->getTimestamp();
        if ($seconds < Calendar::MIN_UNIX_SECONDS || $seconds > Calendar::MAX_UNIX_SECONDS) {
            throw new ValueException(\sprintf('%s lies outside years 1 to 9999.', $value->format(\DATE_RFC3339_EXTENDED)));
        }
        $offsetSeconds = $value->getOffset();
        if ($offsetSeconds % 60 !== 0) {
            throw new ValueException(\sprintf(
                '%s has an offset of %d seconds, which is no whole number of minutes.',
                $value->format(\DATE_RFC3339_EXTENDED),
                $offsetSeconds,
            ));
        }
        $ticks = $seconds * Calendar::TICKS_PER_SECOND + (int) $value->format('u') * Calendar::TICKS_PER_MICROSECOND
            + Calendar::UNIX_EPOCH_TICKS;
        return new self($ticks, intdiv($offsetSeconds, 60));
    }

    /** The instant `$microseconds` after the Unix epoch, at an offset. */
    public static function fromUnixMicroseconds(int $microseconds, int $offsetMinutes = 0): self
    {
        $limit = intdiv(\PHP_INT_MAX, Calendar::TICKS_PER_MICROSECOND);
        if (abs($microseconds) > $limit) {
            throw new ValueException(\sprintf('%d microseconds lie outside years 1 to 9999.', $microseconds));
        }
        return new self($microseconds * Calendar::TICKS_PER_MICROSECOND + Calendar::UNIX_EPOCH_TICKS, $offsetMinutes);
    }

    /** The wall clock in ticks since 0001-01-01T00:00:00: the instant moved by the offset. */
    public function localTicks(): int
    {
        return $this->utcTicks + $this->offsetMinutes * Calendar::TICKS_PER_MINUTE;
    }

    /** The same instant on the wall clock of another offset. */
    public function withOffset(int $offsetMinutes): self
    {
        return new self($this->utcTicks, $offsetMinutes);
    }

    /**
     * Microseconds since the Unix epoch: exact when the value holds whole microseconds, rounded by `$rounding`
     * otherwise, and refused without one.
     */
    public function toUnixMicroseconds(?RoundingMode $rounding = null): int
    {
        $microseconds = Calendar::divide(
            $this->utcTicks - Calendar::UNIX_EPOCH_TICKS,
            Calendar::TICKS_PER_MICROSECOND,
            $rounding,
        );
        if ($microseconds === null) {
            throw self::belowMicroseconds($this);
        }
        return $microseconds;
    }

    /**
     * The PHP date and time of this instant at a fixed offset of its own: exact when the value holds whole
     * microseconds, rounded by `$rounding` otherwise, and refused without one.
     */
    public function toDateTimeImmutable(?RoundingMode $rounding = null): \DateTimeImmutable
    {
        $local = Calendar::divide($this->localTicks(), Calendar::TICKS_PER_MICROSECOND, $rounding);
        if ($local === null) {
            throw self::belowMicroseconds($this);
        }
        $microsecondsPerDay = intdiv(Calendar::TICKS_PER_DAY, Calendar::TICKS_PER_MICROSECOND);
        [$year, $month, $day] = Calendar::date(intdiv($local, $microsecondsPerDay));
        $time = $local % $microsecondsPerDay;
        $offset = abs($this->offsetMinutes);
        $zone = new \DateTimeZone(\sprintf('%s%02d:%02d', $this->offsetMinutes < 0 ? '-' : '+', intdiv($offset, 60), $offset % 60));
        return (new \DateTimeImmutable('now', $zone))
            ->setDate($year, $month, $day)
            ->setTime(
                intdiv($time, 3_600_000_000),
                intdiv($time, 60_000_000) % 60,
                intdiv($time, 1_000_000) % 60,
                $time % 1_000_000,
            );
    }

    /** Whether the instant and the offset are the same, as the conformance kit compares. */
    public function equals(self $other): bool
    {
        return $this->utcTicks === $other->utcTicks && $this->offsetMinutes === $other->offsetMinutes;
    }

    /** Whether the instants are the same, whatever the offsets; MQL compares DATETIME values so. */
    public function sameInstant(self $other): bool
    {
        return $this->utcTicks === $other->utcTicks;
    }

    /** -1, 0 or 1 by the instant, and by the offset between equal instants. */
    public function compareTo(self $other): int
    {
        return [$this->utcTicks, $this->offsetMinutes] <=> [$other->utcTicks, $other->offsetMinutes];
    }

    /** ISO 8601 with seven fraction digits and the offset: `2024-06-15T10:30:45.1234567+02:00`. */
    public function toString(): string
    {
        $local = $this->localTicks();
        [$year, $month, $day] = Calendar::date(intdiv($local, Calendar::TICKS_PER_DAY));
        $time = $local % Calendar::TICKS_PER_DAY;
        $offset = abs($this->offsetMinutes);
        return \sprintf(
            '%04d-%02d-%02dT%02d:%02d:%02d.%s%s%02d:%02d',
            $year,
            $month,
            $day,
            intdiv($time, Calendar::TICKS_PER_HOUR),
            intdiv($time, Calendar::TICKS_PER_MINUTE) % 60,
            intdiv($time, Calendar::TICKS_PER_SECOND) % 60,
            Calendar::fraction($time % Calendar::TICKS_PER_SECOND),
            $this->offsetMinutes < 0 ? '-' : '+',
            intdiv($offset, 60),
            $offset % 60,
        );
    }

    public function __toString(): string
    {
        return $this->toString();
    }

    private static function belowMicroseconds(self $value): ValueException
    {
        return new ValueException(\sprintf(
            '%s holds ticks below a microsecond, which PHP does not; name a rounding mode to drop them.',
            $value->toString(),
        ));
    }
}
