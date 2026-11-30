<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Model\Internal;

use Mnemic\Bytes;
use Mnemic\DateOnly;
use Mnemic\DateTime;
use Mnemic\Decimal;
use Mnemic\Exception\ShapeException;
use Mnemic\Internal\Float32;
use Mnemic\Model\Decoder;
use Mnemic\MqlType;
use Mnemic\PinnedReference;
use Mnemic\TimeOnly;
use Mnemic\Uuid;
use Mnemic\Vector;

/**
 * What one field's values are, the levels of `ARRAY` around them aside: a scalar of an MQL type, a vector, a pinned
 * reference, an enum's member, a model's `OBJECT` or an `OBJECT` kept as its array; and the checks that hold a
 * decoded value to it.
 *
 * @internal
 */
final readonly class Spec
{
    public const int SCALAR = 0;
    public const int VECTOR = 1;
    public const int PINNED = 2;
    public const int ENUM = 3;
    public const int MODEL = 4;
    public const int OBJECT = 5;

    /** The value classes and the MQL type each one holds. */
    public const array VALUE_CLASSES = [
        Decimal::class => MqlType::DECIMAL,
        Uuid::class => MqlType::GUID,
        DateTime::class => MqlType::DATETIME,
        DateOnly::class => MqlType::DATEONLY,
        TimeOnly::class => MqlType::TIMEONLY,
        Bytes::class => MqlType::BYTES,
        Vector::class => MqlType::VECTOR,
    ];

    /**
     * @param int               $kind       one of the kinds above
     * @param ?MqlType          $type       a scalar's type, a pinned reference's key's, an enum's underlying type
     * @param class-string|null $class      the model or the enum
     * @param int               $levels     the levels of `ARRAY` around each value
     * @param ?int              $dimensions a vector's dimensions
     */
    public function __construct(
        public int $kind,
        public ?MqlType $type = null,
        public ?string $class = null,
        public int $levels = 0,
        public ?int $dimensions = null,
    ) {}

    /** A value, never NULL here, held to the spec at the levels given; what the model holds of it. */
    public function convert(mixed $value, string $path, int $levels): mixed
    {
        if ($levels === 0) {
            return $this->one($value, $path);
        }
        if (!\is_array($value)) {
            throw new ShapeException($path, \sprintf('is %s, not an ARRAY.', self::describe($value)));
        }
        if (!array_is_list($value)) {
            throw new ShapeException($path, 'is an array of keys, not an ARRAY.');
        }
        $elements = [];
        foreach ($value as $index => $element) {
            $at = $path . '[' . $index . ']';
            if ($element === null) {
                throw new ShapeException($at, 'is NULL, which no element is.');
            }
            $elements[] = $this->convert($element, $at, $levels - 1);
        }
        return $elements;
    }

    private function one(mixed $value, string $path): mixed
    {
        switch ($this->kind) {
            case self::PINNED:
                if (!$value instanceof PinnedReference) {
                    throw new ShapeException($path, \sprintf('is %s, not a pinned reference.', self::describe($value)));
                }
                if ($this->type !== null) {
                    self::scalar($this->type, $value->key, $path . '.key');
                }
                return $value;
            case self::ENUM:
                return $this->member($value, $path);
            case self::MODEL:
                if (!\is_array($value)) {
                    throw new ShapeException($path, \sprintf('is %s, not an OBJECT.', self::describe($value)));
                }
                \assert($this->class !== null);
                return Decoder::of($this->class)->object($value, $path);
            case self::OBJECT:
                if (!\is_array($value)) {
                    throw new ShapeException($path, \sprintf('is %s, not an OBJECT.', self::describe($value)));
                }
                return $value;
            case self::VECTOR:
                if (!$value instanceof Vector) {
                    throw new ShapeException($path, \sprintf('is %s, not a VECTOR.', self::describe($value)));
                }
                if ($this->dimensions !== null && \count($value) !== $this->dimensions) {
                    throw new ShapeException($path, \sprintf('has %d dimensions, not the %d of its VECTOR.', \count($value), $this->dimensions));
                }
                return $value;
            default:
                \assert($this->type !== null);
                self::scalar($this->type, $value, $path);
                return $value;
        }
    }

    /** The enum member a value names, the value held to the enum's underlying type first. */
    private function member(mixed $value, string $path): \BackedEnum
    {
        $enum = $this->class;
        \assert($enum !== null && is_subclass_of($enum, \BackedEnum::class));
        if ($this->type === MqlType::GUID) {
            if (!$value instanceof Uuid) {
                throw new ShapeException($path, \sprintf('is %s, not a GUID.', self::describe($value)));
            }
            $key = $value->toString();
        } else {
            \assert($this->type !== null);
            self::scalar($this->type, $value, $path);
            \assert(\is_int($value) || \is_string($value));
            $key = $value;
        }
        $member = $enum::tryFrom($key);
        if ($member === null) {
            throw new ShapeException($path, \sprintf('is %s, which no member of %s names.', $key, self::shortName($enum)));
        }
        return $member;
    }

    /** Holds a value to a scalar MQL type: the PHP type it decodes to, and an integer's or a FLOAT32's range. */
    public static function scalar(MqlType $type, mixed $value, string $path): void
    {
        $range = match ($type) {
            MqlType::INT8 => [-128, 127],
            MqlType::INT16 => [-32_768, 32_767],
            MqlType::INT32 => [-2_147_483_648, 2_147_483_647],
            MqlType::INT64 => [\PHP_INT_MIN, \PHP_INT_MAX],
            default => null,
        };
        if ($range !== null) {
            if (!\is_int($value)) {
                throw new ShapeException($path, \sprintf('is %s, not %s.', self::describe($value), self::article($type->name)));
            }
            if ($value < $range[0] || $value > $range[1]) {
                throw new ShapeException($path, \sprintf('is %d, outside %s.', $value, $type->name));
            }
            return;
        }
        $holds = match ($type) {
            MqlType::BOOL => \is_bool($value),
            MqlType::FLOAT32, MqlType::FLOAT64 => \is_float($value),
            MqlType::STRING => \is_string($value),
            MqlType::DECIMAL => $value instanceof Decimal,
            MqlType::GUID => $value instanceof Uuid,
            MqlType::DATETIME => $value instanceof DateTime,
            MqlType::DATEONLY => $value instanceof DateOnly,
            MqlType::TIMEONLY => $value instanceof TimeOnly,
            MqlType::BYTES => $value instanceof Bytes,
            MqlType::VECTOR => $value instanceof Vector,
            MqlType::OBJECT, MqlType::ARRAY => \is_array($value),
        };
        if (!$holds) {
            throw new ShapeException($path, \sprintf('is %s, not %s.', self::describe($value), self::article($type->name)));
        }
        if ($type === MqlType::FLOAT32 && \is_float($value) && !Float32::isExact($value)) {
            throw new ShapeException($path, \sprintf('is %s, which no FLOAT32 holds.', var_export($value, true)));
        }
    }

    /** The PHP type of a value, with its article: `an int`, `a Mnemic\Decimal`. */
    public static function describe(mixed $value): string
    {
        return self::article(get_debug_type($value));
    }

    /** A class's name without its namespace. */
    public static function shortName(string $class): string
    {
        $at = strrpos($class, '\\');
        return $at === false ? $class : substr($class, $at + 1);
    }

    private static function article(string $noun): string
    {
        return (str_contains('aeiouAEIOU', $noun[0]) ? 'an ' : 'a ') . $noun;
    }
}
