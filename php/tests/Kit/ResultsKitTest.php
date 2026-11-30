<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Kit;

use Mnemic\Exception\ProtocolException;
use Mnemic\Protocol\Event\RowReceived;
use Mnemic\Protocol\Event\SchemaReceived;
use Mnemic\Protocol\ResultEnd;
use Mnemic\Protocol\RowDecoder;
use Mnemic\Protocol\Schema\SchemaDecoder;
use Mnemic\Tests\Support\Harness;
use Mnemic\Tests\Support\Kit;
use Mnemic\Tests\Support\KitFrames;
use Mnemic\Tests\Support\KitResults;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;

/**
 * Every case of the kit's `results.json`, offline: the schema decodes to the expected schema, each row to the expected
 * row, a polymorphic row's envelope to its extension fields, and the whole answer through a connection to its end;
 * and every malformed schema and row is refused.
 */
final class ResultsKitTest extends TestCase
{
    /**
     * @return array<string, array{array<string, mixed>}>
     */
    public static function cases(): array
    {
        return Kit::cases('results.json', 'cases');
    }

    /**
     * @return array<string, array{array<string, mixed>}>
     */
    public static function malformed(): array
    {
        return Kit::cases('results.json', 'malformed');
    }

    /**
     * @param array<string, mixed> $case
     */
    #[DataProvider('cases')]
    public function testTheSchemaDecodesToTheExpectedSchema(array $case): void
    {
        $schema = SchemaDecoder::decode(Kit::bytes($case['schema']));
        $expected = Kit::object(Kit::object($case['expected'])['schema']);
        self::assertSame(KitResults::sorted($expected), KitResults::sorted(KitResults::schemaJson($schema)));
    }

    /**
     * @param array<string, mixed> $case
     */
    #[DataProvider('cases')]
    public function testTheRowsDecodeToTheExpectedRows(array $case): void
    {
        $schema = SchemaDecoder::decode(Kit::bytes($case['schema']));
        $decoder = new RowDecoder($schema);
        $rows = array_map(static fn(mixed $document) => $decoder->decode(Kit::bytes($document)), Kit::list($case['rows']));
        $expected = Kit::object($case['expected']);
        $wanted = KitResults::expectedRows($schema, Kit::list($expected['rows']));
        self::assertCount(\count($wanted), $rows);
        foreach ($rows as $index => $row) {
            self::assertTrue(Kit::same($wanted[$index], $row->toArray()), Kit::show($row->toArray()) . ' is not ' . Kit::show($wanted[$index]));
        }
        if (\array_key_exists('extensions', $expected)) {
            $extensions = KitResults::expectedExtensions($schema, Kit::list($expected['extensions']));
            foreach ($rows as $index => $row) {
                self::assertTrue(Kit::same($extensions[$index], $row->extension), Kit::show($row->extension));
            }
        } else {
            foreach ($rows as $row) {
                self::assertNull($row->extension);
            }
        }
    }

    /**
     * @param array<string, mixed> $case
     */
    #[DataProvider('cases')]
    public function testTheAnswerStreamsThroughAConnection(array $case): void
    {
        $harness = new Harness();
        $harness->connected('Kit');
        $requestId = $harness->core->execute(Kit::string($case['mql']), [], KitFrames::options(Kit::object($case['options'])));
        $harness->written();
        $end = Kit::object($case['end']);
        $frames = [Harness::resultSchema($requestId, Kit::bytes($case['schema']))];
        foreach (Kit::list($case['rows']) as $document) {
            $frames[] = Harness::row($requestId, Kit::bytes($document));
        }
        $frames[] = Harness::resultEnd($requestId, outcome: $end['statementOutcome'] === true ? 1 : 0, total: Kit::int64($end['totalCount']));
        $events = $harness->server(...$frames);
        self::assertInstanceOf(SchemaReceived::class, $events[0]);
        self::assertCount(\count(Kit::list($case['rows'])), array_filter($events, static fn(object $event): bool => $event instanceof RowReceived));
        $last = $events[\count($events) - 1];
        self::assertInstanceOf(ResultEnd::class, $last);
        self::assertSame(Kit::int64($end['totalCount']), $last->totalCount);
        self::assertSame($end['statementOutcome'], $last->statementOutcome);
        self::assertSame(0, $harness->core->pendingRequests());
    }

    /**
     * @param array<string, mixed> $entry
     */
    #[DataProvider('malformed')]
    public function testTheDecodersRefuseAMalformedResult(array $entry): void
    {
        $rows = Kit::list($entry['rows']);
        if ($rows === []) {
            $this->expectException(ProtocolException::class);
            SchemaDecoder::decode(Kit::bytes($entry['schema']));
            return;
        }
        $decoder = new RowDecoder(SchemaDecoder::decode(Kit::bytes($entry['schema'])));
        self::assertCount(1, $rows);
        $this->expectException(ProtocolException::class);
        $decoder->decode(Kit::bytes($rows[0]));
    }
}
