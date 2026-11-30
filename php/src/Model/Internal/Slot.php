<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Model\Internal;

/**
 * One constructor parameter of a model: the column or field it holds, by name, what its values are, whether it may be
 * NULL and whether it is its subtype's own field.
 *
 * @internal
 */
final readonly class Slot
{
    public function __construct(
        public string $name,
        public Spec $spec,
        public bool $nullable,
        public bool $extension,
    ) {}

    /** A value of the field, NULL included, held to the slot. */
    public function convert(mixed $value, string $path): mixed
    {
        if ($value === null) {
            if (!$this->nullable) {
                throw new \Mnemic\Exception\ShapeException($path, 'is NULL, which the field is not.');
            }
            return null;
        }
        return $this->spec->convert($value, $path, $this->spec->levels);
    }
}
