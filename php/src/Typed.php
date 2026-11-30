<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

use Mnemic\Exception\ValueException;
use Mnemic\Internal\Float32;
use Mnemic\Protocol\Text;

/**
 * A parameter value bound with a type of the program's choosing, where the PHP type alone does not name the MQL type:
 * a narrow integer (`Typed::int32(7)`), a `FLOAT32`, which travels as the `FLOAT64` holding the same value, or a
 * `DECIMAL` from an int or text. Each factory refuses a value not exactly of its type; a null value binds as NULL.
 */
final readonly class Typed
{
    /** 2^63 as a float, the first float above the int range. */
    private const float INT_LIMIT = 9.2233720368547758E18;

    private function __construct(
        public MqlType $type,
        /** The value in the PHP type the MQL type binds from, or null for NULL. */
        public int|float|bool|string|Decimal|Bytes|Uuid|DateTime|DateOnly|TimeOnly|Vector|null $value,
    ) {}

    /**
     * The value bound as `$type`, refusing a value no exact conversion makes of that type: an int outside the type's
     * range, a float that is no binary32 value as a `FLOAT32`, text that is not strict UTF-8, and any `OBJECT` or
     * `ARRAY`, which no parameter carries.
     */
    public static function of(MqlType $type, mixed $value): self
    {
        if ($value === null) {
            return new self($type, null);
        }
        return match ($type) {
            MqlType::INT8, MqlType::INT16, MqlType::INT32, MqlType::INT64 => self::integer($type, self::int($type, $value)),
            MqlType::FLOAT32 => self::float32(self::number($type, $value)),
            MqlType::FLOAT64 => self::float64(self::number($type, $value)),
            MqlType::DECIMAL => $value instanceof Decimal || \is_int($value) || \is_string($value)
                ? self::decimal($value)
                : throw self::mismatch($type, $value),
            MqlType::BOOL => \is_bool($value) ? new self($type, $value) : throw self::mismatch($type, $value),
            MqlType::STRING => \is_string($value) ? self::string($value) : throw self::mismatch($type, $value),
            MqlType::BYTES => $value instanceof Bytes || \is_string($value)
                ? self::bytes($value)
                : throw self::mismatch($type, $value),
            MqlType::GUID => $value instanceof Uuid || \is_string($value)
                ? self::guid($value)
                : throw self::mismatch($type, $value),
            MqlType::DATETIME => $value instanceof DateTime || $value instanceof \DateTimeInterface
                ? self::dateTime($value)
                : throw self::mismatch($type, $value),
            MqlType::DATEONLY => $value instanceof DateOnly ? new self($type, $value) : throw self::mismatch($type, $value),
            MqlType::TIMEONLY => $value instanceof TimeOnly ? new self($type, $value) : throw self::mismatch($type, $value),
            MqlType::VECTOR => $value instanceof Vector || \is_array($value)
                ? self::vector($value)
                : throw self::mismatch($type, $value),
            MqlType::OBJECT, MqlType::ARRAY => throw new ValueException(\sprintf(
                'No parameter carries an %s: write it in the statement as a document literal, with parameters for its scalars.',
                $type->name,
            )),
        };
    }

    public static function bool(bool $value): self
    {
        return new self(MqlType::BOOL, $value);
    }

    public static function int8(int $value): self
    {
        return self::integer(MqlType::INT8, $value);
    }

    public static function int16(int $value): self
    {
        return self::integer(MqlType::INT16, $value);
    }

    public static function int32(int $value): self
    {
        return self::integer(MqlType::INT32, $value);
    }

    public static function int64(int $value): self
    {
        return self::integer(MqlType::INT64, $value);
    }

    /**
     * A `FLOAT32`, sent as the `FLOAT64` that holds the same value, since no parameter tag carries a `FLOAT32`. A float
     * that is no binary32 value exactly, such as 0.1, is refused unless `$nearest` asks for the nearest one.
     */
    public static function float32(float|int $value, bool $nearest = false): self
    {
        $float = self::exactFloat(MqlType::FLOAT32, $value);
        $rounded = Float32::nearest($float);
        if (is_nan($float)) {
            return new self(MqlType::FLOAT32, $float);
        }
        if (is_finite($float) && !is_finite($rounded)) {
            throw new ValueException(\sprintf('%s lies beyond the FLOAT32 range.', var_export($value, true)));
        }
        if (!$nearest && $rounded !== $float) {
            throw new ValueException(\sprintf(
                '%s is no FLOAT32 value exactly; Typed::float32(..., nearest: true) rounds it to the nearest.',
                var_export($value, true),
            ));
        }
        return new self(MqlType::FLOAT32, $rounded);
    }

    public static function float64(float|int $value): self
    {
        return new self(MqlType::FLOAT64, self::exactFloat(MqlType::FLOAT64, $value));
    }

    /** A `DECIMAL` of a decimal, an int or the text of a decimal number, its scale as written. */
    public static function decimal(Decimal|int|string $value): self
    {
        return new self(MqlType::DECIMAL, Decimal::of($value));
    }

    /** A `STRING`, which is strict UTF-8 or refused. */
    public static function string(string $value): self
    {
        if (!Text::isUtf8($value)) {
            throw new ValueException('A STRING is strict UTF-8, and this text is not.');
        }
        return new self(MqlType::STRING, $value);
    }

    /** A `BYTES` value of bytes, or of a byte string as it is. */
    public static function bytes(Bytes|string $value): self
    {
        return new self(MqlType::BYTES, $value instanceof Bytes ? $value : new Bytes($value));
    }

    /** A `GUID` of a UUID or its text. */
    public static function guid(Uuid|string $value): self
    {
        return new self(MqlType::GUID, $value instanceof Uuid ? $value : Uuid::parse($value));
    }

    /** A `DATETIME` of a value, or of a PHP date and time it holds exactly. */
    public static function dateTime(DateTime|\DateTimeInterface $value): self
    {
        return new self(MqlType::DATETIME, $value instanceof DateTime ? $value : DateTime::fromDateTimeInterface($value));
    }

    public static function dateOnly(DateOnly $value): self
    {
        return new self(MqlType::DATEONLY, $value);
    }

    public static function timeOnly(TimeOnly $value): self
    {
        return new self(MqlType::TIMEONLY, $value);
    }

    /**
     * A `VECTOR` of a vector, or of a list of components that are each a binary32 value exactly.
     *
     * @param Vector|array<array-key, mixed> $value
     */
    public static function vector(Vector|array $value): self
    {
        return new self(MqlType::VECTOR, $value instanceof Vector ? $value : new Vector($value));
    }

    private static function integer(MqlType $type, int $value): self
    {
        [$low, $high] = match ($type) {
            MqlType::INT8 => [-0x80, 0x7F],
            MqlType::INT16 => [-0x8000, 0x7FFF],
            MqlType::INT32 => [-0x80000000, 0x7FFFFFFF],
            default => [\PHP_INT_MIN, \PHP_INT_MAX],
        };
        if ($value < $low || $value > $high) {
            throw new ValueException(\sprintf('%d is outside the %s range %d to %d.', $value, $type->name, $low, $high));
        }
        return new self($type, $value);
    }

    private static function int(MqlType $type, mixed $value): int
    {
        return \is_int($value) ? $value : throw self::mismatch($type, $value);
    }

    private static function number(MqlType $type, mixed $value): float|int
    {
        return \is_int($value) || \is_float($value) ? $value : throw self::mismatch($type, $value);
    }

    /** The float of a number, refusing an int no float holds exactly. */
    private static function exactFloat(MqlType $type, float|int $value): float
    {
        if (\is_float($value)) {
            return $value;
        }
        $float = (float) $value;
        if ($float >= self::INT_LIMIT || (int) $float !== $value) {
            throw new ValueException(\sprintf('%d is not exactly a %s.', $value, $type->name));
        }
        return $float;
    }

    private static function mismatch(MqlType $type, mixed $value): ValueException
    {
        return new ValueException(\sprintf('A %s cannot be bound as %s exactly.', get_debug_type($value), $type->name));
    }
}
