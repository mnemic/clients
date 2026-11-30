<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

use Mnemic\Exception\ValueException;
use Mnemic\Internal\Calendar;

/**
 * A `DATEONLY`: a calendar date of the proleptic Gregorian calendar, as its day number since 0001-01-01, which is day
 * 0, to 9999-12-31, day 3,652,058.
 */
final readonly class DateOnly implements \Stringable
{
    public function __construct(
        /** Days since 0001-01-01, 0 to 3,652,058. */
        public int $dayNumber,
    ) {
        if ($dayNumber < 0 || $dayNumber > Calendar::MAX_DAY) {
            throw new ValueException(\sprintf('A DATEONLY day number is 0 to 3652058, not %d.', $dayNumber));
        }
    }

    public static function of(int $year, int $month, int $day): self
    {
        if (!Calendar::isDate($year, $month, $day)) {
            throw new ValueException(\sprintf('%d-%d-%d is no date of years 1 to 9999.', $year, $month, $day));
        }
        return new self(Calendar::dayNumber($year, $month, $day));
    }

    /** The date of `yyyy-MM-dd` text. */
    public static function parse(string $text): self
    {
        if (preg_match('/\A([0-9]{4})-([0-9]{2})-([0-9]{2})\z/', $text, $match) !== 1) {
            throw new ValueException(\sprintf('"%s" is no DATEONLY text such as 2024-02-29.', $text));
        }
        return self::of((int) $match[1], (int) $match[2], (int) $match[3]);
    }

    /** The date on the wall clock of a PHP date and time, in its own time zone. */
    public static function fromDateTimeInterface(\DateTimeInterface $value): self
    {
        return self::of((int) $value->format('Y'), (int) $value->format('n'), (int) $value->format('j'));
    }

    public function year(): int
    {
        return Calendar::date($this->dayNumber)[0];
    }

    public function month(): int
    {
        return Calendar::date($this->dayNumber)[1];
    }

    public function day(): int
    {
        return Calendar::date($this->dayNumber)[2];
    }

    /** Midnight of this date in a time zone, UTC unless one is given. */
    public function toDateTimeImmutable(?\DateTimeZone $zone = null): \DateTimeImmutable
    {
        [$year, $month, $day] = Calendar::date($this->dayNumber);
        return (new \DateTimeImmutable('now', $zone ?? new \DateTimeZone('UTC')))
            ->setDate($year, $month, $day)
            ->setTime(0, 0);
    }

    public function equals(self $other): bool
    {
        return $this->dayNumber === $other->dayNumber;
    }

    public function compareTo(self $other): int
    {
        return $this->dayNumber <=> $other->dayNumber;
    }

    /** The date as `yyyy-MM-dd`. */
    public function toString(): string
    {
        [$year, $month, $day] = Calendar::date($this->dayNumber);
        return \sprintf('%04d-%02d-%02d', $year, $month, $day);
    }

    public function __toString(): string
    {
        return $this->toString();
    }
}
