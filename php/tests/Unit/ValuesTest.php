<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\Bytes;
use Mnemic\DateTime;
use Mnemic\Decimal;
use Mnemic\Exception\ProtocolException;
use Mnemic\Exception\ValueException;
use Mnemic\MqlType;
use Mnemic\PinnedReference;
use Mnemic\Protocol\ClientFrames;
use Mnemic\Protocol\Internal\Reader;
use Mnemic\Protocol\Parameters;
use Mnemic\Typed;
use Mnemic\Uuid;
use Mnemic\Vector;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;

/**
 * The value types and the binding rules the kit leaves out: a PHP type decides the tag, `Typed` names one, and every
 * value no tag carries exactly is refused before anything is sent.
 */
final class ValuesTest extends TestCase
{
    public function testUuidTextAndBytesAreRfc9562Order(): void
    {
        $uuid = Uuid::parse('0192F0C4-7A3E-7B21-9C4D-5E6F708192A3');
        self::assertSame('0192f0c47a3e7b219c4d5e6f708192a3', bin2hex($uuid->bytes));
        self::assertSame('0192f0c4-7a3e-7b21-9c4d-5e6f708192a3', (string) $uuid);
        self::assertTrue(Uuid::parse('0192f0c47a3e7b219c4d5e6f708192a3')->equals($uuid));
        self::assertTrue(Uuid::nil()->isNil());
        self::assertSame(-1, Uuid::nil()->compareTo($uuid));
        $refused = 0;
        foreach (['0192f0c4-7a3e7b21-9c4d-5e6f708192a3', '{0192f0c4-7a3e-7b21-9c4d-5e6f708192a3}', 'x'] as $text) {
            try {
                Uuid::parse($text);
            } catch (ValueException) {
                $refused++;
            }
        }
        self::assertSame(3, $refused);
    }

    public function testVectorsHoldBinary32ComponentsExactly(): void
    {
        self::assertSame([0.25, -1.0, 3.0], (new Vector([0.25, -1, 3]))->components);
        self::assertSame([0.10000000149011612], Vector::nearest([0.1])->components);
        $refused = [];
        $cases = [
            'no binary32 value' => [0.1],
            'empty' => [],
            'NaN' => [\NAN],
            'infinite' => [\INF],
            'beyond the binary32 range' => [1e39],
            'an int no binary32 holds' => [16_777_217],
            'a string' => ['1'],
            'not a list' => ['a' => 1.0],
            'too long' => array_fill(0, 32_769, 0.0),
        ];
        foreach ($cases as $name => $components) {
            try {
                new Vector($components);
            } catch (ValueException) {
                $refused[] = $name;
            }
        }
        self::assertSame(array_keys($cases), $refused);
        $this->expectException(ValueException::class);
        Vector::nearest([\NAN]);
    }

    public function testBytesAreNoString(): void
    {
        self::assertSame([8, "\x02\x00\x00\x00\xFF\x00"], Parameters::encode(new Bytes("\xFF\x00")));
        self::assertSame('00ff', Bytes::fromHex('00FF')->toHex());
        $this->expectException(ValueException::class);
        Parameters::encode("\xFF\x00");
    }

    /**
     * @return array<string, array{mixed}>
     */
    public static function unbindable(): array
    {
        return [
            'an array' => [[1, 2]],
            'an object' => [new \stdClass()],
            'a pinned reference' => [new PinnedReference(7, 1)],
            'a resource-like closure' => [static fn(): int => 1],
            'an enum' => [MqlType::INT32],
            'text that is not UTF-8' => ["\xC3\x28"],
            'a lone surrogate encoded' => ["\xED\xA0\x80"],
        ];
    }

    #[DataProvider('unbindable')]
    public function testAValueNoTagCarriesIsRefused(mixed $value): void
    {
        $this->expectException(ValueException::class);
        Parameters::encode($value);
    }

    public function testARefusalNamesTheTypeOfTheValueItRefuses(): void
    {
        foreach ([[[1, 2], 'array'], [new PinnedReference(7, 1), PinnedReference::class], [MqlType::INT32, MqlType::class]] as [$value, $type]) {
            try {
                Parameters::encode($value);
                self::fail('A value no tag carries was encoded.');
            } catch (ValueException $error) {
                self::assertStringStartsWith('A value of type ' . $type . ' has no MQL parameter encoding.', $error->getMessage());
            }
        }
    }

    public function testAPhpTypeDecidesTheTag(): void
    {
        self::assertSame(3, Parameters::encode(7)[0]);
        self::assertSame(4, Parameters::encode(7.0)[0]);
        self::assertSame(5, Parameters::encode(false)[0]);
        self::assertSame(7, Parameters::encode(new \DateTimeImmutable('2024-01-01T00:00:00Z'))[0]);
        self::assertSame(11, Parameters::encode(Decimal::parse('1'))[0]);
        self::assertSame(1, Parameters::encode('')[0]);
    }

    public function testTypedRefusesAValueNotExactlyOfItsType(): void
    {
        self::assertSame([12, "\x80"], Parameters::encode(Typed::int8(-128)));
        self::assertSame([4, pack('e', 0.10000000149011612)], Parameters::encode(Typed::float32(0.1, nearest: true)));
        self::assertSame([11, Parameters::encode(Decimal::parse('5'))[1]], Parameters::encode(Typed::decimal(5)));
        self::assertSame([0, ''], Parameters::encode(Typed::of(MqlType::INT32, null)));
        $refused = [];
        $cases = [
            'INT8 above its range' => static fn(): Typed => Typed::int8(128),
            'INT32 below its range' => static fn(): Typed => Typed::int32(-2_147_483_649),
            'a FLOAT32 that is not one' => static fn(): Typed => Typed::float32(0.1),
            'a FLOAT32 beyond its range' => static fn(): Typed => Typed::float32(1e39, nearest: true),
            'a FLOAT64 of an int it does not hold' => static fn(): Typed => Typed::float64(9_007_199_254_740_993),
            'an OBJECT' => static fn(): Typed => Typed::of(MqlType::OBJECT, []),
            'an ARRAY' => static fn(): Typed => Typed::of(MqlType::ARRAY, [1]),
            'a bool as an INT32' => static fn(): Typed => Typed::of(MqlType::INT32, true),
            'text that is not UTF-8' => static fn(): Typed => Typed::string("\xFF"),
            'a DECIMAL beyond 96 bits' => static fn(): Typed => Typed::decimal('79228162514264337593543950336'),
        ];
        foreach ($cases as $name => $make) {
            try {
                $make();
            } catch (ValueException) {
                $refused[] = $name;
            }
        }
        self::assertSame(array_keys($cases), $refused);
    }

    public function testParameterEntriesKeepTheirNamesAndRefuseWhatNoFrameHolds(): void
    {
        self::assertSame("\x01\x00\x011\x03" . pack('P', 5), Parameters::encodeAll(['1' => 5]));
        $refused = [];
        $cases = [
            'a name of 256 bytes' => [str_repeat('n', 256) => 1],
            'a name that is not UTF-8' => ["\xFF" => 1],
            'a value no tag carries' => ['v' => [1]],
        ];
        foreach ($cases as $name => $parameters) {
            try {
                Parameters::encodeAll($parameters);
            } catch (ValueException) {
                $refused[] = $name;
            }
        }
        self::assertSame(array_keys($cases), $refused);
        $this->expectException(ValueException::class);
        ClientFrames::executeMql(1, "FROM \xFF");
    }

    /**
     * @return array<string, array{int, string}>
     */
    public static function malformedValues(): array
    {
        return [
            'a tag above 14' => [15, ''],
            'a negative STRING length' => [1, "\xFF\xFF\xFF\xFF"],
            'a STRING cut short' => [1, "\x02\x00\x00\x00a"],
            'a BOOL of 2' => [5, "\x02"],
            'a DECIMAL with a scale of 29' => [11, str_repeat("\x00", 12) . "\x00\x00\x1D\x00"],
            'a DECIMAL with a reserved bit' => [11, str_repeat("\x00", 12) . "\x01\x00\x00\x00"],
            'a DATETIME offset beyond 14 hours' => [7, pack('P', 638_540_352_000_000_000) . pack('v', 841)],
            'a DATETIME wall clock before year 1' => [7, pack('P', 0) . pack('v', 0xFFFF)],
            'a DATEONLY past 9999' => [9, pack('V', 3_652_059)],
            'a TIMEONLY of a whole day' => [10, pack('P', 864_000_000_000)],
            'a VECTOR of no components' => [14, pack('V', 0)],
            'a VECTOR with a NaN' => [14, pack('V', 1) . pack('g', \NAN)],
        ];
    }

    #[DataProvider('malformedValues')]
    public function testAMalformedValueIsAProtocolFault(int $tag, string $bytes): void
    {
        $this->expectException(ProtocolException::class);
        $reader = new Reader($bytes, 'A parameter');
        Parameters::decode($tag, $reader);
        $reader->finish();
    }

    public function testPinnedReferencesCompareTheirKeysExactly(): void
    {
        $uuid = Uuid::nil();
        self::assertTrue((new PinnedReference($uuid, 3))->equals(new PinnedReference(Uuid::nil(), 3)));
        self::assertFalse((new PinnedReference(new Bytes('a'), 3))->equals(new PinnedReference('a', 3)));
        self::assertFalse((new PinnedReference(1, 3))->equals(new PinnedReference(1, 4)));
        $this->expectException(ValueException::class);
        new PinnedReference(1, -1);
    }

    public function testADateTimeKeepsItsOffsetAsAParameter(): void
    {
        [$tag, $bytes] = Parameters::encode(DateTime::parse('2024-06-15T10:00:00+02:00'));
        self::assertSame(7, $tag);
        self::assertSame('0080b627118ddc087800', bin2hex($bytes));
    }
}
