<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\DateOnly;
use Mnemic\DateTime;
use Mnemic\Exception\ValueException;
use Mnemic\RoundingMode;
use Mnemic\TimeOnly;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;

/**
 * `DateTime`, `DateOnly` and `TimeOnly` keep 100 ns ticks and the offset exactly; their conversions to and from PHP's
 * microsecond types refuse a value they cannot hold unless a rounding mode is named.
 */
final class TemporalTest extends TestCase
{
    public function testTheUnixEpochIsTheValuesPagesConstant(): void
    {
        $epoch = DateTime::parse('1970-01-01T00:00:00Z');
        self::assertSame(621_355_968_000_000_000, $epoch->utcTicks);
        self::assertSame(0, $epoch->toUnixMicroseconds());
        self::assertSame('1970-01-01T00:00:00.0000000+00:00', $epoch->toString());
    }

    public function testTheValuesPagesExampleHoldsItsOffset(): void
    {
        $value = DateTime::parse('2024-06-15T10:00:00+02:00');
        self::assertSame(638_540_352_000_000_000, $value->utcTicks);
        self::assertSame(120, $value->offsetMinutes);
        self::assertSame('2024-06-15T08:00:00.0000000+00:00', $value->withOffset(0)->toString());
        self::assertTrue($value->sameInstant($value->withOffset(-300)));
        self::assertFalse($value->equals($value->withOffset(-300)));
    }

    /**
     * @return array<string, array{string}>
     */
    public static function refusedTexts(): array
    {
        return [
            'a wall clock before year 1' => ['0001-01-01T00:00:00.0000000+00:01'],
            'a wall clock after year 9999' => ['9999-12-31T23:59:59.9999999-00:01'],
            'an offset beyond 14 hours' => ['2024-01-01T00:00:00+14:01'],
            'a leap second' => ['2016-12-31T23:59:60Z'],
            'February 30' => ['2024-02-30T00:00:00Z'],
            'eight fraction digits' => ['2024-01-01T00:00:00.12345678Z'],
            'no offset' => ['2024-01-01T00:00:00'],
            'an offset of 60 minutes past the hour' => ['2024-01-01T00:00:00+01:60'],
        ];
    }

    #[DataProvider('refusedTexts')]
    public function testADateTimeOutsideItsRangeIsRefused(string $text): void
    {
        $this->expectException(ValueException::class);
        DateTime::parse($text);
    }

    public function testAPhpDateTimeConvertsExactly(): void
    {
        $value = DateTime::fromDateTimeInterface(new \DateTimeImmutable('2024-06-15T10:30:45.123456+02:00'));
        self::assertSame('2024-06-15T10:30:45.1234560+02:00', $value->toString());
        $before = DateTime::fromDateTimeInterface(new \DateTimeImmutable('1969-12-31T23:59:59.5Z'));
        self::assertSame('1969-12-31T23:59:59.5000000+00:00', $before->toString());
        $named = DateTime::fromDateTimeInterface(new \DateTimeImmutable('2024-07-01 12:00:00', new \DateTimeZone('Europe/Stockholm')));
        self::assertSame(120, $named->offsetMinutes);
        self::assertSame('2024-07-01T10:00:00.0000000+00:00', $named->withOffset(0)->toString());
        $earliest = DateTime::fromDateTimeInterface(new \DateTimeImmutable('0001-01-01T00:00:00Z'));
        self::assertSame(0, $earliest->utcTicks);
    }

    public function testAPhpDateTimeTheTypeCannotHoldIsRefused(): void
    {
        $refused = [];
        $values = [
            'local mean time' => new \DateTimeImmutable('1800-01-01 12:00:00', new \DateTimeZone('Europe/Amsterdam')),
            'year 10000' => (new \DateTimeImmutable('2000-01-01T00:00:00Z'))->setDate(10000, 1, 1),
            'year 0' => (new \DateTimeImmutable('2000-01-01T00:00:00Z'))->setDate(0, 12, 31),
            'an offset beyond 14 hours' => new \DateTimeImmutable('2024-01-01T00:00:00+15:00'),
        ];
        foreach ($values as $name => $value) {
            try {
                DateTime::fromDateTimeInterface($value);
            } catch (ValueException) {
                $refused[] = $name;
            }
        }
        self::assertSame(array_keys($values), $refused);
    }

    public function testTheConversionToPhpRefusesTicksBelowAMicrosecond(): void
    {
        $exact = DateTime::parse('2024-06-15T10:30:45.1234560+02:00');
        self::assertSame('2024-06-15T10:30:45.123456+02:00', $exact->toDateTimeImmutable()->format('Y-m-d\TH:i:s.uP'));
        $fine = DateTime::parse('2024-06-15T10:30:45.1234567+02:00');
        self::assertSame('2024-06-15T10:30:45.123457+02:00', $fine->toDateTimeImmutable(RoundingMode::HalfEven)->format('Y-m-d\TH:i:s.uP'));
        self::assertSame('2024-06-15T10:30:45.123456+02:00', $fine->toDateTimeImmutable(RoundingMode::TowardsZero)->format('Y-m-d\TH:i:s.uP'));
        self::assertSame(1_718_440_245_123_457, $fine->toUnixMicroseconds(RoundingMode::HalfAwayFromZero));
        // Five ticks before the epoch is half a microsecond before it.
        $negative = DateTime::parse('1969-12-31T23:59:59.9999995Z');
        self::assertSame(0, $negative->toUnixMicroseconds(RoundingMode::TowardsZero));
        self::assertSame(0, $negative->toUnixMicroseconds(RoundingMode::HalfEven));
        self::assertSame(-1, $negative->toUnixMicroseconds(RoundingMode::HalfAwayFromZero));
        self::assertSame(-1, $negative->toUnixMicroseconds(RoundingMode::NegativeInfinity));
        $this->expectException(ValueException::class);
        $fine->toDateTimeImmutable();
    }

    public function testTheLastInstantRoundsPastYear9999OnlyInPhp(): void
    {
        $last = DateTime::parse('9999-12-31T23:59:59.9999999Z');
        self::assertSame('10000-01-01T00:00:00.000000+00:00', $last->toDateTimeImmutable(RoundingMode::HalfEven)->format('Y-m-d\TH:i:s.uP'));
    }

    public function testDateOnlyKeepsTheCalendarDate(): void
    {
        self::assertSame(739_051, DateOnly::parse('2024-06-15')->dayNumber);
        self::assertSame(719_162, DateOnly::of(1970, 1, 1)->dayNumber);
        self::assertSame('9999-12-31', (new DateOnly(3_652_058))->toString());
        $date = DateOnly::fromDateTimeInterface(new \DateTimeImmutable('2024-02-29 23:30:00', new \DateTimeZone('Pacific/Auckland')));
        self::assertSame([2024, 2, 29], [$date->year(), $date->month(), $date->day()]);
        self::assertSame('2024-02-29 00:00:00 UTC', $date->toDateTimeImmutable()->format('Y-m-d H:i:s T'));
        $refused = 0;
        foreach (['2023-02-29', '0000-12-31', '2024-13-01', '24-01-01'] as $text) {
            try {
                DateOnly::parse($text);
            } catch (ValueException) {
                $refused++;
            }
        }
        self::assertSame(4, $refused);
    }

    public function testTimeOnlyKeepsItsTicks(): void
    {
        self::assertSame(378_000_000_000, TimeOnly::of(10, 30)->ticks);
        self::assertSame('23:59:59.9999999', (new TimeOnly(863_999_999_999))->toString());
        $time = TimeOnly::parse('12:34:56.789');
        self::assertSame([12, 34, 56, 7_890_000], [$time->hour(), $time->minute(), $time->second(), $time->fraction()]);
        self::assertSame('07:08:09.0000120', TimeOnly::fromDateTimeInterface(new \DateTimeImmutable('2024-01-01T07:08:09.000012Z'))->toString());
        $this->expectException(ValueException::class);
        new TimeOnly(864_000_000_000);
    }
}
