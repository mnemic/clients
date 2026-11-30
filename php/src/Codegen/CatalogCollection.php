<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Codegen;

use Mnemic\Codegen\Internal\Members;

/**
 * One row of `[Mnemic].[Collections]`: a collection's name as MQL writes it, its primary key, whether it is temporal,
 * its discriminator and subtypes, and its fields.
 */
final readonly class CatalogCollection
{
    public const array KEYS = ['Name', 'PrimaryKey', 'IsTemporal', 'Discriminator', 'SubTypes', 'Fields'];

    /**
     * @param list<string>       $subTypes
     * @param list<CatalogField> $fields
     */
    public function __construct(
        public string $name,
        public string $primaryKey,
        public bool $isTemporal,
        public ?string $discriminator,
        public array $subTypes,
        public array $fields,
    ) {}

    /**
     * @param array<array-key, mixed> $entry
     */
    public static function fromArray(array $entry, bool $saved): self
    {
        $read = new Members($entry, 'A collection', $saved ? self::KEYS : null);
        $name = $read->string('Name');
        $read = new Members($entry, $name, $saved ? self::KEYS : null);
        return new self(
            $name,
            $read->string('PrimaryKey'),
            $read->bool('IsTemporal'),
            $read->optionalString('Discriminator'),
            $read->strings('SubTypes'),
            array_map(static fn(array $field): CatalogField => CatalogField::fromArray($field, $name, $saved), $read->entries('Fields')),
        );
    }

    /** @return array<string, mixed> */
    public function toArray(): array
    {
        return [
            'Name' => $this->name,
            'PrimaryKey' => $this->primaryKey,
            'IsTemporal' => $this->isTemporal,
            'Discriminator' => $this->discriminator,
            'SubTypes' => $this->subTypes,
            'Fields' => array_map(static fn(CatalogField $field): array => $field->toArray(), $this->fields),
        ];
    }
}
