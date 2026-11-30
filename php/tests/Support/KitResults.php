<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support;

use Mnemic\DateTime;
use Mnemic\MqlType;
use Mnemic\Protocol\Schema\Field;
use Mnemic\Protocol\Schema\Read;
use Mnemic\Protocol\Schema\ReadMode;
use Mnemic\Protocol\Schema\ResultSchema;
use Mnemic\Protocol\Schema\Subtype;

/**
 * The kit's `results.json` shapes as the client's: a decoded schema in the shape of `expected.schema`, and the
 * expected rows and extensions as the client's values.
 */
final class KitResults
{
    private function __construct() {}

    /**
     * A result schema in the shape of the kit's `expected.schema`.
     *
     * @return array<string, mixed>
     */
    public static function schemaJson(ResultSchema $schema): array
    {
        $shape = ['version' => $schema->version, 'fields' => array_map(self::fieldJson(...), $schema->fields)];
        $sources = $schema->readSources;
        if ($sources !== null) {
            $entries = [];
            foreach ($sources->entries as $entry) {
                $entries[] = ['path' => $entry->path, 'kind' => $entry->kind->name, 'reads' => $entry->reads];
            }
            $shape['readSources'] = ['reads' => array_map(self::readJson(...), $sources->reads), 'entries' => $entries];
        }
        if ($schema->polymorphic !== null) {
            $shape['discriminator'] = $schema->polymorphic->discriminator;
            $shape['subtypes'] = array_map(self::subtypeJson(...), $schema->polymorphic->subtypes);
        }
        return $shape;
    }

    /**
     * A field in the shape of the kit's schema fields: what applies to it, and nothing else.
     *
     * @return array<string, mixed>
     */
    public static function fieldJson(Field $field): array
    {
        $shape = ['name' => $field->name, 'type' => $field->type->name, 'nullable' => $field->isNullable()];
        if ($field->isPrimaryKey()) {
            $shape['primaryKey'] = true;
        }
        if ($field->dimensions !== null) {
            $shape['dimensions'] = $field->dimensions;
        }
        if ($field->type === MqlType::OBJECT) {
            $shape['fields'] = array_map(self::fieldJson(...), $field->fields);
        }
        if ($field->element !== null) {
            $shape['element'] = self::fieldJson($field->element);
        }
        if ($field->isPinned()) {
            $shape['pinned'] = true;
        }
        if ($field->reference !== null) {
            if ($field->reference->pendingTarget !== null) {
                $shape['targetName'] = $field->reference->pendingTarget;
            } else {
                $shape['targetId'] = $field->reference->targetId;
            }
        }
        if ($field->enumId !== null) {
            $shape['enumId'] = $field->enumId->toString();
        }
        if ($field->typeId !== null) {
            $shape['typeId'] = $field->typeId->toString();
        }
        if ($field->computed !== null) {
            $shape['computed'] = $field->computed->stored ? 'stored' : 'virtual';
        }
        if ($field->discriminator !== null) {
            $shape['discriminator'] = $field->discriminator;
            $shape['subtypes'] = array_map(self::subtypeJson(...), $field->subtypes);
        }
        return $shape;
    }

    /**
     * The kit's expected rows as the client's values.
     *
     * @param list<mixed> $rows
     *
     * @return list<array<string, mixed>>
     */
    public static function expectedRows(ResultSchema $schema, array $rows): array
    {
        $fields = [];
        foreach ($schema->fields as $field) {
            $fields[$field->name] = $field;
        }
        $expected = [];
        foreach ($rows as $row) {
            $values = [];
            foreach (Kit::object($row) as $name => $value) {
                $values[$name] = Kit::fieldValue($fields[$name], $value);
            }
            $expected[] = $values;
        }
        return $expected;
    }

    /**
     * The kit's expected extension fields of a polymorphic result's rows, as the client's values.
     *
     * @param list<mixed> $extensions
     *
     * @return list<array<string, mixed>|null>
     */
    public static function expectedExtensions(ResultSchema $schema, array $extensions): array
    {
        \assert($schema->polymorphic !== null);
        $fields = [];
        foreach ($schema->polymorphic->subtypes as $subtype) {
            foreach ($subtype->fields as $field) {
                $fields[$field->name] = $field;
            }
        }
        $expected = [];
        foreach ($extensions as $extension) {
            if ($extension === null) {
                $expected[] = null;
                continue;
            }
            $values = [];
            foreach (Kit::object($extension) as $name => $value) {
                $values[$name] = Kit::fieldValue($fields[$name], $value);
            }
            $expected[] = $values;
        }
        return $expected;
    }

    /** A JSON-shaped value with every object's members sorted by name, so two shapes compare whatever their order. */
    public static function sorted(mixed $value): mixed
    {
        if (!\is_array($value)) {
            return $value;
        }
        $sorted = array_map(self::sorted(...), $value);
        if (!array_is_list($sorted)) {
            ksort($sorted, \SORT_STRING);
        }
        return $sorted;
    }

    /**
     * @return array<string, mixed>
     */
    private static function subtypeJson(Subtype $subtype): array
    {
        return ['value' => $subtype->value, 'fields' => array_map(self::fieldJson(...), $subtype->fields)];
    }

    /**
     * @return array<string, mixed>
     */
    private static function readJson(Read $read): array
    {
        $shape = [
            'mode' => match ($read->mode) {
                ReadMode::Current => 'Current',
                ReadMode::AsOf => 'AsOf',
                ReadMode::Range => 'Range',
                ReadMode::LastPer => 'LastPer',
                ReadMode::PerRow => 'PerRow',
                ReadMode::Unknown => 'Unknown',
            },
            'collectionId' => $read->collectionId,
        ];
        foreach (['at' => $read->at, 'from' => $read->from, 'to' => $read->to] as $name => $ticks) {
            if ($ticks !== null) {
                $shape[$name] = (new DateTime($ticks))->toString();
            }
        }
        $shape['validFrom'] = $read->validFrom === [] ? null : $read->validFrom;
        $shape['validTo'] = $read->validTo === [] ? null : $read->validTo;
        return $shape;
    }
}
