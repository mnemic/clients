<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\Decimal;
use Mnemic\Exception\ValueException;
use Mnemic\Protocol\Internal\Values;
use Mnemic\RoundingMode;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;

/**
 * `Decimal` holds every DECIMAL exactly: its text keeps the scale and the sign of a zero, it compares by value, and it
 * refuses what does not fit instead of rounding unless a rounding mode is named.
 */
final class DecimalTest extends TestCase
{
    /**
     * @return array<string, array{string, string}>
     */
    public static function texts(): array
    {
        return [
            'an integer' => ['42', '42'],
            'a fraction keeps its trailing zeros' => ['12.50', '12.50'],
            'a negative zero keeps its sign and scale' => ['-0.00', '-0.00'],
            'a leading plus' => ['+1.5', '1.5'],
            'leading zeros go' => ['007.10', '7.10'],
            'a fraction without a whole part' => ['.5', '0.5'],
            'a negative exponent' => ['1.5E-7', '0.00000015'],
            'a positive exponent gives scale 0' => ['1.2e3', '1200'],
            'the smallest step' => ['0.0000000000000000000000000001', '0.0000000000000000000000000001'],
            'the largest magnitude' => ['-79228162514264337593543950335', '-79228162514264337593543950335'],
        ];
    }

    #[DataProvider('texts')]
    public function testTextRoundTripsWithItsScale(string $text, string $canonical): void
    {
        $value = Decimal::parse($text);
        self::assertSame($canonical, $value->toString());
        self::assertTrue(Decimal::parse($canonical)->equals($value));
        self::assertTrue(Values::decodeDecimal(Values::encodeDecimal($value), 0, 'test')->equals($value));
    }

    /**
     * @return array<string, array{string}>
     */
    public static function refusedTexts(): array
    {
        return [
            'a scale above 28' => ['0.00000000000000000000000000001'],
            'a magnitude of 2^96' => ['79228162514264337593543950336'],
            'trailing zeros past scale 28' => ['1.00000000000000000000000000000'],
            'an exponent past the range' => ['1E+29'],
            'no digits' => ['-.'],
            'white space' => [' 1'],
            'a comma' => ['1,5'],
            'NaN' => ['NaN'],
        ];
    }

    #[DataProvider('refusedTexts')]
    public function testTextOutsideTheTypeIsRefusedNotRounded(string $text): void
    {
        $this->expectException(ValueException::class);
        Decimal::parse($text);
    }

    public function testEqualsComparesTheBytesAndCompareToTheValue(): void
    {
        self::assertFalse(Decimal::parse('1.0')->equals(Decimal::parse('1.00')));
        self::assertSame(0, Decimal::parse('1.0')->compareTo(Decimal::parse('1.00')));
        self::assertFalse(Decimal::parse('-0.00')->equals(Decimal::parse('0.00')));
        self::assertSame(0, Decimal::parse('-0.00')->compareTo(Decimal::fromInt(0)));
        self::assertSame(-1, Decimal::parse('-2')->compareTo(Decimal::parse('1')));
        self::assertSame(1, Decimal::parse('0.10')->compareTo(Decimal::parse('0.099999999999999999999999999')));
        self::assertSame(-1, Decimal::parse('-0.5')->compareTo(Decimal::parse('-0.4999')));
        self::assertSame(0, Decimal::parse('-0')->sign());
    }

    public function testIntsConvertBothWaysAndNothingElseDoes(): void
    {
        self::assertSame(\PHP_INT_MIN, Decimal::fromInt(\PHP_INT_MIN)->toInt());
        self::assertSame(\PHP_INT_MAX, Decimal::fromInt(\PHP_INT_MAX)->toInt());
        self::assertSame(12, Decimal::parse('12.000')->toInt());
        self::assertSame(0, Decimal::parse('-0.0')->toInt());
        $refused = [];
        foreach (['12.5', '9223372036854775808', '-9223372036854775809'] as $text) {
            try {
                Decimal::parse($text)->toInt();
            } catch (ValueException) {
                $refused[] = $text;
            }
        }
        self::assertSame(['12.5', '9223372036854775808', '-9223372036854775809'], $refused);
    }

    /**
     * @return array<string, array{string, int, RoundingMode, string}>
     */
    public static function roundings(): array
    {
        return [
            'half even down' => ['2.25', 1, RoundingMode::HalfEven, '2.2'],
            'half even up' => ['2.35', 1, RoundingMode::HalfEven, '2.4'],
            'half odd' => ['2.25', 1, RoundingMode::HalfOdd, '2.3'],
            'half away from zero, negative' => ['-2.25', 1, RoundingMode::HalfAwayFromZero, '-2.3'],
            'half towards zero' => ['2.25', 1, RoundingMode::HalfTowardsZero, '2.2'],
            'more than half' => ['2.251', 1, RoundingMode::HalfTowardsZero, '2.3'],
            'towards zero' => ['-2.29', 1, RoundingMode::TowardsZero, '-2.2'],
            'away from zero' => ['2.21', 1, RoundingMode::AwayFromZero, '2.3'],
            'floor of a negative' => ['-2.21', 1, RoundingMode::NegativeInfinity, '-2.3'],
            'ceiling of a negative' => ['-2.29', 1, RoundingMode::PositiveInfinity, '-2.2'],
            'a negative that rounds to zero keeps its sign' => ['-0.004', 2, RoundingMode::HalfEven, '-0.00'],
            'up to a larger scale' => ['1.5', 3, RoundingMode::HalfEven, '1.500'],
        ];
    }

    #[DataProvider('roundings')]
    public function testRescaleRoundsOnlyByTheModeNamed(string $text, int $scale, RoundingMode $mode, string $expected): void
    {
        self::assertSame($expected, Decimal::parse($text)->rescale($scale, $mode)->toString());
    }

    public function testRescaleRefusesToDropDigitsWithoutAMode(): void
    {
        self::assertSame('1.20', Decimal::parse('1.200')->rescale(2)->toString());
        $this->expectException(ValueException::class);
        Decimal::parse('1.25')->rescale(1);
    }

    public function testRescaleRefusesAMagnitudeOf2To96(): void
    {
        $this->expectException(ValueException::class);
        Decimal::parse('79228162514264337593543950335')->rescale(1);
    }

    public function testTheWordsAreTheWireMantissa(): void
    {
        self::assertSame([0xFFFFFFFF, 0xFFFFFFFF, 0xFFFFFFFF], Decimal::parse(Decimal::MAX_UNSCALED)->words());
        self::assertSame('-1250', Decimal::parse('-12.50')->unscaled());
        self::assertSame('0', Decimal::parse('0.000')->unscaled());
    }
}
