<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\Exception\ShapeException;
use Mnemic\Model\Collection;
use Mnemic\Model\Decoder;
use Mnemic\Protocol\Row;
use Mnemic\Protocol\RowDecoder;
use Mnemic\Protocol\Schema\SchemaDecoder;
use Mnemic\Tests\Golden\Big;
use Mnemic\Tests\Golden\BillingKind;
use Mnemic\Tests\Golden\BillingStatus;
use Mnemic\Tests\Golden\Collections;
use Mnemic\Tests\Golden\KitCatalog;
use Mnemic\Tests\Golden\KitColor;
use Mnemic\Tests\Golden\KitCustomers;
use Mnemic\Tests\Golden\KitFleet;
use Mnemic\Tests\Golden\KitFleetTrailer;
use Mnemic\Tests\Golden\KitFleetTruck;
use Mnemic\Tests\Golden\KitGridsCells;
use Mnemic\Tests\Golden\KitGridsCellsDoor;
use Mnemic\Tests\Golden\KitGridsCellsWall;
use Mnemic\Tests\Golden\KitMoney;
use Mnemic\Tests\Golden\KitOrders;
use Mnemic\Tests\Golden\KitScalars;
use Mnemic\Tests\Golden\KitVehicles;
use Mnemic\Tests\Golden\KitVehiclesBike;
use Mnemic\Tests\Golden\KitVehiclesCar;
use Mnemic\Tests\Golden\KitVehiclesFields;
use Mnemic\Tests\Golden\String2;
use Mnemic\Tests\Support\Kit;
use Mnemic\Uuid;
use PHPUnit\Framework\TestCase;

/**
 * The golden tree loaded by its namespace and its classes decoding the rows of the kit's `results.json` whose
 * collections the recorded catalog holds: a polymorphic collection's rows as the class of their subtype, a subtype's
 * fields holding their defaults in a row written before they were declared, an array of arrays of polymorphic objects,
 * a named type and an enum; and a row of another shape refused, a projection without `Meta`, an enum value no member
 * names and a subtype no class names among them.
 */
final class GoldenTest extends TestCase
{
    /**
     * The rows of the kit's result case `$name`, as the client hands them over.
     *
     * @return list<Row>
     */
    private static function rows(string $name): array
    {
        foreach (Kit::cases('results.json', 'cases') as [$case]) {
            if ($case['name'] === $name) {
                $decoder = new RowDecoder(SchemaDecoder::decode(Kit::bytes($case['schema'])));
                return array_map(static fn(mixed $row): Row => $decoder->decode(Kit::bytes($row)), Kit::list($case['rows']));
            }
        }
        throw new \LogicException('The kit has no result case ' . $name . '.');
    }

    public function testAPolymorphicCollectionsRowsDecodeAsTheClassOfTheirSubtype(): void
    {
        [$car, $bike] = array_map(Decoder::of(KitVehicles::class)->fromRow(...), self::rows("a polymorphic collection's rows"));
        self::assertInstanceOf(KitVehiclesCar::class, $car);
        self::assertSame([1, 'roadster', 2, 'Car'], [$car->id, $car->label, $car->doors, $car->type]);
        self::assertSame([1, null, 1], [$car->meta->revision, $car->meta->validFrom, $car->meta->schemaVersion]);
        self::assertGreaterThan(0, $car->envelope->length(), 'the Envelope is never NULL');
        self::assertInstanceOf(KitVehiclesBike::class, $bike);
        self::assertSame([21, 'Bike'], [$bike->gears, $bike->type]);
        $vehicles = Collection::of(KitVehicles::class);
        self::assertSame(['[Kit].[Vehicles]', 'Id', '_type', false], [$vehicles->name, $vehicles->primaryKey, $vehicles->discriminator, $vehicles->temporal]);
        self::assertSame('FROM [Kit].[Vehicles] WHERE [Doors] > 1', $vehicles->from('WHERE ' . KitVehiclesFields::DOORS . ' > 1'));
        self::assertTrue(Collection::of(KitCustomers::class)->temporal);
        self::assertContains(KitVehicles::class, Collections::ALL);
    }

    public function testASubtypesFieldsHoldTheirDefaultsInARowWrittenBeforeTheyWereDeclared(): void
    {
        [$truck, $trailer] = array_map(Decoder::of(KitFleet::class)->fromRow(...), self::rows('subtype fields added after the rows were written'));
        self::assertInstanceOf(KitFleetTruck::class, $truck);
        // A NOT NULL field a subtype gained is no nullable property: every stored value took its default.
        self::assertSame([3, 40, null], [$truck->axles, $truck->payload, $truck->note]);
        self::assertInstanceOf(KitFleetTrailer::class, $trailer);
        self::assertSame(12, $trailer->length);
    }

    public function testNestedValuesDecodeAsTheirGeneratedClasses(): void
    {
        [$grid] = self::rows('an array of arrays of polymorphic objects');
        $cells = Kit::list($grid->get('Cells'));
        $decoder = Decoder::of(KitGridsCells::class);
        $decoded = array_map(static fn(mixed $row): array => array_map(static fn(mixed $cell): KitGridsCells => $decoder->fromArray(Kit::object($cell)), Kit::list($row)), $cells);
        self::assertEquals([[new KitGridsCellsWall('brick', 'Wall', 3), new KitGridsCellsDoor('oak', 'Door', 2)], []], $decoded);
        [$catalog] = self::rows('a default, computed columns, an enum and a named type with its checks');
        self::assertSame(KitColor::Green, KitColor::from(Kit::int($catalog->get('Color'))));
        $price = Decoder::of(KitMoney::class)->fromArray(Kit::object($catalog->get('Price')));
        self::assertSame(['9.50', 'SEK'], [(string) $price->amount, $price->currency]);
        // A named type called `[String]` is a class of its own, String2, beside the STRING a bare keyword names.
        [$keywords] = self::rows('type keywords beside types named with their letters, which only a bracketed name names');
        self::assertEquals(new String2(7), Decoder::of(String2::class)->fromArray(Kit::object($keywords->get('Named'))));
    }

    public function testEnumsHoldTheirMembersValues(): void
    {
        self::assertSame([BillingStatus::ItsRefunded, 9_007_199_254_740_993, -1], [BillingStatus::from(3), Big::Huge->value, Big::Minus->value]);
        self::assertTrue(BillingKind::Card->uuid()->equals(Uuid::parse('550e8400-e29b-41d4-a716-446655440000')));
        self::assertSame(BillingKind::Invoice, BillingKind::tryFrom('6ba7b810-9dad-11d1-80b4-00c04fd430c8'));
    }

    public function testARowOfAnotherShapeIsRefused(): void
    {
        foreach ([
            [KitCatalog::class, 'a default, computed columns, an enum and a named type with its checks', 'KitCatalog.Meta is missing.'],
            [KitScalars::class, 'every scalar type, present and null', 'KitScalars.Meta is missing.'],
            [KitOrders::class, 'a reference, a pinned reference and an array of them', 'KitOrders.Groups is missing.'],
        ] as [$class, $case, $message]) {
            try {
                Decoder::of($class)->fromRow(self::rows($case)[0]);
                self::fail('A projection decoded as its collection\'s row.');
            } catch (ShapeException $refused) {
                self::assertSame($message, $refused->getMessage());
            }
        }
        [$car] = self::rows("a polymorphic collection's rows");
        $plane = new Row(['Plane', ...\array_slice($car->values(), 1)], $car->names(), array_flip($car->names()), $car->extension);
        try {
            Decoder::of(KitVehicles::class)->fromRow($plane);
            self::fail('A row of a subtype no class names decoded.');
        } catch (ShapeException $refused) {
            self::assertSame("KitVehicles._type is 'Plane', which names no subtype of KitVehicles.", $refused->getMessage());
        }
        try {
            Decoder::of(KitColor::class);
            self::fail('An enum decoded as a model.');
        } catch (\LogicException) {
            self::assertNull(KitColor::tryFrom(9), 'a value no member names');
        }
    }
}
