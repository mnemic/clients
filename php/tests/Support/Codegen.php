<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support;

use Mnemic\Codegen\Catalog;

/**
 * The catalogs the code generator is tested on and the golden trees it writes from them: the repository's recorded
 * catalog, `python/tests/data/codegen_catalog.json`, which every client's generator reads and only the Python client's
 * live test records, written to `tests/Golden`; and the Rust generator's catalog of odd names,
 * `rust/codegen/tests/data/odd_names_catalog.json`, which its live test records, written to `tests/OddNames`.
 * `MNEMIC_UPDATE_GOLDEN=1` writes the trees anew.
 */
final class Codegen
{
    public const string GOLDEN_NAMESPACE = 'Mnemic\Tests\Golden';
    public const string ODD_NAMES_NAMESPACE = 'Mnemic\Tests\OddNames';

    private function __construct() {}

    public static function fixturePath(): string
    {
        return \dirname(__DIR__, 3) . '/python/tests/data/codegen_catalog.json';
    }

    public static function oddNamesPath(): string
    {
        return \dirname(__DIR__, 3) . '/rust/codegen/tests/data/odd_names_catalog.json';
    }

    public static function fixture(): Catalog
    {
        return Catalog::fromJson(self::read(self::fixturePath()));
    }

    public static function oddNames(): Catalog
    {
        return Catalog::fromJson(self::read(self::oddNamesPath()));
    }

    public static function goldenFolder(): string
    {
        return \dirname(__DIR__) . '/Golden';
    }

    public static function oddNamesFolder(): string
    {
        return \dirname(__DIR__) . '/OddNames';
    }

    /**
     * The `.php` files of a folder, by name, sorted.
     *
     * @return array<string, string>
     */
    public static function tree(string $folder): array
    {
        $files = [];
        foreach (self::paths($folder) as $path) {
            $files[basename($path)] = self::read($path);
        }
        ksort($files, \SORT_STRING);
        return $files;
    }

    /**
     * Write a tree's files into a folder that holds nothing else.
     *
     * @param array<string, string> $files
     */
    public static function write(string $folder, array $files): void
    {
        if (!is_dir($folder)) {
            mkdir($folder, 0o777, true);
        }
        foreach (self::paths($folder) as $path) {
            unlink($path);
        }
        foreach ($files as $name => $text) {
            file_put_contents($folder . '/' . $name, $text);
        }
    }

    public static function updating(): bool
    {
        return getenv('MNEMIC_UPDATE_GOLDEN') === '1';
    }

    /**
     * The statements that build the recorded catalog on a fresh database: the kit's setup, then the migration of
     * enums, named types, subtypes and odd names that the Python client's live test records the catalog from.
     *
     * @return list<string>
     */
    public static function goldenSetup(): array
    {
        $setup = self::kitSetup();
        $levels = [0];
        foreach ($setup as $statement) {
            if (preg_match('/\ABEGIN MIGRATION (\d+)/', $statement, $match) === 1) {
                $levels[] = (int) $match[1];
            }
        }
        return [
            ...$setup,
            'BEGIN MIGRATION ' . (max($levels) + 1),
            "CREATE ENUM [Billing].[Status] (INT32) VALUES (1 = 'Pending', 2 = 'Paid', 3 = 'It''s refunded')",
            "CREATE ENUM [Big] (INT64) VALUES (9007199254740993 = 'Huge', -1 = 'Minus')",
            "CREATE ENUM [Billing].[Kind] (GUID) VALUES ('550e8400-e29b-41d4-a716-446655440000' = 'Card', '6ba7b810-9dad-11d1-80b4-00c04fd430c8' = 'Invoice')",
            'CREATE TYPE [Billing].[Money] AS ([Amount] DECIMAL NOT NULL, [Currency] STRING NOT NULL) WITH CHECK ([Amount] >= 0)',
            'CREATE TYPE [Billing].[Priced] EXTENDS [Billing].[Money] AS ([Sku] STRING, [Kind] [Billing].[Kind])',
            'CREATE COLLECTION [Billing].[Invoices] WITH SCHEMA ( [Id] GUID PRIMARY KEY, [Status] [Billing].[Status] NOT NULL, [Statuses] ARRAY [Billing].[Status],'
                . ' [Big] [Big], [Total] [Billing].[Money] NOT NULL, [Lines] ARRAY [Billing].[Priced], [Grid] ARRAY ARRAY OBJECT ([X] INT32 NOT NULL),'
                . ' [Part] OBJECT ([Power] INT32) WITH SUBTYPE [solar] ([Efficiency] DECIMAL) WITH SUBTYPE [wind] ([Blades] INT32),'
                . ' [Parts] ARRAY OBJECT ([Power] INT32) WITH SUBTYPE [battery] ([Capacity] INT32 NOT NULL),'
                . " [Doubled] INT64 AS ([Big] * 2), [Note] STRING DEFAULT 'none', [Pins] ARRAY INT64 PINNED REFERENCES [Kit].[Customers],"
                . ' [Customer] INT64 REFERENCES [Kit].[Customers], [Embedding] VECTOR(4), [Day] DATEONLY, [At] TIMEONLY, [Flag] BOOL NOT NULL DEFAULT FALSE)',
            'CREATE COLLECTION [Billing].[Payments] WITH SCHEMA ([Id] INT64 PRIMARY KEY, [Amount] [Billing].[Money] NOT NULL)'
                . ' WITH SUBTYPE [card] ([Last4] STRING NOT NULL) WITH SUBTYPE [invoice] ([DueDays] INT32 NOT NULL, [Kind] [Billing].[Kind])',
            'CREATE COLLECTION [Odd Names].[Line items] WITH SCHEMA ([Id] INT32 PRIMARY KEY, [unit price] DECIMAL, [2nd] STRING)',
            'COMMIT MIGRATION',
        ];
    }

    /**
     * The statements of the kit's `results.json` setup: its collections and their rows.
     *
     * @return list<string>
     */
    public static function kitSetup(): array
    {
        return array_map(static fn(mixed $statement): string => Kit::string($statement), Kit::list(Kit::load('results.json')['setup']));
    }

    /**
     * Rows for the generated models to decode beside those the kit's setup writes.
     *
     * @return list<string>
     */
    public static function goldenRows(): array
    {
        return [
            "INSERT INTO [Billing].[Invoices] ([Id]: '0193f2a1-7b5c-7d13-8e2a-91b7c4d05f13', [Status]: 2, [Statuses]: [1, 3], [Big]: 9007199254740993,"
                . " [Total]: ([Amount]: 12.50, [Currency]: 'SEK'), [Lines]: [([Amount]: 2, [Currency]: 'SEK', [Sku]: 'A-1', [Kind]: '550e8400-e29b-41d4-a716-446655440000')],"
                . ' [Grid]: [[([X]: 1)], []], [Part]: SUBTYPE [wind] ([Power]: 5, [Blades]: 3), [Parts]: [SUBTYPE [battery] ([Power]: 1, [Capacity]: 100)],'
                . " [Pins]: [PIN(7, 1)], [Customer]: 7, [Embedding]: VECTOR[1, 2, 3, 4], [Day]: '2024-02-29', [At]: '12:34:56.7890123')",
            "INSERT INTO [Billing].[Invoices] ([Id]: '0193f2a1-7b5c-7d14-8e2a-91b7c4d05f13', [Status]: 1, [Total]: ([Amount]: 0, [Currency]: 'EUR'))",
            "INSERT INTO [Billing].[Payments] SUBTYPE [card] ([Id]: 1, [Amount]: ([Amount]: 5, [Currency]: 'SEK'), [Last4]: '4242')",
            "INSERT INTO [Billing].[Payments] SUBTYPE [invoice] ([Id]: 2, [Amount]: ([Amount]: 9, [Currency]: 'SEK'), [DueDays]: 30, [Kind]: '6ba7b810-9dad-11d1-80b4-00c04fd430c8')",
            "INSERT INTO [Odd Names].[Line items] ([Id]: 1, [unit price]: 1.5, [2nd]: 'b')",
        ];
    }

    /**
     * A catalog with what differs from one server and run to the next set to what the golden files hold.
     */
    public static function normalized(Catalog $catalog): Catalog
    {
        return new Catalog('1.0.0', 'golden', $catalog->schemaLevel, $catalog->collections, $catalog->enums, $catalog->types);
    }

    /**
     * @return list<string>
     */
    private static function paths(string $folder): array
    {
        $paths = glob($folder . '/*.php');
        return $paths === false ? [] : $paths;
    }

    private static function read(string $path): string
    {
        $text = file_get_contents($path);
        if (!\is_string($text)) {
            throw new \RuntimeException('Cannot read ' . $path . '.');
        }
        return $text;
    }
}
