<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\Bytes;
use Mnemic\Decimal;
use Mnemic\Exception\ShapeException;
use Mnemic\Model\Collection;
use Mnemic\Model\Decoder;
use Mnemic\Model\Field;
use Mnemic\Model\Meta;
use Mnemic\MqlType;
use Mnemic\PinnedReference;
use Mnemic\Protocol\Row;
use Mnemic\Protocol\RowDecoder;
use Mnemic\Protocol\Schema\SchemaDecoder;
use Mnemic\Tests\Support\EngineTestCase;
use Mnemic\Tests\Support\Kit;
use Mnemic\Tests\Support\Models\Address;
use Mnemic\Tests\Support\Models\Bike;
use Mnemic\Tests\Support\Models\Branch;
use Mnemic\Tests\Support\Models\Car;
use Mnemic\Tests\Support\Models\Cell;
use Mnemic\Tests\Support\Models\Charge;
use Mnemic\Tests\Support\Models\Color;
use Mnemic\Tests\Support\Models\Door;
use Mnemic\Tests\Support\Models\Grid;
use Mnemic\Tests\Support\Models\Ids;
use Mnemic\Tests\Support\Models\Kind;
use Mnemic\Tests\Support\Models\Leaf;
use Mnemic\Tests\Support\Models\Line;
use Mnemic\Tests\Support\Models\Nested;
use Mnemic\Tests\Support\Models\Pins;
use Mnemic\Tests\Support\Models\Scalars;
use Mnemic\Tests\Support\Models\Tree;
use Mnemic\Tests\Support\Models\Twice;
use Mnemic\Tests\Support\Models\Vehicle;
use Mnemic\Tests\Support\Models\Wall;
use Mnemic\Uuid;
use Mnemic\Vector;
use PHPUnit\Framework\Attributes\DataProvider;

/**
 * Rows and `OBJECT` values decoded into models an application writes by hand, without the generator: the kit's rows
 * of every scalar, nested objects and arrays, pinned references, a polymorphic collection and polymorphic objects;
 * columns found by their names in any order and without regard to case; and every row of another shape refused, a
 * column missing or extra, a value of another type, NULL in a field that is not nullable or in an array's element, an
 * enum value no member names and a subtype no class names. A model no row can fill is refused when its decoder is
 * made, for its own fields or for a model its fields hold or a subtype's class it lists, and a model that holds itself
 * decodes. `Rows::as` decodes a query's rows as they stream.
 */
final class ModelTest extends EngineTestCase
{
    /**
     * The rows of the kit's result case `$name`, as the client hands them over.
     *
     * @return list<Row>
     */
    private static function kitRows(string $name): array
    {
        foreach (Kit::cases('results.json', 'cases') as [$case]) {
            if ($case['name'] !== $name) {
                continue;
            }
            $decoder = new RowDecoder(SchemaDecoder::decode(Kit::bytes($case['schema'])));
            return array_map(static fn(mixed $row): Row => $decoder->decode(Kit::bytes($row)), Kit::list($case['rows']));
        }
        throw new \LogicException('The kit has no result case ' . $name . '.');
    }

    /**
     * A row of the columns and values given, in their order, and a polymorphic row's extension.
     *
     * @param array<string, mixed> $columns
     * @param array<string, mixed>|null $extension
     */
    private static function row(array $columns, ?array $extension = null): Row
    {
        $names = array_map(strval(...), array_keys($columns));
        return new Row(array_values($columns), $names, array_flip($names), $extension);
    }

    /** @return array<string, mixed> */
    private static function meta(): array
    {
        return [
            'ValidFrom' => null,
            'ValidTo' => null,
            'Revision' => 3,
            'CreatedBy' => null,
            'Sealed' => false,
            'CreatedAt' => \Mnemic\DateTime::parse('2024-06-15T08:30:00Z'),
            'SchemaVersion' => 1,
        ];
    }

    public function testEveryScalarDecodesIntoItsTypeAndNullIntoANullableField(): void
    {
        $decoder = Decoder::of(Scalars::class);
        [$full, $empty] = self::kitRows('every scalar type, present and null');
        $scalars = $decoder->fromRow($full);
        self::assertSame([1, -128, 32767, 9007199254740993, 1.5, 0.1, true, 'åäö 日本語'], [$scalars->id, $scalars->i8, $scalars->i16, $scalars->i64, $scalars->f32, $scalars->f64, $scalars->flag, $scalars->text]);
        self::assertSame('12.50', (string) $scalars->dec);
        self::assertSame('0193f2a1-7b5c-7d11-8e2a-91b7c4d05f13', $scalars->uid?->toString());
        self::assertSame('2024-06-15T10:30:45.1234567+02:00', (string) $scalars->at);
        self::assertSame(['2024-02-29', '12:34:56.7890123', '00ff1080'], [(string) $scalars->day, (string) $scalars->time, $scalars->data?->toHex()]);
        $nulls = $decoder->fromRow($empty);
        self::assertSame(2, $nulls->id);
        self::assertSame([null, null, null, null, null, null, null], [$nulls->i8, $nulls->f32, $nulls->dec, $nulls->uid, $nulls->at, $nulls->text, $nulls->data]);
    }

    public function testObjectsArraysAndAVectorDecodeIntoTheirModels(): void
    {
        [$first, $second] = array_map(Decoder::of(Nested::class)->fromRow(...), self::kitRows('nested objects, arrays and a vector'));
        self::assertEquals(new Address('Stockholm', '11122'), $first->address);
        self::assertSame([[1, -2, 3], ['a', '', 'åäö']], [$first->scores, $first->tags]);
        self::assertSame(['00ff', ''], array_map(static fn(Bytes $blob): string => $blob->toHex(), $first->blobs ?? []));
        self::assertEquals([new Line('A-1', 2), new Line('B-2', 1)], $first->lines);
        self::assertSame([[1, 2], [], [3]], $first->matrix);
        self::assertSame([1.0, -0.5, 0.0], $first->embedding?->components);
        // An empty array is an empty list, never NULL, and a NULL array is null.
        self::assertSame([[], [], null, null, null], [$second->scores, $second->tags, $second->blobs, $second->lines, $second->matrix]);
        self::assertEquals(new Address('Malmö', null), $second->address);
    }

    public function testPinnedReferencesDecodeWithTheirKeys(): void
    {
        [$pinned, $bare] = array_map(Decoder::of(Pins::class)->fromRow(...), self::kitRows('a reference, a pinned reference and an array of them'));
        self::assertEquals([7, new PinnedReference(7, 1), [new PinnedReference(7, 1), new PinnedReference(7, 1)]], [$pinned->customerId, $pinned->pin, $pinned->pins]);
        self::assertSame([null, null, []], [$bare->customerId, $bare->pin, $bare->pins]);
        self::assertSame('99.95', (string) $pinned->total);
    }

    public function testAPolymorphicCollectionsRowsDecodeIntoTheClassOfTheirSubtype(): void
    {
        [$car, $bike] = array_map(Decoder::of(Vehicle::class)->fromRow(...), self::kitRows("a polymorphic collection's rows"));
        self::assertInstanceOf(Car::class, $car);
        self::assertSame(['Car', 1, 'roadster', 2, 1], [$car->type, $car->id, $car->label, $car->doors, $car->meta->revision]);
        self::assertGreaterThan(0, $car->envelope->length());
        self::assertInstanceOf(Bike::class, $bike);
        self::assertSame(['Bike', 21], [$bike->type, $bike->gears]);
        self::assertSame('FROM [Kit].[Vehicles] WHERE [Id] = 1', Collection::of(Vehicle::class)->from(" WHERE [Id] = 1\n"));
        self::assertSame(['[Kit].[Vehicles]', 'Id', false, '_type'], [Collection::of(Vehicle::class)->name, Collection::of(Vehicle::class)->primaryKey, Collection::of(Vehicle::class)->temporal, Collection::of(Vehicle::class)->discriminator]);
    }

    public function testPolymorphicObjectsDecodeIntoTheClassOfTheirSubtype(): void
    {
        [$grid] = array_map(Decoder::of(Grid::class)->fromRow(...), self::kitRows('an array of arrays of polymorphic objects'));
        self::assertEquals([[new Wall('brick', 'Wall', 3), new Door('oak', 'Door', 2)], []], $grid->cells);
        $door = Decoder::of(Cell::class)->fromArray(['Kind' => 'pine', '_type' => 'door', 'Width' => 1]);
        self::assertEquals(new Door('pine', 'door', 1), $door, 'a discriminator names its subtype without regard to case');
    }

    public function testColumnsAreFoundByTheirNamesInAnyOrderAndWithoutRegardToCase(): void
    {
        $line = Decoder::of(Line::class)->fromRow(self::row(['QTY' => 3, 'sKU' => 'A-1']));
        self::assertEquals(new Line('A-1', 3), $line);
        self::assertEquals(new Address('Lund', null), Decoder::of(Address::class)->fromArray(['PostalCode' => null, 'City' => 'Lund']));
    }

    /**
     * @return array<string, array{class-string, Row, string}>
     */
    public static function anotherShape(): array
    {
        $car = ['_type' => 'Car', 'Id' => 1, 'Label' => 'roadster', 'Meta' => self::meta(), 'Envelope' => new Bytes('x')];
        return [
            'a column missing' => [Line::class, self::row(['Sku' => 'A-1']), 'Line.Qty is missing.'],
            'a column extra' => [Line::class, self::row(['Sku' => 'A-1', 'Qty' => 1, 'Price' => 2]), 'Line.Price is a column Line does not have.'],
            'a column twice without regard to case' => [Line::class, self::row(['Sku' => 'A-1', 'Qty' => 1, 'SKU' => 'B']), 'Line.SKU names the field Sku names.'],
            'a string for an integer' => [Line::class, self::row(['Sku' => 'A-1', 'Qty' => '1']), 'Line.Qty is a string, not an INT32.'],
            'an integer outside its type' => [Line::class, self::row(['Sku' => 'A-1', 'Qty' => 2 ** 31]), 'Line.Qty is 2147483648, outside INT32.'],
            'an integer for a string' => [Line::class, self::row(['Sku' => 1, 'Qty' => 1]), 'Line.Sku is an int, not a STRING.'],
            'a float no binary32 holds' => [Scalars::class, self::scalars(['F32' => 0.1]), 'Scalars.F32 is 0.1, which no FLOAT32 holds.'],
            'an integer for a DECIMAL' => [Scalars::class, self::scalars(['Dec' => 1]), 'Scalars.Dec is an int, not a DECIMAL.'],
            'a string for BYTES' => [Scalars::class, self::scalars(['Data' => 'x']), 'Scalars.Data is a string, not a BYTES.'],
            'NULL in a field that is not nullable' => [Line::class, self::row(['Sku' => null, 'Qty' => 1]), 'Line.Sku is NULL, which the field is not.'],
            'NULL in an array element' => [Nested::class, self::nested(['Scores' => [1, null]]), 'Nested.Scores[1] is NULL, which no element is.'],
            'NULL in an inner array element' => [Nested::class, self::nested(['Matrix' => [[1], [null]]]), 'Nested.Matrix[1][0] is NULL, which no element is.'],
            'a NULL inner array' => [Nested::class, self::nested(['Matrix' => [null]]), 'Nested.Matrix[0] is NULL, which no element is.'],
            'an object for an array' => [Nested::class, self::nested(['Scores' => ['a' => 1]]), 'Nested.Scores is an array of keys, not an ARRAY.'],
            'an object field missing' => [Nested::class, self::nested(['Address' => ['City' => 'Lund']]), 'Nested.Address.PostalCode is missing.'],
            'an object field extra' => [Nested::class, self::nested(['Lines' => [['Sku' => 'A', 'Qty' => 1, 'Note' => 'x']]]), 'Nested.Lines[0].Note is a column Line does not have.'],
            'a vector of other dimensions' => [Nested::class, self::nested(['Embedding' => new Vector([1.0, 2.0])]), 'Nested.Embedding has 2 dimensions, not the 3 of its VECTOR.'],
            'a pinned reference of another key' => [Pins::class, self::pins(['Pin' => new PinnedReference('7', 1)]), 'Pins.Pin.key is a string, not an INT64.'],
            'a value where a pinned reference is' => [Pins::class, self::pins(['Pin' => 7]), 'Pins.Pin is an int, not a pinned reference.'],
            'a subtype no class names' => [Vehicle::class, self::row(['_type' => 'Plane'] + $car, []), "Vehicle._type is 'Plane', which names no subtype of Vehicle."],
            "another subtype's row" => [Car::class, self::row(['_type' => 'Bike'] + $car, ['Gears' => 3]), "Car._type is 'Bike', not the subtype 'Car' that Car holds."],
            'a subtype field missing' => [Vehicle::class, self::row($car, []), 'Car.Doors is missing.'],
            'a subtype field extra' => [Vehicle::class, self::row($car, ['Doors' => 2, 'Wings' => 2]), 'Car.Wings is a column Car does not have.'],
            'subtype fields a model has no place for' => [Line::class, self::row(['Sku' => 'A-1', 'Qty' => 1], ['Doors' => 2]), 'Line.Doors is a column Line does not have.'],
            'no subtype fields' => [Car::class, self::row($car), 'Car.Doors is missing.'],
            // The discriminator is the column of exactly its name, else the first of it by MQL's comparison, and it is
            // refused first; then every name, the row's columns and then its extension's, before a field missing.
            'a discriminator of another case before the exact one' => [Vehicle::class, self::row(['_TYPE' => 'Plane'] + $car, ['Doors' => 2]), 'Car._type names the field _TYPE names.'],
            "another subtype's row holding a column the class lacks" => [Car::class, self::row(['_type' => 'Bike'] + $car + ['Extra' => 1], ['Gears' => 3]), "Car._type is 'Bike', not the subtype 'Car' that Car holds."],
            "a subtype's row without its discriminator" => [Car::class, self::row(array_diff_key($car, ['_type' => true]) + ['Extra' => 1], ['Doors' => 2]), 'Car._type is missing.'],
            'an extension column the class lacks before a missing column' => [Vehicle::class, self::row(array_diff_key($car, ['Label' => true]), ['Doors' => 2, 'Wings' => 2]), 'Car.Wings is a column Car does not have.'],
        ];
    }

    /**
     * @return array<string, array{class-string, array<string, mixed>, string}>
     */
    public static function anotherShapedValue(): array
    {
        return [
            'a discriminator of another case before the exact one' => [Cell::class, ['Kind' => 'oak', '_TYPE' => 'nope', '_type' => 'Door', 'Width' => 1], 'Cell._type names the field _TYPE names.'],
            "another subtype's value holding a field the class lacks" => [Door::class, ['Kind' => 'oak', '_type' => 'Wall', 'Height' => 1], "Door._type is 'Wall', not the subtype 'Door' that Door holds."],
            "a subtype's value without its discriminator" => [Door::class, ['Kind' => 'oak', 'Height' => 1], 'Door._type is missing.'],
            'a discriminator that is no STRING' => [Door::class, ['Kind' => 'oak', '_type' => 7, 'Height' => 1], "Door._type is an int, not the subtype 'Door' that Door holds."],
        ];
    }

    /**
     * @param class-string         $class
     * @param array<string, mixed> $value
     */
    #[DataProvider('anotherShapedValue')]
    public function testAnObjectValueOfAnotherShapeIsRefused(string $class, array $value, string $message): void
    {
        try {
            Decoder::of($class)->fromArray($value);
            self::fail('A value of another shape decoded.');
        } catch (ShapeException $refused) {
            self::assertSame($message, $refused->getMessage());
            self::assertStringStartsWith($refused->path . ' ', $message);
        }
    }

    /**
     * @param class-string $class
     */
    #[DataProvider('anotherShape')]
    public function testARowOfAnotherShapeIsRefused(string $class, Row $row, string $message): void
    {
        try {
            Decoder::of($class)->fromRow($row);
            self::fail('A row of another shape decoded.');
        } catch (ShapeException $refused) {
            self::assertSame($message, $refused->getMessage());
            self::assertStringStartsWith($refused->path . ' ', $message);
        }
    }

    public function testAnEnumValueDecodesIntoItsMemberAndOneNoMemberNamesIsRefused(): void
    {
        $model = new class (Color::Red, null, []) {
            /**
             * @param list<Color> $colors
             */
            public function __construct(
                public Color $color,
                public ?Kind $kind,
                #[Field(of: Color::class, array: 1)]
                public array $colors,
            ) {}
        };
        $decoder = Decoder::of($model::class);
        $decoded = $decoder->fromArray(['Color' => 2, 'Kind' => Uuid::parse('6ba7b810-9dad-11d1-80b4-00c04fd430c8'), 'Colors' => [1, 2]]);
        self::assertSame([Color::Green, Kind::Invoice, [Color::Red, Color::Green]], [$decoded->color, $decoded->kind, $decoded->colors]);
        foreach ([
            [['Color' => 9, 'Kind' => null, 'Colors' => []], 'Color is 9, which no member of Color names.'],
            [['Color' => 1, 'Kind' => Uuid::nil(), 'Colors' => []], 'Kind is 00000000-0000-0000-0000-000000000000, which no member of Kind names.'],
            [['Color' => 1, 'Kind' => 'card', 'Colors' => []], 'Kind is a string, not a GUID.'],
            [['Color' => 1, 'Kind' => null, 'Colors' => [3]], 'Colors[0] is 3, which no member of Color names.'],
        ] as [$value, $message]) {
            try {
                $decoder->fromArray($value);
                self::fail('An enum value no member names decoded.');
            } catch (ShapeException $refused) {
                self::assertStringEndsWith('.' . $message, $refused->getMessage());
            }
        }
    }

    public function testMetaDecodesTheEngineManagedColumn(): void
    {
        $meta = Decoder::of(Meta::class)->fromArray(self::meta());
        self::assertSame([3, false, 1, null], [$meta->revision, $meta->sealed, $meta->schemaVersion, $meta->validFrom]);
    }

    /**
     * Each model no row can fill and the end of the message refusing it: a model is refused for its own fields, its
     * fields' models', its elements' and its subtypes' classes alike.
     *
     * @return array<string, array{class-string, non-empty-string}>
     */
    public static function malformedModels(): array
    {
        return [
            'an array without its element' => [(new class ([]) {
                /** @param list<int> $values */
                public function __construct(public array $values) {}
            })::class, ' is a PHP array: an OBJECT kept as its array, given type: MqlType::OBJECT, or an ARRAY, given its levels.'],
            'a type of another PHP type' => [(new class (1) {
                public function __construct(#[Field(type: MqlType::DECIMAL)] public int $value) {}
            })::class, ' is a int, which holds no DECIMAL.'],
            'an untyped parameter' => [(new class (1) {
                public function __construct(public mixed $value) {}
            })::class, ' declares no single type, with or without null, which every field does.'],
            'a union' => [(new class (1) {
                public function __construct(public int|string $value) {}
            })::class, ' declares no single type, with or without null, which every field does.'],
            'two fields of one name as MQL compares names' => [Twice::class, 'Twice holds the field SKU twice.'],
            "an object's model holding a field twice" => [(new class (null) {
                public function __construct(public ?Twice $inner) {}
            })::class, 'Twice holds the field SKU twice.'],
            "an array's element model holding a field twice" => [(new class (null) {
                /** @param list<Twice>|null $inners */
                public function __construct(#[Field(of: Twice::class, array: 1)] public ?array $inners) {}
            })::class, 'Twice holds the field SKU twice.'],
            "a subtype's own field of the name of one every subtype has" => [Charge::class, 'TwiceCharge holds the field SKU twice.'],
            "a polymorphic object's subtype holding a field twice" => [(new class (null) {
                public function __construct(public ?Charge $charge) {}
            })::class, 'TwiceCharge holds the field SKU twice.'],
        ];
    }

    /**
     * @param class-string     $model
     * @param non-empty-string $ending
     */
    #[DataProvider('malformedModels')]
    public function testAModelNoRowCanFillIsRefusedWhenItsDecoderIsMade(string $model, string $ending): void
    {
        // Refused again when asked again: a model refused for a model it holds keeps no decoder.
        for ($attempt = 1; $attempt <= 2; $attempt++) {
            try {
                Decoder::of($model);
                self::fail('A model no row can fill got a decoder, attempt ' . $attempt . '.');
            } catch (\LogicException $refused) {
                self::assertStringEndsWith($ending, $refused->getMessage());
            }
        }
    }

    public function testAModelThatNestsItselfDecodes(): void
    {
        $tree = Decoder::of(Tree::class)->fromArray([
            '_type' => 'branch',
            'Children' => [['_type' => 'leaf', 'Label' => 'a'], ['_type' => 'branch', 'Children' => [], 'First' => null]],
            'First' => ['_type' => 'branch', 'Children' => [['_type' => 'leaf', 'Label' => 'b']], 'First' => null],
        ]);
        self::assertEquals(
            new Branch('branch', [new Leaf('leaf', 'a'), new Branch('branch', [], null)], new Branch('branch', [new Leaf('leaf', 'b')], null)),
            $tree,
        );
    }

    public function testRowsDecodeIntoAModelAsTheyStream(): void
    {
        $connection = $this->connect();
        $ids = [];
        foreach ($connection->query('FROM [Kit].[Ids]')->as(Ids::class) as $model) {
            $ids[] = $model->id;
        }
        self::assertSame([1, 2, 3], $ids);
        try {
            iterator_to_array($connection->query('FROM [Kit].[Ids]')->as(Line::class));
            self::fail('A row of another shape decoded.');
        } catch (ShapeException $refused) {
            self::assertSame('Line.Id is a column Line does not have.', $refused->getMessage());
        }
        // The refused rows' answer was read to its end, so the connection runs the next statement.
        self::assertCount(3, $connection->query('FROM [Kit].[Ids]')->toList());
        $connection->close();
    }

    /**
     * A row of `Scalars` with every column NULL but `Id` and those given.
     *
     * @param array<string, mixed> $values
     */
    private static function scalars(array $values): Row
    {
        $columns = ['Id' => 1];
        foreach (['I8', 'I16', 'I64', 'F32', 'F64', 'Dec', 'Flag', 'Uid', 'At', 'Day', 'Time', 'Text', 'Data'] as $name) {
            $columns[$name] = $values[$name] ?? null;
        }
        return self::row($columns);
    }

    /**
     * A row of `Nested` with every column NULL but `Id` and those given.
     *
     * @param array<string, mixed> $values
     */
    private static function nested(array $values): Row
    {
        $columns = ['Id' => 1];
        foreach (['Address', 'Scores', 'Tags', 'Blobs', 'Lines', 'Matrix', 'Embedding'] as $name) {
            $columns[$name] = $values[$name] ?? null;
        }
        return self::row($columns);
    }

    /**
     * A row of `Pins` with every nullable column NULL and those given.
     *
     * @param array<string, mixed> $values
     */
    private static function pins(array $values): Row
    {
        return self::row(['Id' => Uuid::nil(), 'CustomerId' => null, 'Pin' => $values['Pin'] ?? null, 'Pins' => null, 'Total' => Decimal::of(1)]);
    }
}
