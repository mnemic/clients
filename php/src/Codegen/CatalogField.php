<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Codegen;

use Mnemic\Codegen\Internal\Members;

/**
 * One entry of a collection's or a named type's `Fields`, as `[Mnemic].[Collections]` and `[Mnemic].[Types]` list it:
 * a field, or a nested, element or subtype field after the field it belongs to, by the system collections' own columns.
 */
final readonly class CatalogField
{
    /** The columns of an entry, in the order the saved catalog writes them. */
    public const array KEYS = [
        'FieldPath', 'SubType', 'FieldName', 'FieldType', 'IsNullable', 'IsPrimaryKey', 'EnumName', 'TypeName',
        'ArrayElementType', 'ArrayDimensions', 'VectorDimensions', 'IsPolymorphic', 'DiscriminatorFieldName', 'SubTypes',
        'ReferencedCollection', 'IsPinned', 'IsComputed', 'IsStoredComputed', 'DefaultValue',
    ];

    /**
     * @param list<string> $subTypes
     */
    public function __construct(
        public string $fieldPath,
        public ?string $subType,
        public string $fieldName,
        public string $fieldType,
        public bool $isNullable,
        public bool $isPrimaryKey,
        public ?string $enumName,
        public ?string $typeName,
        public ?string $arrayElementType,
        public ?int $arrayDimensions,
        public ?int $vectorDimensions,
        public bool $isPolymorphic,
        public ?string $discriminatorFieldName,
        public array $subTypes,
        public ?string $referencedCollection,
        public bool $isPinned,
        public bool $isComputed,
        public bool $isStoredComputed,
        public ?string $defaultValue,
    ) {}

    /**
     * An entry of the saved catalog, or of the row the server sent, by its columns; columns the generator does not
     * read are left out of a row, and a saved entry holds exactly the columns above.
     *
     * @param array<array-key, mixed> $entry
     */
    public static function fromArray(array $entry, string $owner, bool $saved): self
    {
        $read = new Members($entry, $owner . ': a field', $saved ? self::KEYS : null);
        $path = $read->string('FieldPath');
        $read = new Members($entry, $owner . ': the field ' . $path, $saved ? self::KEYS : null);
        return new self(
            $path,
            $read->optionalString('SubType'),
            $read->string('FieldName'),
            $read->string('FieldType'),
            $read->bool('IsNullable'),
            $read->bool('IsPrimaryKey'),
            $read->optionalString('EnumName'),
            $read->optionalString('TypeName'),
            $read->optionalString('ArrayElementType'),
            $read->optionalInt('ArrayDimensions'),
            $read->optionalInt('VectorDimensions'),
            $read->bool('IsPolymorphic'),
            $read->optionalString('DiscriminatorFieldName'),
            $read->strings('SubTypes'),
            $read->optionalString('ReferencedCollection'),
            $read->bool('IsPinned'),
            $read->bool('IsComputed'),
            $read->bool('IsStoredComputed'),
            $read->optionalString('DefaultValue'),
        );
    }

    /**
     * The entry as the saved catalog writes it.
     *
     * @return array<string, mixed>
     */
    public function toArray(): array
    {
        return [
            'FieldPath' => $this->fieldPath,
            'SubType' => $this->subType,
            'FieldName' => $this->fieldName,
            'FieldType' => $this->fieldType,
            'IsNullable' => $this->isNullable,
            'IsPrimaryKey' => $this->isPrimaryKey,
            'EnumName' => $this->enumName,
            'TypeName' => $this->typeName,
            'ArrayElementType' => $this->arrayElementType,
            'ArrayDimensions' => $this->arrayDimensions,
            'VectorDimensions' => $this->vectorDimensions,
            'IsPolymorphic' => $this->isPolymorphic,
            'DiscriminatorFieldName' => $this->discriminatorFieldName,
            'SubTypes' => $this->subTypes,
            'ReferencedCollection' => $this->referencedCollection,
            'IsPinned' => $this->isPinned,
            'IsComputed' => $this->isComputed,
            'IsStoredComputed' => $this->isStoredComputed,
            'DefaultValue' => $this->defaultValue,
        ];
    }
}
