<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Codegen;

use Mnemic\Codegen\Internal\Members;

/**
 * One row of `[Mnemic].[Enums]`: an enum's name as MQL writes it, its underlying type and its members.
 */
final readonly class CatalogEnum
{
    public const array KEYS = ['Name', 'UnderlyingType', 'Values'];

    /**
     * @param list<CatalogEnumValue> $values
     */
    public function __construct(
        public string $name,
        public string $underlyingType,
        public array $values,
    ) {}

    /**
     * @param array<array-key, mixed> $entry
     */
    public static function fromArray(array $entry, bool $saved): self
    {
        $read = new Members($entry, 'An enum', $saved ? self::KEYS : null);
        $name = $read->string('Name');
        $read = new Members($entry, $name, $saved ? self::KEYS : null);
        return new self(
            $name,
            $read->string('UnderlyingType'),
            array_map(static fn(array $value): CatalogEnumValue => CatalogEnumValue::fromArray($value, $name, $saved), $read->entries('Values')),
        );
    }

    /** @return array<string, mixed> */
    public function toArray(): array
    {
        return [
            'Name' => $this->name,
            'UnderlyingType' => $this->underlyingType,
            'Values' => array_map(static fn(CatalogEnumValue $value): array => $value->toArray(), $this->values),
        ];
    }
}
