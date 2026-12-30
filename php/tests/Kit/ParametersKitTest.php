<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Kit;

use Mnemic\MqlType;
use Mnemic\Protocol\Internal\Reader;
use Mnemic\Protocol\Parameters;
use Mnemic\Tests\Support\Kit;
use Mnemic\Typed;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;

/**
 * Every vector of the kit's `parameters.json`: each value encodes to its tag and bytes, bound with its type and, where
 * its PHP type alone names that type, bound as it is; and each tag and bytes decode to the value.
 */
final class ParametersKitTest extends TestCase
{
    /** The MQL types a PHP value binds as by its PHP type alone, without `Typed`. */
    private const array PLAIN = ['NULL', 'STRING', 'INT64', 'FLOAT64', 'BOOL', 'GUID', 'DATETIME', 'BYTES', 'DATEONLY', 'TIMEONLY', 'DECIMAL', 'VECTOR'];

    /**
     * @return array<string, array{array<string, mixed>}>
     */
    public static function vectors(): array
    {
        return Kit::cases('parameters.json', 'parameters');
    }

    /**
     * The vectors whose type a PHP value has without `Typed`.
     *
     * @return array<string, array{array<string, mixed>}>
     */
    public static function plainVectors(): array
    {
        return array_filter(self::vectors(), static fn(array $case): bool => \in_array($case[0]['type'], self::PLAIN, true));
    }

    /**
     * @param array<string, mixed> $vector
     */
    #[DataProvider('vectors')]
    public function testEncodesTheValueWithItsType(array $vector): void
    {
        $type = Kit::string($vector['type']);
        $value = Kit::value($type, $vector['value']);
        $bound = $type === 'NULL' ? null : Typed::of(MqlType::fromName($type), $value);
        $this->assertEncodes($vector, Parameters::encode($bound));
    }

    /**
     * @param array<string, mixed> $vector
     */
    #[DataProvider('plainVectors')]
    public function testEncodesAValueItsPhpTypeNames(array $vector): void
    {
        $type = Kit::string($vector['type']);
        $this->assertEncodes($vector, Parameters::encode(Kit::value($type, $vector['value'])));
    }

    /**
     * @param array<string, mixed> $vector
     */
    #[DataProvider('vectors')]
    public function testDecodesTheTagAndBytes(array $vector): void
    {
        $reader = new Reader(Kit::bytes($vector['bytes']), 'A parameter');
        $decoded = Parameters::decode(Kit::int($vector['tag']), $reader);
        $reader->finish();
        $expected = Kit::value(Kit::string($vector['type']), $vector['value']);
        self::assertTrue(Kit::same($expected, $decoded), Kit::show($decoded) . ' is not ' . Kit::show($expected));
    }

    /**
     * @param array<string, mixed> $vector
     * @param array{int, string} $encoded
     */
    private function assertEncodes(array $vector, array $encoded): void
    {
        self::assertSame(Kit::int($vector['tag']), $encoded[0]);
        if (($vector['encodeExact'] ?? true) !== false) {
            self::assertSame(Kit::string($vector['bytes']), bin2hex($encoded[1]));
        }
    }
}
