<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Codegen;

use Mnemic\Codegen\Internal\Members;
use Mnemic\Connection;
use Mnemic\Exception\MnemicException;

/**
 * A database's catalog as the generator reads it: the server's release, the database and its schema level, and the
 * rows of `[Mnemic].[Collections]`, `[Mnemic].[Enums]` and `[Mnemic].[Types]` it generates from, each list sorted by the
 * code points of the entries' names.
 *
 * Its JSON form, `toJson` and `fromJson`, is the one every Mnemic client's generator saves and reads, keyed by the
 * system collections' own column names: it holds only the columns generating reads and none of the identities that
 * differ between two databases of one schema, so a saved catalog generates what the server it came from does.
 */
final readonly class Catalog
{
    public const array KEYS = ['serverVersion', 'database', 'schemaLevel', 'collections', 'enums', 'types'];

    public const string COLLECTIONS_QUERY = 'FROM [Mnemic].[Collections] ORDER BY [Name] SELECT [Name], [PrimaryKey], [IsTemporal], [Discriminator], [SubTypes], [Fields]';
    public const string ENUMS_QUERY = 'FROM [Mnemic].[Enums] ORDER BY [Name] SELECT [Name], [UnderlyingType], [Values]';
    public const string TYPES_QUERY = 'FROM [Mnemic].[Types] ORDER BY [Name] SELECT [Name], [Fields]';

    /** How many times the catalog is read while a migration moves the schema level meanwhile. */
    private const int ATTEMPTS = 3;

    /** @var list<CatalogCollection> */
    public array $collections;
    /** @var list<CatalogEnum> */
    public array $enums;
    /** @var list<CatalogType> */
    public array $types;

    /**
     * @param list<CatalogCollection> $collections
     * @param list<CatalogEnum>       $enums
     * @param list<CatalogType>       $types
     */
    public function __construct(
        public string $serverVersion,
        public string $database,
        public int $schemaLevel,
        array $collections,
        array $enums,
        array $types,
    ) {
        usort($collections, static fn(CatalogCollection $a, CatalogCollection $b): int => strcmp($a->name, $b->name));
        usort($enums, static fn(CatalogEnum $a, CatalogEnum $b): int => strcmp($a->name, $b->name));
        usort($types, static fn(CatalogType $a, CatalogType $b): int => strcmp($a->name, $b->name));
        $this->collections = $collections;
        $this->enums = $enums;
        $this->types = $types;
    }

    /**
     * The catalog of the database a connection is bound to, read only through MQL: the three system collections one
     * after another, read again, up to three times, when a migration raised the schema level meanwhile.
     *
     * @throws MnemicException
     */
    public static function read(Connection $connection): self
    {
        for ($attempt = 0; $attempt < self::ATTEMPTS; $attempt++) {
            $level = $connection->schemaLevel();
            $collections = [];
            foreach ($connection->query(self::COLLECTIONS_QUERY) as $row) {
                $collections[] = CatalogCollection::fromArray($row->toArray(), false);
            }
            $enums = [];
            foreach ($connection->query(self::ENUMS_QUERY) as $row) {
                $enums[] = CatalogEnum::fromArray($row->toArray(), false);
            }
            $types = [];
            foreach ($connection->query(self::TYPES_QUERY) as $row) {
                $types[] = CatalogType::fromArray($row->toArray(), false);
            }
            if ($connection->schemaLevel() === $level) {
                return new self($connection->serverVersion() ?? '', $connection->database(), $level, $collections, $enums, $types);
            }
        }
        throw new CodegenException('The catalog kept changing while it was read: run the generator again once migrations end.');
    }

    /**
     * A catalog saved as JSON, refusing a member it does not know and one it lacks.
     *
     * @throws CodegenException
     */
    public static function fromJson(string $json): self
    {
        try {
            $data = json_decode($json, true, 512, \JSON_THROW_ON_ERROR | \JSON_BIGINT_AS_STRING);
        } catch (\JsonException $error) {
            throw new CodegenException('The saved catalog is no JSON: ' . $error->getMessage(), 0, $error);
        }
        if (!\is_array($data) || (array_is_list($data) && $data !== [])) {
            throw new CodegenException('The saved catalog is no JSON object.');
        }
        return self::fromArray($data);
    }

    /**
     * A catalog of the JSON form's members.
     *
     * @param array<array-key, mixed> $data
     *
     * @throws CodegenException
     */
    public static function fromArray(array $data): self
    {
        $read = new Members($data, 'The saved catalog', self::KEYS);
        return new self(
            $read->string('serverVersion'),
            $read->string('database'),
            $read->int('schemaLevel'),
            array_map(static fn(array $entry): CatalogCollection => CatalogCollection::fromArray($entry, true), $read->entries('collections')),
            array_map(static fn(array $entry): CatalogEnum => CatalogEnum::fromArray($entry, true), $read->entries('enums')),
            array_map(static fn(array $entry): CatalogType => CatalogType::fromArray($entry, true), $read->entries('types')),
        );
    }

    /** @return array<string, mixed> */
    public function toArray(): array
    {
        return [
            'serverVersion' => $this->serverVersion,
            'database' => $this->database,
            'schemaLevel' => $this->schemaLevel,
            'collections' => array_map(static fn(CatalogCollection $entry): array => $entry->toArray(), $this->collections),
            'enums' => array_map(static fn(CatalogEnum $entry): array => $entry->toArray(), $this->enums),
            'types' => array_map(static fn(CatalogType $entry): array => $entry->toArray(), $this->types),
        ];
    }

    /**
     * The catalog as the JSON every Mnemic client's generator saves, byte for byte: indented by two spaces, no
     * character beyond ASCII escaped, and a line feed at the end.
     */
    public function toJson(): string
    {
        $json = json_encode($this->toArray(), \JSON_PRETTY_PRINT | \JSON_UNESCAPED_SLASHES | \JSON_UNESCAPED_UNICODE | \JSON_UNESCAPED_LINE_TERMINATORS | \JSON_THROW_ON_ERROR);
        $halved = preg_replace_callback('/^( +)/m', static fn(array $indent): string => substr($indent[1], 0, intdiv(\strlen($indent[1]), 2)), $json);
        return ($halved ?? $json) . "\n";
    }
}
