<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol;

use Mnemic\Bytes;
use Mnemic\DateOnly;
use Mnemic\DateTime;
use Mnemic\Decimal;
use Mnemic\Exception\ProtocolException;
use Mnemic\Exception\ValueException;
use Mnemic\Internal\Binary;
use Mnemic\MqlType;
use Mnemic\Protocol\Internal\Reader;
use Mnemic\Protocol\Internal\Values;
use Mnemic\TimeOnly;
use Mnemic\Typed;
use Mnemic\Uuid;
use Mnemic\Vector;

/**
 * Parameter tags: the type byte and the value bytes of each parameter an ExecuteMql carries, and of change keys.
 *
 * A PHP value binds by its type, never by its value: null as NULL, bool as `BOOL`, int as `INT64` (PHP has one integer
 * type), float as `FLOAT64`, string as `STRING` (strict UTF-8, or refused), `Bytes` as `BYTES`, `Decimal` as `DECIMAL`
 * with its scale, `Uuid` as `GUID`, `DateTime` and any `\DateTimeInterface` it holds exactly as `DATETIME`, `DateOnly`
 * and `TimeOnly` as theirs, and `Vector` as `VECTOR`. `Typed` names the type where the PHP type does not: a narrow
 * integer, a `FLOAT32` or a `DECIMAL` of an int. Anything else is refused: objects, arrays and pinned references are
 * written in the statement's text, with parameters for their scalars.
 */
final class Parameters
{
    public const int MAX_PARAMETERS = 0xFFFF;
    public const int MAX_NAME_BYTES = 0xFF;
    private const int MAX_LENGTH = 0x7FFFFFFF;

    private function __construct() {}

    /**
     * The tag and the value bytes a PHP value binds as; a value no tag carries exactly is refused.
     *
     * @return array{int, string}
     */
    public static function encode(mixed $value): array
    {
        return match (true) {
            $value === null => [ParameterTag::NULL->value, ''],
            $value instanceof Typed => self::encodeTyped($value),
            \is_bool($value) => [ParameterTag::BOOL->value, $value ? "\x01" : "\x00"],
            \is_int($value) => [ParameterTag::INT64->value, Binary::packI64($value)],
            \is_float($value) => [ParameterTag::FLOAT64->value, Binary::packFloat64($value)],
            \is_string($value) => [ParameterTag::STRING->value, self::string($value)],
            $value instanceof Bytes => [ParameterTag::BYTES->value, self::lengthPrefixed($value->bytes, 'A BYTES parameter')],
            $value instanceof Decimal => [ParameterTag::DECIMAL->value, Values::encodeDecimal($value)],
            $value instanceof Uuid => [ParameterTag::GUID->value, $value->bytes],
            $value instanceof DateTime => [ParameterTag::DATETIME->value, Values::encodeDateTime($value)],
            $value instanceof \DateTimeInterface => [
                ParameterTag::DATETIME->value,
                Values::encodeDateTime(DateTime::fromDateTimeInterface($value)),
            ],
            $value instanceof DateOnly => [ParameterTag::DATEONLY->value, Values::encodeDate($value)],
            $value instanceof TimeOnly => [ParameterTag::TIMEONLY->value, Values::encodeTime($value)],
            $value instanceof Vector => [ParameterTag::VECTOR->value, self::vector($value)],
            default => throw new ValueException(\sprintf(
                'A value of type %s has no MQL parameter encoding. Objects, arrays and pinned references are written in the '
                . "statement's text, with parameters for their scalars; Mnemic\\Typed names a type explicitly.",
                get_debug_type($value),
            )),
        };
    }

    /**
     * The `paramCount` and the parameter entries of an ExecuteMql body, in the order the array holds them. A name PHP
     * keeps as an int key, as it keeps `'1'`, is that name's text.
     *
     * @param array<array-key, mixed> $parameters
     */
    public static function encodeAll(array $parameters): string
    {
        $count = \count($parameters);
        if ($count > self::MAX_PARAMETERS) {
            throw new ValueException(\sprintf('A request carries at most 65535 parameters, not %d.', $count));
        }
        $body = Binary::packU16($count);
        foreach ($parameters as $name => $value) {
            $name = (string) $name;
            if (!Text::isUtf8($name)) {
                throw new ValueException('A parameter name is strict UTF-8, and one is not.');
            }
            if (\strlen($name) > self::MAX_NAME_BYTES) {
                throw new ValueException(\sprintf('The parameter name %s is %d bytes of UTF-8, above 255.', $name, \strlen($name)));
            }
            try {
                [$tag, $bytes] = self::encode($value);
            } catch (ValueException $error) {
                throw new ValueException(\sprintf('Parameter @%s: %s', $name, $error->getMessage()), 0, $error);
            }
            $body .= \chr(\strlen($name)) . $name . \chr($tag) . $bytes;
        }
        return $body;
    }

    /**
     * The value of `$tag`'s bytes, read from `$reader` with every range rule of the tag's type; an unknown tag, a value
     * cut short or outside its range is malformed.
     */
    public static function decode(int $tag, Reader $reader): mixed
    {
        $what = 'A parameter value';
        return match (ParameterTag::tryFrom($tag)) {
            ParameterTag::NULL => null,
            ParameterTag::STRING => $reader->textI32('a STRING value'),
            ParameterTag::INT32 => $reader->i32('an INT32 value'),
            ParameterTag::INT64 => $reader->i64('an INT64 value'),
            ParameterTag::FLOAT64 => $reader->float64('a FLOAT64 value'),
            ParameterTag::BOOL => $reader->marker('a BOOL value'),
            ParameterTag::GUID => $reader->guid('a GUID value'),
            ParameterTag::DATETIME => Values::decodeDateTime($reader->take(10, 'a DATETIME value'), 0, $what),
            ParameterTag::BYTES => new Bytes($reader->bytesI32('a BYTES value')),
            ParameterTag::DATEONLY => Values::decodeDate($reader->take(4, 'a DATEONLY value'), 0, $what),
            ParameterTag::TIMEONLY => Values::decodeTime($reader->take(8, 'a TIMEONLY value'), 0, $what),
            ParameterTag::DECIMAL => Values::decodeDecimal($reader->take(16, 'a DECIMAL value'), 0, $what),
            ParameterTag::INT8 => ($byte = $reader->u8('an INT8 value')) > 127 ? $byte - 256 : $byte,
            ParameterTag::INT16 => $reader->i16('an INT16 value'),
            ParameterTag::VECTOR => self::decodeVector($reader),
            null => throw new ProtocolException(\sprintf('%d is no parameter tag.', $tag)),
        };
    }

    /**
     * @return array{int, string}
     */
    private static function encodeTyped(Typed $typed): array
    {
        $value = $typed->value;
        if ($value === null) {
            return [ParameterTag::NULL->value, ''];
        }
        return match ($typed->type) {
            MqlType::INT8 => [ParameterTag::INT8->value, \chr(self::integer($value) & 0xFF)],
            MqlType::INT16 => [ParameterTag::INT16->value, Binary::packI16(self::integer($value))],
            MqlType::INT32 => [ParameterTag::INT32->value, Binary::packI32(self::integer($value))],
            MqlType::INT64 => [ParameterTag::INT64->value, Binary::packI64(self::integer($value))],
            // No tag carries a FLOAT32: the FLOAT64 that holds the same value exactly stands for it.
            MqlType::FLOAT32, MqlType::FLOAT64 => [ParameterTag::FLOAT64->value, Binary::packFloat64(self::float($value))],
            default => self::encode($value),
        };
    }

    private static function integer(mixed $value): int
    {
        \assert(\is_int($value));
        return $value;
    }

    private static function float(mixed $value): float
    {
        \assert(\is_float($value));
        return $value;
    }

    private static function string(string $value): string
    {
        if (!Text::isUtf8($value)) {
            throw new ValueException('A STRING is strict UTF-8, and this text is not; bind bytes as Mnemic\Bytes.');
        }
        return self::lengthPrefixed($value, 'A STRING parameter');
    }

    private static function lengthPrefixed(string $data, string $what): string
    {
        if (\strlen($data) > self::MAX_LENGTH) {
            throw new ValueException(\sprintf('%s is %d bytes, more than a 32-bit length holds.', $what, \strlen($data)));
        }
        return Binary::packI32(\strlen($data)) . $data;
    }

    private static function vector(Vector $value): string
    {
        return Binary::packI32(\count($value)) . $value->toBytes();
    }

    private static function decodeVector(Reader $reader): Vector
    {
        $count = $reader->i32('a VECTOR dimension');
        if ($count < 1 || $count > Values::MAX_VECTOR_DIMENSIONS) {
            throw new ProtocolException(\sprintf('A VECTOR value has %d components, outside 1 to 32768.', $count));
        }
        return Values::decodeVector($reader->take(4 * $count, 'a VECTOR value'), 0, $count, 'A VECTOR value');
    }
}
