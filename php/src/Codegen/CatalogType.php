<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Codegen;

use Mnemic\Codegen\Internal\Members;

/**
 * One row of `[Mnemic].[Types]`: a named composite type's name as MQL writes it and every field a value of it holds,
 * those it inherits first.
 */
final readonly class CatalogType
{
    public const array KEYS = ['Name', 'Fields'];

    /**
     * @param list<CatalogField> $fields
     */
    public function __construct(
        public string $name,
        public array $fields,
    ) {}

    /**
     * @param array<array-key, mixed> $entry
     */
    public static function fromArray(array $entry, bool $saved): self
    {
        $read = new Members($entry, 'A named type', $saved ? self::KEYS : null);
        $name = $read->string('Name');
        $read = new Members($entry, $name, $saved ? self::KEYS : null);
        return new self($name, array_map(static fn(array $field): CatalogField => CatalogField::fromArray($field, $name, $saved), $read->entries('Fields')));
    }

    /** @return array<string, mixed> */
    public function toArray(): array
    {
        return ['Name' => $this->name, 'Fields' => array_map(static fn(CatalogField $field): array => $field->toArray(), $this->fields)];
    }
}
