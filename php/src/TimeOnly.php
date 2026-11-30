<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

use Mnemic\Exception\ValueException;
use Mnemic\Internal\Calendar;

/**
 * A `TIMEONLY`: a time of day in ticks of 100 ns since midnight, 0 to 863,999,999,999 (23:59:59.9999999).
 */
final readonly class TimeOnly implements \Stringable
{
    public function __construct(
        /** Ticks of 100 ns since midnight. */
        public int $ticks,
    ) {
        if ($ticks < 0 || $ticks >= Calendar::TICKS_PER_DAY) {
            throw new ValueException(\sprintf('A TIMEONLY is 0 to 863999999999 ticks, not %d.', $ticks));
        }
    }

    /**
     * @param int $fraction ticks of 100 ns within the second, 0 to 9,999,999
     */
    public static function of(int $hour, int $minute, int $second = 0, int $fraction = 0): self
    {
        if ($hour < 0 || $hour > 23 || $minute < 0 || $minute > 59 || $second < 0 || $second > 59
            || $fraction < 0 || $fraction >= Calendar::TICKS_PER_SECOND) {
            throw new ValueException(\sprintf('%d:%d:%d and %d ticks is no time of day.', $hour, $minute, $second, $fraction));
        }
        return new self($hour * Calendar::TICKS_PER_HOUR + $minute * Calendar::TICKS_PER_MINUTE
            + $second * Calendar::TICKS_PER_SECOND + $fraction);
    }

    /** The time of `HH:mm:ss` text with up to seven fraction digits, `12:34:56.7890123`. */
    public static function parse(string $text): self
    {
        if (preg_match('/\A([0-9]{2}):([0-9]{2}):([0-9]{2})(?:\.([0-9]{1,7}))?\z/', $text, $match) !== 1) {
            throw new ValueException(\sprintf('"%s" is no TIMEONLY text such as 12:34:56.7890123.', $text));
        }
        return self::of((int) $match[1], (int) $match[2], (int) $match[3], Calendar::fractionTicks($match[4] ?? ''));
    }

    /** The time on the wall clock of a PHP date and time, in its own time zone, its microseconds exactly. */
    public static function fromDateTimeInterface(\DateTimeInterface $value): self
    {
        return self::of(
            (int) $value->format('G'),
            (int) $value->format('i'),
            (int) $value->format('s'),
            (int) $value->format('u') * Calendar::TICKS_PER_MICROSECOND,
        );
    }

    public function hour(): int
    {
        return intdiv($this->ticks, Calendar::TICKS_PER_HOUR);
    }

    public function minute(): int
    {
        return intdiv($this->ticks, Calendar::TICKS_PER_MINUTE) % 60;
    }

    public function second(): int
    {
        return intdiv($this->ticks, Calendar::TICKS_PER_SECOND) % 60;
    }

    /** The ticks within the second, 0 to 9,999,999. */
    public function fraction(): int
    {
        return $this->ticks % Calendar::TICKS_PER_SECOND;
    }

    public function equals(self $other): bool
    {
        return $this->ticks === $other->ticks;
    }

    public function compareTo(self $other): int
    {
        return $this->ticks <=> $other->ticks;
    }

    /** The time as `HH:mm:ss` and seven fraction digits. */
    public function toString(): string
    {
        return \sprintf(
            '%02d:%02d:%02d.%s',
            $this->hour(),
            $this->minute(),
            $this->second(),
            Calendar::fraction($this->fraction()),
        );
    }

    public function __toString(): string
    {
        return $this->toString();
    }
}
