<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol;

use Mnemic\MqlType;

/**
 * The type tag of a parameter, and of a change notification's typed key.
 */
enum ParameterTag: int
{
    case NULL = 0;
    case STRING = 1;
    case INT32 = 2;
    case INT64 = 3;
    case FLOAT64 = 4;
    case BOOL = 5;
    case GUID = 6;
    case DATETIME = 7;
    case BYTES = 8;
    case DATEONLY = 9;
    case TIMEONLY = 10;
    case DECIMAL = 11;
    case INT8 = 12;
    case INT16 = 13;
    case VECTOR = 14;

    /** The MQL type the tag gives its parameter; NULL has none. */
    public function type(): ?MqlType
    {
        return $this === self::NULL ? null : MqlType::fromName($this->name);
    }

    /** Whether the tag names one of the seven primary-key types, which alone occur in change notifications. */
    public function isKey(): bool
    {
        return match ($this) {
            self::INT8, self::INT16, self::INT32, self::INT64, self::GUID, self::STRING, self::BYTES => true,
            default => false,
        };
    }
}
