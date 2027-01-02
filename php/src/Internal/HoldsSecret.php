<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal;

/**
 * One secret of an object, read as its property named `SECRET`, which no `var_dump`, `print_r`, `var_export` or
 * `json_encode` of the object shows, and with which `serialize` refuses it: PHP keeps the value of a
 * `\SensitiveParameterValue` out of all of them.
 *
 * @internal
 */
trait HoldsSecret
{
    private readonly ?\SensitiveParameterValue $secret;

    public function __get(string $name): ?string
    {
        if ($name !== self::SECRET) {
            throw new \LogicException(\sprintf('%s has no property $%s.', self::class, $name));
        }
        $value = $this->secret?->getValue();
        \assert($value === null || \is_string($value));
        return $value;
    }

    public function __isset(string $name): bool
    {
        return $name === self::SECRET && $this->secret !== null;
    }

    private static function hidden(#[\SensitiveParameter] ?string $value): ?\SensitiveParameterValue
    {
        return $value === null ? null : new \SensitiveParameterValue($value);
    }
}
