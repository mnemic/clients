<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

use Mnemic\Exception\ValueException;

/**
 * An MQL type, each case named as MQL declares the type, its value the type byte of a result schema.
 */
enum MqlType: int
{
    case BOOL = 0x00;
    case INT32 = 0x01;
    case INT64 = 0x02;
    case FLOAT64 = 0x03;
    case DECIMAL = 0x04;
    case GUID = 0x05;
    case DATETIME = 0x06;
    case DATEONLY = 0x07;
    case TIMEONLY = 0x08;
    case INT8 = 0x09;
    case INT16 = 0x0A;
    case FLOAT32 = 0x0B;
    case STRING = 0x0C;
    case BYTES = 0x0D;
    case OBJECT = 0x0E;
    case ARRAY = 0x0F;
    case VECTOR = 0x10;

    /**
     * The type MQL declares by this name, such as `DATETIME`, in any case; a name MQL declares no type by is refused.
     */
    public static function fromName(string $name): self
    {
        $upper = strtoupper($name);
        foreach (self::cases() as $type) {
            if ($type->name === $upper) {
                return $type;
            }
        }
        throw new ValueException(\sprintf('%s is no MQL type.', $name));
    }

    /**
     * The width of a value in a row's fixed-width region, or null for a type of the variable-width region.
     */
    public function width(): ?int
    {
        return match ($this) {
            self::BOOL, self::INT8 => 1,
            self::INT16 => 2,
            self::INT32, self::FLOAT32, self::DATEONLY => 4,
            self::INT64, self::FLOAT64, self::TIMEONLY => 8,
            self::DATETIME => 10,
            self::DECIMAL, self::GUID => 16,
            self::STRING, self::BYTES, self::OBJECT, self::ARRAY, self::VECTOR => null,
        };
    }
}
