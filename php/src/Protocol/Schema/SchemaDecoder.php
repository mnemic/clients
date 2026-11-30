<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol\Schema;

use Mnemic\Exception\ProtocolException;
use Mnemic\Internal\Calendar;
use Mnemic\MqlType;
use Mnemic\Protocol\Internal\Reader;
use Mnemic\Protocol\Text;

/**
 * The decoder of a ResultSchema frame's payload, which refuses every payload the result-schema page calls malformed,
 * so a schema it returns lays out rows exactly as the server wrote them.
 */
final class SchemaDecoder
{
    public const int MAX_FIELDS = 1028;
    public const int MAX_DEPTH = 32;
    public const int MAX_SUBTYPES = 1024;
    public const int MAX_CHECKS = 256;
    public const int MAX_BINDINGS = 4096;
    public const int MAX_BINDING_PATH = 4096;
    public const int MAX_BINDING_MEMBER = 1024;
    public const int MAX_PATH_DEPTH = 33;
    public const int MAX_ORDINAL = 1027;

    public const int COLLECTION_POLYMORPHIC = 0x0001;
    public const int COLLECTION_RESERVED = 0x0002;
    public const int COLLECTION_READ_SOURCES = 0x0004;
    public const int COLLECTION_EXTENDED_FLAGS = 0x0008;

    private const int COLLECTION_DEFINED = 0x000F;
    private const array REMOVE_ACTIONS = ['', 'Restrict', 'Cascade', 'SetNull'];
    private const array KEY_TYPES = [MqlType::INT8, MqlType::INT16, MqlType::INT32, MqlType::INT64, MqlType::GUID, MqlType::STRING, MqlType::BYTES];
    private const array ENUM_TYPES = [MqlType::INT8, MqlType::INT16, MqlType::INT32, MqlType::INT64, MqlType::GUID];

    private readonly Reader $reader;
    private bool $extended = false;
    private bool $markerSeen = false;

    private function __construct(string $data, int $start)
    {
        $this->reader = new Reader($data, 'A result schema', $start);
    }

    /** Decode a result schema payload from `$start` to the end of `$data`, refusing every malformed one. */
    public static function decode(string $data, int $start = 0): ResultSchema
    {
        return (new self($data, $start))->schema();
    }

    private function schema(): ResultSchema
    {
        $reader = $this->reader;
        if ($reader->u8('the magic') !== 0xFF) {
            throw $reader->malformed('it does not begin with the magic byte FF.');
        }
        if ($reader->u8('the format version') !== 1) {
            throw $reader->malformed('it is not of format version 1.');
        }
        $version = $reader->i32('the schema version');
        if ($version < 0) {
            throw $reader->malformed(\sprintf('the schema version %d is negative.', $version));
        }
        $flags = $reader->u16('the collection flags');
        if (($flags & ~self::COLLECTION_DEFINED) !== 0 || ($flags & self::COLLECTION_RESERVED) !== 0) {
            throw $reader->malformed(\sprintf('it sets undefined collection flags 0x%04x.', $flags));
        }
        $this->extended = ($flags & self::COLLECTION_EXTENDED_FLAGS) !== 0;
        $discriminator = null;
        $subtypes = [];
        if (($flags & self::COLLECTION_POLYMORPHIC) !== 0) {
            $discriminator = $reader->textI16("the polymorphic mapping's discriminator");
            if (Text::isBlank($discriminator)) {
                throw $reader->malformed("the polymorphic mapping's discriminator name is blank.");
            }
            $subtypes = $this->subtypes(0, true, 'The polymorphic mapping');
        }
        $fields = $this->fields(0);
        $mapping = null;
        if ($discriminator !== null) {
            self::checkDiscriminator($fields, $discriminator, 'The polymorphic mapping');
            self::checkExtensions($fields, $subtypes, 'The polymorphic mapping');
            $envelope = false;
            foreach ($fields as $field) {
                $envelope = $envelope || $field->isEnvelope();
            }
            if (!$envelope) {
                throw new ProtocolException('A polymorphic mapping comes without the engine-managed BYTES column Envelope.');
            }
            $mapping = new PolymorphicMapping($discriminator, $subtypes);
        }
        $sources = ($flags & self::COLLECTION_READ_SOURCES) !== 0 ? $this->readSources($fields) : null;
        $reader->finish();
        if ($this->extended && !$this->markerSeen) {
            throw $reader->malformed('it sets the extended-flags bit while no field sets the CreatedBy marker.');
        }
        return new ResultSchema($version, $flags, $fields, $mapping, $sources);
    }

    private function count(string $what, int $low, int $high): int
    {
        $count = $this->reader->i16($what);
        if ($count < $low || $count > $high) {
            throw $this->reader->malformed(\sprintf('its %s is %d, outside %d to %d.', $what, $count, $low, $high));
        }
        return $count;
    }

    /**
     * @return list<Field>
     */
    private function fields(int $depth): array
    {
        $count = $this->count('field count', 0, self::MAX_FIELDS);
        $fields = [];
        for ($index = 0; $index < $count; $index++) {
            $fields[] = $this->field($depth);
        }
        self::unique(array_map(static fn(Field $field): string => $field->name, $fields), 'the field name');
        return $fields;
    }

    /**
     * @return list<Subtype>
     */
    private function subtypes(int $depth, bool $withVersion, string $owner): array
    {
        $count = $this->count('subtype count', 1, self::MAX_SUBTYPES);
        $subtypes = [];
        for ($index = 0; $index < $count; $index++) {
            $value = $this->reader->textI16('a discriminator value');
            if (Text::isBlank($value)) {
                throw new ProtocolException($owner . ' has a blank discriminator value.');
            }
            $extensionVersion = null;
            if ($withVersion) {
                $extensionVersion = $this->reader->i32('an extension version');
                if ($extensionVersion < 0) {
                    throw new ProtocolException(\sprintf('%s has the negative extension version %d.', $owner, $extensionVersion));
                }
            }
            $subtypes[] = new Subtype($value, $this->fields($depth), $extensionVersion);
        }
        self::unique(array_map(static fn(Subtype $subtype): string => $subtype->value, $subtypes), 'the discriminator value');
        return $subtypes;
    }

    /**
     * @return list<ReferenceBinding>
     */
    private function bindings(): array
    {
        $reader = $this->reader;
        $length = $reader->i32("the reference bindings' length");
        if ($length < 5 || $length > $reader->remaining()) {
            throw $reader->malformed(\sprintf('its reference bindings have the length %d.', $length));
        }
        $end = $reader->position() + $length;
        if ($reader->u8("the reference bindings' format") !== 1) {
            throw $reader->malformed('its reference bindings are not of format 1.');
        }
        $count = $reader->i32('the reference binding count');
        if ($count < 0 || $count > self::MAX_BINDINGS) {
            throw $reader->malformed(\sprintf('it has %d reference bindings, outside 0 to 4096.', $count));
        }
        $bindings = [];
        $paths = [];
        for ($index = 0; $index < $count; $index++) {
            $pathLength = $reader->i32("a binding path's length");
            if ($pathLength < 1 || $pathLength > self::MAX_BINDING_PATH) {
                throw $reader->malformed(\sprintf('a binding path is %d bytes, outside 1 to 4096.', $pathLength));
            }
            $path = $reader->text($pathLength, 'a binding path');
            if ($path[0] !== '$') {
                throw $reader->malformed(\sprintf('the binding path "%s" does not start with $.', $path));
            }
            if (isset($paths[$path])) {
                throw $reader->malformed(\sprintf('a reference-binding set repeats the path "%s".', $path));
            }
            $paths[$path] = true;
            $kindByte = $reader->u8('a binding kind');
            $kind = ReferenceBindingKind::tryFrom($kindByte)
                ?? throw $reader->malformed(\sprintf('%d is no reference-binding kind.', $kindByte));
            $collectionId = $reader->i32("a binding's collection identity");
            $definitionId = $reader->guid("a binding's definition identity");
            if ($kind === ReferenceBindingKind::Collection) {
                if ($collectionId <= 0 || !$definitionId->isNil()) {
                    throw $reader->malformed('a collection binding needs a positive collection identity and no definition.');
                }
            } elseif ($collectionId !== 0 || $definitionId->isNil()) {
                throw $reader->malformed('a binding other than a collection needs a definition identity and no collection.');
            }
            $member = null;
            if ($kind === ReferenceBindingKind::EnumMember) {
                $memberLength = $reader->i32("an enum member's length");
                if ($memberLength < 1 || $memberLength > self::MAX_BINDING_MEMBER) {
                    throw $reader->malformed(\sprintf('an enum member binding is %d bytes, outside 1 to 1024.', $memberLength));
                }
                $member = $reader->text($memberLength, 'an enum member');
            }
            $bindings[] = new ReferenceBinding($path, $kind, $collectionId, $definitionId, $member);
        }
        if ($reader->position() !== $end) {
            throw $reader->malformed('its reference bindings do not fill their length exactly.');
        }
        return $bindings;
    }

    private function field(int $depth): Field
    {
        if ($depth > self::MAX_DEPTH) {
            throw new ProtocolException('A result schema nests deeper than depth 32.');
        }
        $reader = $this->reader;
        $typeByte = $reader->u8('a field type');
        $type = MqlType::tryFrom($typeByte) ?? throw $reader->malformed(\sprintf('0x%02x is no field type.', $typeByte));
        $flags = $reader->u16("a field's flags");
        $createdBy = false;
        if ($this->extended) {
            $extended = $reader->u8("a field's extended flags");
            if (($extended & 0xFE) !== 0) {
                throw $reader->malformed(\sprintf('a field sets undefined extended flags 0x%02x.', $extended));
            }
            $createdBy = $extended === 1;
            $this->markerSeen = $this->markerSeen || $createdBy;
        }
        $name = $reader->textI16('a field name');
        if (Text::isBlank($name) || strpbrk($name, '.[]') !== false) {
            throw $reader->malformed(\sprintf('"%s" is no field name: it is blank or holds a field path\'s ., [ or ].', $name));
        }

        $dimensions = null;
        $nested = [];
        $element = null;
        if ($type === MqlType::VECTOR) {
            $dimensions = $reader->i32("a VECTOR's dimensions");
            if ($dimensions < 1 || $dimensions > 32_768) {
                throw $reader->malformed(\sprintf('a VECTOR has %d dimensions, outside 1 to 32768.', $dimensions));
            }
        } elseif ($type === MqlType::OBJECT) {
            $nested = $this->fields($depth + 1);
        } elseif ($type === MqlType::ARRAY) {
            $element = $this->field($depth + 1);
            if ($element->isNullable()) {
                throw new ProtocolException(\sprintf('The element of the ARRAY "%s" sets the nullable flag, which no element is.', $name));
            }
            if ($element->isPinned() && $element->type !== MqlType::ARRAY) {
                throw new ProtocolException(\sprintf(
                    'The element of the ARRAY "%s" sets the pinned flag, which only an ARRAY that holds pins sets.',
                    $name,
                ));
            }
        }

        $reference = null;
        if (($flags & FieldFlags::REFERENCE) !== 0) {
            $targetId = $reader->i32("a reference's target");
            if ($targetId < 0) {
                throw $reader->malformed(\sprintf('a reference has the negative target identity %d.', $targetId));
            }
            $pending = null;
            if ($targetId === 0) {
                $pending = $reader->textI16("a pending reference's target");
                if (Text::isBlank($pending)) {
                    throw $reader->malformed('a pending reference names a blank target.');
                }
            }
            $action = $reader->textI16("a reference's remove action");
            if (!\in_array($action, self::REMOVE_ACTIONS, true)) {
                throw $reader->malformed(\sprintf('"%s" is no remove action.', $action));
            }
            $reference = new Reference($targetId, $pending, $action);
        }
        $enumId = ($flags & FieldFlags::ENUM) !== 0 ? $reader->nonzeroGuid('an enum identity') : null;
        $typeId = ($flags & FieldFlags::NAMED_TYPE) !== 0 ? $reader->nonzeroGuid('a named-type identity') : null;
        $discriminator = ($flags & FieldFlags::DISCRIMINATOR) !== 0 ? $reader->textI16('a discriminator') : null;
        $subtypes = ($flags & FieldFlags::SUBTYPES) !== 0
            ? $this->subtypes($depth + 1, false, \sprintf('The field "%s"', $name))
            : [];
        $default = null;
        if (($flags & FieldFlags::DEFAULT) !== 0) {
            $default = $reader->textI16('a default');
            if (Text::isBlank($default)) {
                throw $reader->malformed(\sprintf('the field "%s" has a blank default.', $name));
            }
        }
        $computed = null;
        if (($flags & FieldFlags::COMPUTED) !== 0) {
            $expression = $reader->textI16('a computed expression');
            if (Text::isBlank($expression)) {
                throw $reader->malformed(\sprintf('the field "%s" has a blank computed expression.', $name));
            }
            $storage = $reader->u8("a computed column's storage");
            if ($storage > 1) {
                throw $reader->malformed(\sprintf('%d is no computed-column storage.', $storage));
            }
            $computed = new Computed($expression, $storage === 1, $this->bindings());
        }
        $checks = [];
        if (($flags & FieldFlags::OBJECT_CHECKS) !== 0) {
            $count = $this->count('object check count', 1, self::MAX_CHECKS);
            for ($index = 0; $index < $count; $index++) {
                $checkName = $reader->textI16("a check's name");
                $checkExpression = $reader->textI16("a check's expression");
                if (Text::isBlank($checkExpression)) {
                    throw $reader->malformed(\sprintf('the field "%s" has a check with a blank expression.', $name));
                }
                $checks[] = new ObjectCheck($checkName, $checkExpression, $this->bindings());
            }
        }

        $field = new Field(
            $name,
            $type,
            $flags,
            $createdBy,
            $dimensions,
            $nested,
            $element,
            $reference,
            $enumId,
            $typeId,
            $discriminator,
            $subtypes,
            $default,
            $computed,
            $checks,
        );
        self::validate($field);
        return $field;
    }

    /** The rules of a field's flags against its type and sections, beyond its layout. */
    private static function validate(Field $field): void
    {
        $flags = $field->flags;
        $name = $field->name;
        $type = $field->type;
        $has = static fn(int $bits): bool => ($flags & $bits) !== 0;
        if ($has(FieldFlags::PRIMARY_KEY) && (
            $has(FieldFlags::NULLABLE | FieldFlags::COMPUTED | FieldFlags::ENGINE_MANAGED | FieldFlags::PINNED | FieldFlags::DEFAULT)
            || !\in_array($type, self::KEY_TYPES, true)
        )) {
            throw self::fault('The primary key "%s" is nullable, computed, engine-managed, pinned, defaulted or no key type.', $name);
        }
        if ($has(FieldFlags::AUTO_INCREMENT) && (!$has(FieldFlags::PRIMARY_KEY) || ($type !== MqlType::INT32 && $type !== MqlType::INT64))) {
            throw self::fault('Auto-increment is on "%s", which is no INT32 or INT64 primary key.', $name);
        }
        if ($has(FieldFlags::SEQUENTIAL) && (!$has(FieldFlags::PRIMARY_KEY) || $type !== MqlType::GUID)) {
            throw self::fault('Sequential is on "%s", which is no GUID primary key.', $name);
        }
        if ($has(FieldFlags::AUTO_INCREMENT) && $has(FieldFlags::SEQUENTIAL)) {
            throw self::fault('The field "%s" is both auto-increment and sequential.', $name);
        }
        if ($has(FieldFlags::COMPUTED) && $has(FieldFlags::DEFAULT | FieldFlags::PINNED | FieldFlags::REFERENCE)) {
            throw self::fault('The computed field "%s" declares a default, a pin or a reference.', $name);
        }
        if ($has(FieldFlags::PINNED) && $has(FieldFlags::DEFAULT)) {
            throw self::fault('The pinned field "%s" declares a default.', $name);
        }
        $reference = $field->reference;
        if ($reference !== null) {
            if ($has(FieldFlags::PINNED) && $reference->removeAction === 'Cascade') {
                throw self::fault('The pinned reference "%s" uses the remove action Cascade.', $name);
            }
            if ($reference->removeAction === 'SetNull' && !$has(FieldFlags::NULLABLE)) {
                throw self::fault('SetNull is on "%s", which is not nullable.', $name);
            }
        }
        if ($has(FieldFlags::MATCH_FULL) && !$has(FieldFlags::REFERENCE)) {
            throw self::fault('Match full is set without a reference on "%s".', $name);
        }
        if ($has(FieldFlags::PINNED | FieldFlags::REFERENCE)) {
            $keyType = $field->element !== null ? $field->element->type : $type;
            if (!\in_array($keyType, self::KEY_TYPES, true)) {
                throw self::fault('The pinned or reference field "%s" has no key type.', $name);
            }
        }
        if ($has(FieldFlags::ENUM) && (!\in_array($type, self::ENUM_TYPES, true) || $has(FieldFlags::NAMED_TYPE))) {
            throw self::fault('An enum identity is on "%s", which is no integer or GUID, or also has a named type.', $name);
        }
        if ($has(FieldFlags::NAMED_TYPE) && $type !== MqlType::OBJECT) {
            throw self::fault('A named-type identity is on "%s", which is no OBJECT.', $name);
        }
        if ($has(FieldFlags::OBJECT_CHECKS) && $type !== MqlType::OBJECT) {
            throw self::fault('Object checks are on "%s", which is no OBJECT.', $name);
        }
        if ($field->createdBy && ($type !== MqlType::BYTES || $has(FieldFlags::PINNED | FieldFlags::REFERENCE | FieldFlags::COMPUTED))) {
            throw self::fault('The CreatedBy marker is on "%s", which is no plain BYTES field.', $name);
        }

        $polymorphism = $has(FieldFlags::POLYMORPHIC | FieldFlags::DISCRIMINATOR | FieldFlags::SUBTYPES);
        if ($type !== MqlType::OBJECT && $type !== MqlType::ARRAY) {
            if ($polymorphism) {
                throw self::fault('The %2$s field "%1$s" carries a polymorphic mapping.', $name, $type->name);
            }
            return;
        }
        $element = $field->element;
        if (!$has(FieldFlags::POLYMORPHIC)) {
            if ($polymorphism) {
                throw self::fault('The field "%s" carries a discriminator or subtypes without the polymorphic flag.', $name);
            }
            if ($element !== null && $element->type === MqlType::OBJECT && $element->isPolymorphic()) {
                throw self::fault('The ARRAY "%s" holds polymorphic elements without the polymorphic flag.', $name);
            }
            return;
        }
        $owner = \sprintf('The field "%s"', $name);
        if ($type === MqlType::OBJECT) {
            if ($field->discriminator === null || $field->subtypes === []) {
                throw self::fault('The polymorphic OBJECT "%s" lacks a discriminator or subtypes.', $name);
            }
            self::checkDiscriminator($field->fields, $field->discriminator, $owner);
            self::checkExtensions($field->fields, $field->subtypes, $owner);
            return;
        }
        if ($element === null || $element->type !== MqlType::OBJECT || !$element->isPolymorphic()) {
            throw self::fault('The polymorphic ARRAY "%s" does not hold polymorphic OBJECT elements.', $name);
        }
        if ($has(FieldFlags::SUBTYPES) && !$has(FieldFlags::DISCRIMINATOR)) {
            throw self::fault('The polymorphic ARRAY "%s" repeats subtypes without a discriminator.', $name);
        }
        if ($field->discriminator !== null && $field->discriminator !== $element->discriminator) {
            throw self::fault('The polymorphic ARRAY "%s" repeats a discriminator that differs from its element\'s.', $name);
        }
        if ($field->subtypes !== [] && serialize($field->subtypes) !== serialize($element->subtypes)) {
            throw self::fault('The polymorphic ARRAY "%s" repeats subtypes that differ from its element\'s.', $name);
        }
    }

    /**
     * @param list<string> $names
     */
    private static function unique(array $names, string $what): void
    {
        $seen = [];
        foreach ($names as $name) {
            $folded = Text::foldName($name);
            if (isset($seen[$folded])) {
                throw self::fault('A result schema repeats %2$s "%1$s" without regard to case.', $name, $what);
            }
            $seen[$folded] = true;
        }
    }

    /**
     * @param list<Field> $fields
     */
    private static function find(array $fields, string $name): ?Field
    {
        foreach ($fields as $field) {
            if (Text::sameName($field->name, $name)) {
                return $field;
            }
        }
        return null;
    }

    /**
     * @param list<Field> $fields
     */
    private static function checkDiscriminator(array $fields, string $name, string $owner): void
    {
        $target = self::find($fields, $name);
        if ($target === null || $target->type !== MqlType::STRING
            || ($target->flags & (FieldFlags::COMPUTED | FieldFlags::ENGINE_MANAGED | FieldFlags::DEFAULT)) !== 0) {
            throw new ProtocolException(\sprintf('%s names the discriminator "%s", which is no plain STRING field.', $owner, $name));
        }
    }

    /**
     * @param list<Field>   $fields
     * @param list<Subtype> $subtypes
     */
    private static function checkExtensions(array $fields, array $subtypes, string $owner): void
    {
        $base = [];
        foreach ($fields as $field) {
            $base[Text::foldName($field->name)] = true;
        }
        foreach ($subtypes as $subtype) {
            foreach ($subtype->fields as $extension) {
                if (isset($base[Text::foldName($extension->name)])) {
                    throw new ProtocolException(\sprintf(
                        '%s has a subtype "%s" that repeats the base field "%s".',
                        $owner,
                        $subtype->value,
                        $extension->name,
                    ));
                }
            }
        }
    }

    /**
     * @param list<Field> $fields
     */
    private function readSources(array $fields): ReadSources
    {
        $reader = $this->reader;
        $reads = [];
        $seen = [];
        $readCount = $reader->u16('the read count');
        for ($index = 0; $index < $readCount; $index++) {
            $modeByte = $reader->u8("a read's mode");
            $mode = ReadMode::tryFrom($modeByte) ?? throw $reader->malformed(\sprintf('%d is no read mode.', $modeByte));
            $collectionId = $reader->i32("a read's collection");
            if ($collectionId < 0) {
                throw $reader->malformed(\sprintf('a read names the negative collection %d.', $collectionId));
            }
            $at = null;
            $from = null;
            $to = null;
            if ($mode === ReadMode::AsOf) {
                $at = $this->ticks('instant');
            } elseif ($mode === ReadMode::Range || $mode === ReadMode::LastPer) {
                $from = $this->ticks('start');
                $to = $this->ticks('end');
                if ($from >= $to) {
                    throw $reader->malformed("a read's range does not start before it ends.");
                }
            }
            $validFrom = $this->versionPath($fields, 'ValidFrom');
            $validTo = $this->versionPath($fields, 'ValidTo');
            $read = new Read($mode, $collectionId, $at, $from, $to, $validFrom, $validTo);
            $key = serialize([$mode->value, $collectionId, $at, $from, $to, $validFrom, $validTo]);
            if (isset($seen[$key])) {
                throw $reader->malformed('two reads of a read-source section hold the same values.');
            }
            $seen[$key] = true;
            $reads[] = $read;
        }
        $entries = [];
        $nextRead = 0;
        $previous = null;
        $entryCount = $reader->u16('the entry count');
        for ($index = 0; $index < $entryCount; $index++) {
            $path = $this->path('an entry path');
            if ($path === []) {
                throw $reader->malformed('a read-source entry has an empty path.');
            }
            self::resolvePath($path, $fields);
            if ($previous !== null && (self::comparePaths($path, $previous) <= 0 || \array_slice($path, 0, \count($previous)) === $previous)) {
                throw $reader->malformed('read-source entries are not in strictly ascending order of paths that do not nest.');
            }
            $previous = $path;
            $kindByte = $reader->u8('an entry kind');
            $kind = ReadEntryKind::tryFrom($kindByte) ?? throw $reader->malformed(\sprintf('%d is no read-source entry kind.', $kindByte));
            if ($kind === ReadEntryKind::Row) {
                $indices = [$reader->u16("an entry's read")];
            } else {
                $count = $reader->u16("an entry's read count");
                if ($count < 1) {
                    throw $reader->malformed('a computed read-source entry names no read.');
                }
                $indices = [];
                for ($position = 0; $position < $count; $position++) {
                    $read = $reader->u16("an entry's read");
                    if ($indices !== [] && $read <= $indices[\count($indices) - 1]) {
                        throw $reader->malformed("a computed read-source entry's reads are not in strictly ascending order.");
                    }
                    $indices[] = $read;
                }
            }
            \assert($indices !== []);
            foreach ($indices as $read) {
                if ($read >= \count($reads)) {
                    throw $reader->malformed(\sprintf('a read-source entry names read %d of %d.', $read, \count($reads)));
                }
                if ($read === $nextRead) {
                    $nextRead++;
                } elseif ($read > $nextRead) {
                    throw $reader->malformed('reads are not numbered in the order the entries first name them.');
                }
            }
            $entries[] = new ReadEntry($path, $kind, $indices);
        }
        if ($nextRead !== \count($reads)) {
            throw $reader->malformed('a read of the read-source section is named by no entry.');
        }
        return new ReadSources($reads, $entries);
    }

    /**
     * -1, 0 or 1 as one path of ordinals orders before, as or after another, ordinal by ordinal, a prefix first.
     *
     * @param list<int> $left
     * @param list<int> $right
     */
    private static function comparePaths(array $left, array $right): int
    {
        foreach ($left as $index => $ordinal) {
            if (!isset($right[$index])) {
                return 1;
            }
            if ($ordinal !== $right[$index]) {
                return $ordinal <=> $right[$index];
            }
        }
        return \count($left) <=> \count($right);
    }

    /**
     * @param list<int>   $path
     * @param list<Field> $fields
     */
    private static function resolvePath(array $path, array $fields): Field
    {
        $level = $fields;
        $target = null;
        $last = \count($path) - 1;
        foreach ($path as $index => $ordinal) {
            $target = $level[$ordinal] ?? throw self::fault('A read-source path names ordinal %d, which its level does not have.', (string) $ordinal);
            if ($index < $last) {
                if ($target->type !== MqlType::OBJECT) {
                    throw new ProtocolException('A read-source path passes through a field that is no OBJECT.');
                }
                $level = $target->fields;
            }
        }
        \assert($target !== null);
        return $target;
    }

    /**
     * @return list<int>
     */
    private function path(string $what): array
    {
        $depth = $this->reader->u8($what . "'s depth");
        if ($depth > self::MAX_PATH_DEPTH) {
            throw $this->reader->malformed(\sprintf('a read-source path is %d ordinals deep, above 33.', $depth));
        }
        $ordinals = [];
        for ($index = 0; $index < $depth; $index++) {
            $ordinal = $this->reader->u16($what . "'s ordinal");
            if ($ordinal > self::MAX_ORDINAL) {
                throw $this->reader->malformed('a read-source path ordinal is above 1027.');
            }
            $ordinals[] = $ordinal;
        }
        return $ordinals;
    }

    private function ticks(string $what): int
    {
        $value = $this->reader->i64($what);
        if ($value < 0 || $value > Calendar::MAX_TICKS) {
            throw $this->reader->malformed(\sprintf("a read source's %s %d is outside the DATETIME range.", $what, $value));
        }
        return $value;
    }

    /**
     * @param list<Field> $fields
     *
     * @return list<int>
     */
    private function versionPath(array $fields, string $what): array
    {
        $path = $this->path($what);
        if ($path !== [] && self::resolvePath($path, $fields)->type !== MqlType::DATETIME) {
            throw $this->reader->malformed(\sprintf("a read's %s path does not end at a DATETIME field.", $what));
        }
        return $path;
    }

    private static function fault(string $format, string ...$values): ProtocolException
    {
        return new ProtocolException(\sprintf($format, ...$values));
    }
}
