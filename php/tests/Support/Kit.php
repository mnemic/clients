<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support;

use Mnemic\Bytes;
use Mnemic\DateOnly;
use Mnemic\DateTime;
use Mnemic\Decimal;
use Mnemic\Internal\Float32;
use Mnemic\MqlType;
use Mnemic\PinnedReference;
use Mnemic\Protocol\Feature;
use Mnemic\Protocol\Schema\Field;
use Mnemic\TimeOnly;
use Mnemic\Uuid;
use Mnemic\Vector;

/**
 * The pinned conformance kit, read from `spec/Protocol/Conformance/` when the tests run, and its canonical values as
 * the client's values, compared as the conformance page compares them.
 */
final class Kit
{
    /** @var array<string, array<string, mixed>> */
    private static array $files = [];

    private function __construct() {}

    /** The folder of the kit the manual commit `spec/` pins. */
    public static function folder(): string
    {
        return \dirname(__DIR__, 3) . '/spec/Protocol/Conformance';
    }

    /**
     * @return array<string, mixed>
     */
    public static function load(string $file): array
    {
        if (!isset(self::$files[$file])) {
            $text = file_get_contents(self::folder() . '/' . $file);
            if ($text === false) {
                throw new \RuntimeException(\sprintf('The kit file %s cannot be read; check out spec/.', $file));
            }
            $data = json_decode($text, true, 512, \JSON_THROW_ON_ERROR | \JSON_BIGINT_AS_STRING);
            if (!\is_array($data)) {
                throw new \RuntimeException(\sprintf('The kit file %s holds no object.', $file));
            }
            /** @var array<string, mixed> $data */
            self::$files[$file] = $data;
        }
        return self::$files[$file];
    }

    /**
     * The entries of one array of a kit file, each an object, but those whose `requires` names a feature the core does
     * not read.
     *
     * @return list<array<string, mixed>>
     */
    public static function entries(string $file, string $member): array
    {
        $entries = self::load($file)[$member] ?? null;
        if (!\is_array($entries) || !array_is_list($entries)) {
            throw new \RuntimeException(\sprintf('%s has no array %s.', $file, $member));
        }
        $result = [];
        $read = array_column(Feature::cases(), 'name');
        foreach ($entries as $entry) {
            $entry = self::object($entry);
            if (array_diff(array_map(self::string(...), self::list($entry['requires'] ?? [])), $read) === []) {
                $result[] = $entry;
            }
        }
        return $result;
    }

    /**
     * Data provider rows of the entries of one array, named by each entry's member `$name`.
     *
     * @return array<string, array{array<string, mixed>}>
     */
    public static function cases(string $file, string $member, string $name = 'name'): array
    {
        $cases = [];
        foreach (self::entries($file, $member) as $entry) {
            $cases[self::string($entry[$name] ?? null)] = [$entry];
        }
        return $cases;
    }

    /**
     * @return array<string, mixed>
     */
    public static function object(mixed $value): array
    {
        if (!\is_array($value)) {
            throw new \RuntimeException('A kit entry is no object.');
        }
        /** @var array<string, mixed> $value */
        return $value;
    }

    /**
     * @return list<mixed>
     */
    public static function list(mixed $value): array
    {
        if (!\is_array($value) || !array_is_list($value)) {
            throw new \RuntimeException('A kit entry is no array.');
        }
        return $value;
    }

    public static function string(mixed $value): string
    {
        if (!\is_string($value)) {
            throw new \RuntimeException(\sprintf('A kit entry is %s, not a string.', get_debug_type($value)));
        }
        return $value;
    }

    public static function int(mixed $value): int
    {
        if (!\is_int($value)) {
            throw new \RuntimeException(\sprintf('A kit entry is %s, not an int.', get_debug_type($value)));
        }
        return $value;
    }

    /** The bytes of the kit's lowercase hexadecimal text. */
    public static function bytes(mixed $hex): string
    {
        $bytes = hex2bin(self::string($hex));
        if ($bytes === false) {
            throw new \RuntimeException('A kit byte string is no hexadecimal text.');
        }
        return $bytes;
    }

    /** The float of the kit's float text: the shortest decimal, `NaN`, `Infinity` or `-Infinity`. */
    public static function float(mixed $text): float
    {
        return match ($text = self::string($text)) {
            'NaN' => \NAN,
            'Infinity' => \INF,
            '-Infinity' => -\INF,
            default => (float) $text,
        };
    }

    /** The client's value of a kit value in canonical form, by its MQL type's name. */
    public static function value(string $type, mixed $value): mixed
    {
        if ($value === null || $type === 'NULL') {
            return null;
        }
        return match (MqlType::fromName($type)) {
            MqlType::INT8, MqlType::INT16, MqlType::INT32 => self::int($value),
            MqlType::INT64 => self::int64($value),
            MqlType::FLOAT64 => self::float($value),
            MqlType::FLOAT32 => Float32::nearest(self::float($value)),
            MqlType::DECIMAL => Decimal::parse(self::string($value)),
            MqlType::BOOL => \is_bool($value) ? $value : throw new \RuntimeException('A kit BOOL is no boolean.'),
            MqlType::GUID => Uuid::parse(self::string($value)),
            MqlType::DATETIME => DateTime::parse(self::string($value)),
            MqlType::DATEONLY => DateOnly::parse(self::string($value)),
            MqlType::TIMEONLY => TimeOnly::parse(self::string($value)),
            MqlType::STRING => self::string($value),
            MqlType::BYTES => Bytes::fromHex(self::string($value)),
            MqlType::VECTOR => new Vector(array_map(
                static fn(mixed $component): float => Float32::nearest(self::float($component)),
                self::list($value),
            )),
            MqlType::OBJECT, MqlType::ARRAY => throw new \RuntimeException('Objects and arrays need their field.'),
        };
    }

    public static function int64(mixed $value): int
    {
        $text = self::string($value);
        if (preg_match('/\A-?\d+\z/', $text) !== 1 || (string) (int) $text !== $text) {
            throw new \RuntimeException(\sprintf('"%s" is no INT64 text.', $text));
        }
        return (int) $text;
    }

    /** A kit value of a result column or nested field, read by the field the schema declares. */
    public static function fieldValue(Field $field, mixed $value): mixed
    {
        if ($value === null) {
            return null;
        }
        if ($field->type === MqlType::ARRAY) {
            $element = $field->element;
            \assert($element !== null);
            $items = [];
            foreach (self::list($value) as $item) {
                $items[] = $field->isPinned() ? self::pin($element, $item) : self::fieldValue($element, $item);
            }
            return $items;
        }
        if ($field->isPinned()) {
            return self::pin($field, $value);
        }
        if ($field->type === MqlType::OBJECT) {
            $nested = [];
            foreach ($field->fields as $child) {
                $nested[$child->name] = $child;
            }
            foreach ($field->subtypes as $subtype) {
                foreach ($subtype->fields as $extension) {
                    $nested[$extension->name] = $extension;
                }
            }
            $result = [];
            foreach (self::object($value) as $name => $item) {
                $child = $nested[$name] ?? throw new \RuntimeException(\sprintf('No field %s.', $name));
                $result[$name] = self::fieldValue($child, $item);
            }
            return $result;
        }
        return self::value($field->type->name, $value);
    }

    /** A pinned reference's canonical form: an object of the key, the member that is not `Revision`, and the revision. */
    public static function pin(Field $field, mixed $value): PinnedReference
    {
        $object = self::object($value);
        $keys = array_values(array_filter(array_keys($object), static fn(int|string $name): bool => $name !== 'Revision'));
        if (\count($keys) !== 1) {
            throw new \RuntimeException('A kit pin has more than its key and its revision.');
        }
        $key = self::value($field->type->name, $object[$keys[0]]);
        if (!\is_int($key) && !\is_string($key) && !$key instanceof Uuid && !$key instanceof Bytes) {
            throw new \RuntimeException('A kit pin has a key of no key type.');
        }
        return new PinnedReference($key, self::int64($object['Revision'] ?? null));
    }

    /**
     * The kit's comparison of values: floats by their bits with every NaN alike, so `-0` and `0` differ; decimals by
     * sign, unscaled value and scale; datetimes by instant and offset; objects by their fields in order.
     */
    public static function same(mixed $left, mixed $right): bool
    {
        if (\is_float($left) && \is_float($right)) {
            if (is_nan($left) || is_nan($right)) {
                return is_nan($left) && is_nan($right);
            }
            return pack('e', $left) === pack('e', $right);
        }
        if ($left instanceof Decimal && $right instanceof Decimal) {
            return $left->equals($right);
        }
        if ($left instanceof DateTime && $right instanceof DateTime) {
            return $left->equals($right);
        }
        if ($left instanceof Vector && $right instanceof Vector) {
            return $left->equals($right);
        }
        if ($left instanceof PinnedReference && $right instanceof PinnedReference) {
            return $left->revision === $right->revision && self::same($left->key, $right->key);
        }
        if (\is_object($left) && \is_object($right)) {
            return match (true) {
                $left instanceof Uuid && $right instanceof Uuid => $left->equals($right),
                $left instanceof Bytes && $right instanceof Bytes => $left->equals($right),
                $left instanceof DateOnly && $right instanceof DateOnly => $left->equals($right),
                $left instanceof TimeOnly && $right instanceof TimeOnly => $left->equals($right),
                default => false,
            };
        }
        if (\is_array($left) && \is_array($right)) {
            if (array_keys($left) !== array_keys($right)) {
                return false;
            }
            foreach ($left as $key => $item) {
                if (!self::same($item, $right[$key])) {
                    return false;
                }
            }
            return true;
        }
        return $left === $right;
    }

    /** The UTF-8 bytes of a code point. */
    public static function chr(int $code): string
    {
        return match (true) {
            $code < 0x80 => \chr($code),
            $code < 0x800 => \chr(0xC0 | ($code >> 6)) . \chr(0x80 | ($code & 0x3F)),
            $code < 0x10000 => \chr(0xE0 | ($code >> 12)) . \chr(0x80 | (($code >> 6) & 0x3F)) . \chr(0x80 | ($code & 0x3F)),
            default => \chr(0xF0 | ($code >> 18)) . \chr(0x80 | (($code >> 12) & 0x3F)) . \chr(0x80 | (($code >> 6) & 0x3F))
                . \chr(0x80 | ($code & 0x3F)),
        };
    }

    /** A value printed for a failure message. */
    public static function show(mixed $value): string
    {
        return var_export(self::plain($value), true);
    }

    private static function plain(mixed $value): mixed
    {
        if (\is_array($value)) {
            return array_map(self::plain(...), $value);
        }
        if ($value instanceof Bytes) {
            return 'Bytes(' . $value->toHex() . ')';
        }
        if ($value instanceof Vector) {
            return ['Vector' => $value->components];
        }
        if ($value instanceof PinnedReference) {
            return ['Pin' => self::plain($value->key), 'Revision' => $value->revision];
        }
        if ($value instanceof \Stringable) {
            return $value::class . '(' . $value . ')';
        }
        if (\is_float($value)) {
            return bin2hex(pack('e', $value)) . ' ' . var_export($value, true);
        }
        return $value;
    }
}
