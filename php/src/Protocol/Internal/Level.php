<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol\Internal;

use Mnemic\Bytes;
use Mnemic\Exception\ProtocolException;
use Mnemic\Internal\Binary;
use Mnemic\MqlType;
use Mnemic\PinnedReference;
use Mnemic\Protocol\Schema\Field;
use Mnemic\Protocol\Schema\Subtype;
use Mnemic\Protocol\Text;
use Mnemic\Uuid;

/**
 * The layout of one document of a level of a result schema, compiled once: its null bitmap, its offset table, its
 * fixed-width region and its variable-width region, with a decoder for each field that refuses every byte the rows
 * page calls malformed.
 *
 * @internal
 */
final class Level
{
    private const string WHAT = 'A row';

    /** @var list<string> */
    public readonly array $names;
    public readonly int $count;
    /** @var list<array{int, int, int, \Closure(string, int): mixed}> index, offset, width and decoder of each fixed field */
    private readonly array $fixed;
    /** @var list<array{int, int, \Closure(string, int, int): mixed}> index, entry and decoder of each variable field */
    private readonly array $variable;
    private readonly int $variableCount;
    private readonly int $fixedBase;
    /** The length of the bitmap, the offset table and the fixed-width region together. */
    private readonly int $header;

    /**
     * @param list<Field> $fields
     */
    public function __construct(array $fields)
    {
        $names = [];
        $fixed = [];
        $variable = [];
        $fixedSize = 0;
        foreach ($fields as $index => $field) {
            $names[] = $field->name;
            $width = self::fixedWidth($field);
            if ($width === null) {
                $variable[] = [$index, \count($variable), self::spanDecoder($field)];
            } else {
                $fixed[] = [$index, $fixedSize, $width, self::fixedDecoder($field)];
                $fixedSize += $width;
            }
        }
        $this->names = $names;
        $this->count = \count($fields);
        $this->fixed = $fixed;
        $this->variable = $variable;
        $this->variableCount = \count($variable);
        $this->fixedBase = intdiv(\count($fields) + 7, 8) + 4 * \count($variable);
        $this->header = $this->fixedBase + $fixedSize;
    }

    /**
     * The values of the document from `$start` to `$end`, by field position, NULL as null.
     *
     * @return array<int, mixed>
     */
    public function decode(string $data, int $start, int $end): array
    {
        $length = $end - $start;
        if ($length < $this->header) {
            throw self::malformed('a document is shorter than its bitmap, offset table and fixed-width region.');
        }
        $values = array_fill(0, $this->count, null);
        if ($this->variableCount === 0) {
            if ($length !== $this->header) {
                throw self::malformed('a document without variable-width fields is longer than its fixed-width region.');
            }
        } else {
            $offsets = $this->offsets($data, $start, $length);
            $last = $this->variableCount - 1;
            foreach ($this->variable as [$index, $entry, $decode]) {
                $fieldStart = $start + $offsets[$entry];
                $fieldEnd = $entry < $last ? $start + $offsets[$entry + 1] : $end;
                if (self::isNull($data, $start, $index)) {
                    if ($fieldEnd !== $fieldStart) {
                        throw self::malformed(\sprintf('a NULL variable-width field holds %d bytes.', $fieldEnd - $fieldStart));
                    }
                    continue;
                }
                $values[$index] = $decode($data, $fieldStart, $fieldEnd);
            }
        }
        $base = $start + $this->fixedBase;
        foreach ($this->fixed as [$index, $offset, $width, $decode]) {
            if (self::isNull($data, $start, $index)) {
                if (strspn($data, "\0", $base + $offset, $width) !== $width) {
                    throw self::malformed("a NULL fixed-width field's slot holds a byte other than zero.");
                }
                continue;
            }
            $values[$index] = $decode($data, $base + $offset);
        }
        return $values;
    }

    /**
     * The document's fields by name, in field order.
     *
     * @return array<string, mixed>
     */
    public function decodeObject(string $data, int $start, int $end): array
    {
        $values = $this->decode($data, $start, $end);
        return $this->count === 0 ? [] : array_combine($this->names, $values);
    }

    /**
     * Each field's own bytes, or null for a NULL one, of a document `decode` accepted, by field position.
     *
     * @return array<int, string|null>
     */
    public function raw(string $data, int $start, int $end): array
    {
        $raw = array_fill(0, $this->count, null);
        if ($this->variableCount > 0) {
            $offsets = $this->offsets($data, $start, $end - $start);
            $last = $this->variableCount - 1;
            foreach ($this->variable as [$index, $entry]) {
                if (!self::isNull($data, $start, $index)) {
                    $fieldEnd = $entry < $last ? $start + $offsets[$entry + 1] : $end;
                    $raw[$index] = substr($data, $start + $offsets[$entry], $fieldEnd - $start - $offsets[$entry]);
                }
            }
        }
        $base = $start + $this->fixedBase;
        foreach ($this->fixed as [$index, $offset, $width]) {
            if (!self::isNull($data, $start, $index)) {
                $raw[$index] = substr($data, $base + $offset, $width);
            }
        }
        return $raw;
    }

    /**
     * The offset table, checked: the first entry is the end of the fixed-width region, and each is at least the one
     * before it and at most the document's length.
     *
     * @return list<int>
     */
    private function offsets(string $data, int $start, int $length): array
    {
        $unpacked = unpack('V' . $this->variableCount, $data, $start + $this->fixedBase - 4 * $this->variableCount);
        \assert(\is_array($unpacked));
        $offsets = [];
        $previous = $this->header;
        foreach ($unpacked as $offset) {
            \assert(\is_int($offset));
            if ($offset < $previous || $offset > $length) {
                throw self::malformed('an offset entry is out of order or past the end of its document.');
            }
            $offsets[] = $offset;
            $previous = $offset;
        }
        if ($offsets[0] !== $this->header) {
            throw self::malformed('the first offset is not the end of the fixed-width region.');
        }
        return $offsets;
    }

    private static function isNull(string $data, int $start, int $index): bool
    {
        return ((\ord($data[$start + ($index >> 3)]) >> ($index & 7)) & 1) === 1;
    }

    public static function malformed(string $message): ProtocolException
    {
        return new ProtocolException(self::WHAT . ': ' . $message);
    }

    /** The width of a fixed-width field's slot, a pinned key's revision included, or null for a variable one. */
    private static function fixedWidth(Field $field): ?int
    {
        $width = $field->type->width();
        if ($width === null) {
            return null;
        }
        return $field->isPinned() ? $width + 8 : $width;
    }

    /**
     * @return \Closure(string, int): mixed
     */
    private static function fixedDecoder(Field $field): \Closure
    {
        $decode = self::fixedValue($field->type);
        if (!$field->isPinned()) {
            return $decode;
        }
        $width = $field->type->width();
        \assert($width !== null);
        return static fn(string $data, int $position): PinnedReference => self::pin($decode($data, $position), $data, $position + $width);
    }

    /**
     * The decoder of a fixed-width type's value at a position.
     *
     * @return \Closure(string, int): mixed
     */
    private static function fixedValue(MqlType $type): \Closure
    {
        return match ($type) {
            MqlType::BOOL => static fn(string $data, int $position): bool => Values::decodeBool($data, $position, self::WHAT),
            MqlType::INT8 => static fn(string $data, int $position): int => ($byte = \ord($data[$position])) > 127 ? $byte - 256 : $byte,
            MqlType::INT16 => static fn(string $data, int $position): int => Binary::i16($data, $position),
            MqlType::INT32 => static fn(string $data, int $position): int => Binary::i32($data, $position),
            MqlType::INT64 => static fn(string $data, int $position): int => Binary::i64($data, $position),
            MqlType::FLOAT32 => static fn(string $data, int $position): float => Binary::float32($data, $position),
            MqlType::FLOAT64 => static fn(string $data, int $position): float => Binary::float64($data, $position),
            MqlType::DECIMAL => static fn(string $data, int $position): mixed => Values::decodeDecimal($data, $position, self::WHAT),
            MqlType::GUID => static fn(string $data, int $position): Uuid => Uuid::fromBytes(substr($data, $position, 16)),
            MqlType::DATETIME => static fn(string $data, int $position): mixed => Values::decodeDateTime($data, $position, self::WHAT),
            MqlType::DATEONLY => static fn(string $data, int $position): mixed => Values::decodeDate($data, $position, self::WHAT),
            MqlType::TIMEONLY => static fn(string $data, int $position): mixed => Values::decodeTime($data, $position, self::WHAT),
            default => throw new \LogicException($type->name . ' is no fixed-width type.'),
        };
    }

    private static function pin(mixed $key, string $data, int $revisionAt): PinnedReference
    {
        $revision = Binary::i64($data, $revisionAt);
        if ($revision < 0) {
            throw self::malformed(\sprintf('a pin has the negative revision %d.', $revision));
        }
        \assert(\is_int($key) || \is_string($key) || $key instanceof Uuid || $key instanceof Bytes);
        return new PinnedReference($key, $revision);
    }

    /**
     * The decoder of a variable-width field's payload, or of what an array element's frame holds for a fixed-width
     * element, which fills the frame exactly.
     *
     * @return \Closure(string, int, int): mixed
     */
    private static function spanDecoder(Field $field): \Closure
    {
        $type = $field->type;
        if ($field->isPinned() && ($type === MqlType::STRING || $type === MqlType::BYTES)) {
            return self::pinSpan($type);
        }
        return match ($type) {
            MqlType::STRING => self::stringSpan(...),
            MqlType::BYTES => static fn(string $data, int $start, int $end): Bytes => new Bytes(substr($data, $start, $end - $start)),
            MqlType::VECTOR => self::vectorSpan($field),
            MqlType::OBJECT => self::objectSpan($field),
            MqlType::ARRAY => self::arraySpan($field),
            default => self::fixedSpan($field),
        };
    }

    /** A `STRING` field's payload: `[4 n][n bytes]`, where `n` is the field's length minus 4. */
    private static function stringSpan(string $data, int $start, int $end): string
    {
        if ($end - $start < 4) {
            throw self::malformed('a STRING field is shorter than its 4-byte length.');
        }
        if (Binary::i32($data, $start) !== $end - $start - 4) {
            throw self::malformed("a STRING's length disagrees with its field's length.");
        }
        return self::text(substr($data, $start + 4, $end - $start - 4));
    }

    private static function text(string $text): string
    {
        if (!Text::isUtf8($text)) {
            throw self::malformed('a STRING is not strict UTF-8.');
        }
        return $text;
    }

    /**
     * @return \Closure(string, int, int): mixed
     */
    private static function vectorSpan(Field $field): \Closure
    {
        $dimensions = $field->dimensions;
        \assert($dimensions !== null);
        return static function (string $data, int $start, int $end) use ($dimensions): mixed {
            if ($end - $start !== 4 * $dimensions) {
                throw self::malformed(\sprintf('a VECTOR(%d) is not %d bytes long.', $dimensions, 4 * $dimensions));
            }
            return Values::decodeVector($data, $start, $dimensions, self::WHAT);
        };
    }

    /**
     * A pinned `STRING` or `BYTES` key: exactly `[4 n][n bytes key][8 revision]`.
     *
     * @return \Closure(string, int, int): mixed
     */
    private static function pinSpan(MqlType $type): \Closure
    {
        return static function (string $data, int $start, int $end) use ($type): PinnedReference {
            if ($end - $start < 12) {
                throw self::malformed('a pinned key is shorter than its length and revision.');
            }
            $count = Binary::i32($data, $start);
            if ($count < 0 || $count !== $end - $start - 12) {
                throw self::malformed("a pinned key's length disagrees with its field's length.");
            }
            $raw = substr($data, $start + 4, $count);
            return self::pin($type === MqlType::STRING ? self::text($raw) : new Bytes($raw), $data, $end - 8);
        };
    }

    /**
     * @return \Closure(string, int, int): mixed
     */
    private static function objectSpan(Field $field): \Closure
    {
        if ($field->isPolymorphic()) {
            \assert($field->discriminator !== null);
            return self::envelopeSpan($field->fields, $field->discriminator, $field->subtypes);
        }
        $level = new self($field->fields);
        return static fn(string $data, int $start, int $end): array => $level->decodeObject($data, $start, $end);
    }

    /**
     * A polymorphic value: `[4 baseLength][base document][extension document]`, read into one array of the base fields
     * and then the subtype's.
     *
     * @param list<Field>   $baseFields
     * @param list<Subtype> $subtypes
     *
     * @return \Closure(string, int, int): mixed
     */
    private static function envelopeSpan(array $baseFields, string $discriminator, array $subtypes): \Closure
    {
        $base = new self($baseFields);
        $discriminatorIndex = self::indexOf($baseFields, $discriminator);
        $extensions = self::extensions($subtypes);
        return static function (string $data, int $start, int $end) use ($base, $discriminatorIndex, $extensions): array {
            [$values, $extension] = self::envelope($data, $start, $end, $base, $discriminatorIndex, $extensions, null);
            return ($base->count === 0 ? [] : array_combine($base->names, $values)) + $extension;
        };
    }

    /**
     * The index of the field a name names without regard to case, which the schema decoder checked is there.
     *
     * @param list<Field> $fields
     */
    public static function indexOf(array $fields, string $name): int
    {
        foreach ($fields as $index => $field) {
            if (Text::sameName($field->name, $name)) {
                return $index;
            }
        }
        throw new \LogicException(\sprintf('No field "%s".', $name));
    }

    /**
     * The layout of each subtype's extension document, by its folded discriminator value.
     *
     * @param list<Subtype> $subtypes
     *
     * @return array<string, self>
     */
    public static function extensions(array $subtypes): array
    {
        $extensions = [];
        foreach ($subtypes as $subtype) {
            $extensions[Text::foldName($subtype->value)] = new self($subtype->fields);
        }
        return $extensions;
    }

    /**
     * The base values of an envelope and its subtype's extension fields; the discriminator is the base document's, or
     * the row's own when the caller read it from the row's columns.
     *
     * @param array<string, self> $extensions
     *
     * @return array{array<int, mixed>, array<array-key, mixed>}
     */
    public static function envelope(
        string $data,
        int $start,
        int $end,
        self $base,
        int $discriminatorIndex,
        array $extensions,
        mixed $discriminator,
    ): array {
        if ($end - $start < 4) {
            throw self::malformed('a polymorphic envelope is shorter than 4 bytes.');
        }
        $baseLength = Binary::i32($data, $start);
        if ($baseLength < 1 || $baseLength > $end - $start - 4) {
            throw self::malformed(\sprintf("an envelope's base length %d does not fit it.", $baseLength));
        }
        $baseEnd = $start + 4 + $baseLength;
        $values = $base->decode($data, $start + 4, $baseEnd);
        $discriminator ??= $values[$discriminatorIndex];
        if (!\is_string($discriminator)) {
            throw self::malformed("a polymorphic value's discriminator is NULL.");
        }
        $level = $extensions[Text::foldName($discriminator)]
            ?? throw self::malformed(\sprintf('the discriminator "%s" names no subtype.', $discriminator));
        if ($baseEnd === $end && $level->count > 0) {
            throw self::malformed(\sprintf('the envelope of a "%s" has no extension document for its subtype\'s fields.', $discriminator));
        }
        return [$values, $level->decodeObject($data, $baseEnd, $end)];
    }

    /**
     * @return \Closure(string, int, int): mixed
     */
    private static function fixedSpan(Field $field): \Closure
    {
        $decode = self::fixedDecoder($field);
        $width = self::fixedWidth($field);
        $type = $field->type->name;
        return static function (string $data, int $start, int $end) use ($decode, $width, $type): mixed {
            if ($end - $start !== $width) {
                throw self::malformed(\sprintf('a %s value is not %d bytes long.', $type, $width ?? 0));
            }
            return $decode($data, $start);
        };
    }

    /**
     * An `ARRAY` payload: `[4 count]` and exactly that many elements, framed by the element's type, or pins when the
     * array is pinned; no element is ever NULL.
     *
     * @return \Closure(string, int, int): mixed
     */
    private static function arraySpan(Field $field): \Closure
    {
        $element = $field->element;
        \assert($element !== null);
        $width = $element->type->width();
        // The pinned flag sits on the ARRAY whose elements are pins; an array of arrays of pins frames its inner
        // arrays as any array of arrays does, and the inner ARRAY carries the flag.
        if ($field->isPinned() && $width !== null) {
            $key = self::fixedValue($element->type);
            $pinWidth = $width + 8;
            return static function (string $data, int $start, int $end) use ($key, $width, $pinWidth): array {
                $count = self::arrayCount($data, $start, $end);
                if ($end - $start !== 4 + $count * $pinWidth) {
                    throw self::malformed("a pinned array's length disagrees with its count.");
                }
                $pins = [];
                for ($index = 0, $position = $start + 4; $index < $count; $index++, $position += $pinWidth) {
                    $pins[] = self::pin($key($data, $position), $data, $position + $width);
                }
                return $pins;
            };
        }
        if ($field->isPinned()) {
            $isText = $element->type === MqlType::STRING;
            return static function (string $data, int $start, int $end) use ($isText): array {
                $count = self::arrayCount($data, $start, $end);
                if ($count > intdiv($end - $start - 4, 12)) {
                    throw self::malformed("a pinned array's count exceeds what its payload holds.");
                }
                $pins = [];
                $position = $start + 4;
                for ($index = 0; $index < $count; $index++) {
                    if ($end - $position < 12) {
                        throw self::malformed('a pin runs past its array.');
                    }
                    $length = Binary::i32($data, $position);
                    if ($length < 0 || $length > $end - $position - 12) {
                        throw self::malformed("a pin's key length runs past its array.");
                    }
                    $raw = substr($data, $position + 4, $length);
                    $pins[] = self::pin($isText ? self::text($raw) : new Bytes($raw), $data, $position + 4 + $length);
                    $position += 12 + $length;
                }
                if ($position !== $end) {
                    throw self::malformed('bytes follow the last pin of an array.');
                }
                return $pins;
            };
        }
        if ($width !== null) {
            $decode = self::fixedValue($element->type);
            return static function (string $data, int $start, int $end) use ($decode, $width): array {
                $count = self::arrayCount($data, $start, $end);
                if ($end - $start !== 4 + $count * $width) {
                    throw self::malformed("a fixed-width array's length is not 4 + count x width.");
                }
                $items = [];
                for ($index = 0, $position = $start + 4; $index < $count; $index++, $position += $width) {
                    $items[] = $decode($data, $position);
                }
                return $items;
            };
        }
        $content = $element->type === MqlType::STRING
            ? static fn(string $data, int $start, int $end): string => self::text(substr($data, $start, $end - $start))
            : self::spanDecoder($element);
        return static function (string $data, int $start, int $end) use ($content): array {
            $count = self::arrayCount($data, $start, $end);
            if ($count > intdiv($end - $start - 4, 4)) {
                throw self::malformed("an array's count exceeds what its payload holds.");
            }
            $items = [];
            $position = $start + 4;
            for ($index = 0; $index < $count; $index++) {
                if ($end - $position < 4) {
                    throw self::malformed("an array element's frame runs past its array.");
                }
                $length = Binary::i32($data, $position);
                if ($length < 0 || $length > $end - $position - 4) {
                    throw self::malformed("an array element's length runs past its array.");
                }
                $items[] = $content($data, $position + 4, $position + 4 + $length);
                $position += 4 + $length;
            }
            if ($position !== $end) {
                throw self::malformed('bytes follow the last element of an array.');
            }
            return $items;
        };
    }

    private static function arrayCount(string $data, int $start, int $end): int
    {
        if ($end - $start < 4) {
            throw self::malformed('an array payload is shorter than its 4-byte count.');
        }
        $count = Binary::i32($data, $start);
        if ($count < 0) {
            throw self::malformed(\sprintf('an array has the negative count %d.', $count));
        }
        return $count;
    }
}
