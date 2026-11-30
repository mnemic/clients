<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Codegen\Internal;

use Mnemic\Codegen\CatalogField;
use Mnemic\Codegen\CodegenException;
use Mnemic\Exception\ValueException;
use Mnemic\MqlType;

/**
 * One field of a collection or a named type with the fields beneath it: an object's fields, or those of an array's
 * innermost object elements, and the fields each subtype of a polymorphic object adds.
 *
 * @internal
 */
final class Node
{
    /** @var list<Node> */
    public array $children = [];
    /** @var array<string, list<Node>> the fields each subtype adds, by its name as the entries spell it */
    public array $extensions = [];

    private function __construct(
        public readonly CatalogField $field,
        public readonly MqlType $type,
        public readonly ?MqlType $elementType,
    ) {}

    /**
     * The top-level fields of a flat `Fields` list, and the fields each collection-level subtype adds: each entry
     * follows its parent, `Address.City` a field of `Address`, `Lines[].Sku` of `Lines`'s object elements and
     * `Groups[][].Name` of `Groups`'s, and an entry with a `SubType` belongs to that subtype.
     *
     * @param list<CatalogField> $fields
     *
     * @return array{list<Node>, array<string, list<Node>>}
     */
    public static function tree(array $fields, string $owner): array
    {
        $top = [];
        $topExtensions = [];
        /** @var array<string, Node> $byPath */
        $byPath = [];
        foreach ($fields as $field) {
            $node = new self($field, self::type($field->fieldType, $owner, $field->fieldPath), $field->arrayElementType === null ? null : self::type($field->arrayElementType, $owner, $field->fieldPath));
            $parent = null;
            if ($field->fieldPath !== $field->fieldName) {
                $suffix = '.' . $field->fieldName;
                if (!str_ends_with($field->fieldPath, $suffix)) {
                    throw new CodegenException(\sprintf('%s: the field path %s does not end with its name %s.', $owner, $field->fieldPath, $field->fieldName));
                }
                $prefix = substr($field->fieldPath, 0, -\strlen($suffix));
                while (str_ends_with($prefix, '[]')) {
                    $prefix = substr($prefix, 0, -2);
                }
                $parent = $byPath[$prefix] ?? null;
                if ($parent === null) {
                    throw new CodegenException(\sprintf('%s: the field %s follows no field %s.', $owner, $field->fieldPath, $prefix));
                }
            }
            if ($parent === null) {
                if ($field->subType === null) {
                    $top[] = $node;
                } else {
                    $topExtensions[$field->subType][] = $node;
                }
            } elseif ($field->subType === null) {
                $parent->children[] = $node;
            } else {
                $parent->extensions[$field->subType][] = $node;
            }
            $byPath[$field->fieldPath] = $node;
        }
        return [$top, $topExtensions];
    }

    /** The field's type, or an array's innermost elements' type. */
    public function innermost(): MqlType
    {
        if ($this->type !== MqlType::ARRAY) {
            return $this->type;
        }
        if ($this->elementType === null || $this->elementType === MqlType::ARRAY) {
            throw new CodegenException(\sprintf('The catalog gives the array %s no element type.', $this->field->fieldPath));
        }
        return $this->elementType;
    }

    /** The levels of `ARRAY` around the field's innermost values: none for a field that is no array. */
    public function levels(): int
    {
        return $this->type === MqlType::ARRAY ? max($this->field->arrayDimensions ?? 1, 1) : 0;
    }

    private static function type(string $name, string $owner, string $path): MqlType
    {
        try {
            return MqlType::fromName($name);
        } catch (ValueException) {
            throw new CodegenException(\sprintf('%s: the catalog gives the field %s the type %s, which this generator does not know.', $owner, $path, $name));
        }
    }
}
