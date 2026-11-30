<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol\Schema;

use Mnemic\MqlType;
use Mnemic\Uuid;

/**
 * One column of a result, or one nested field, element or extension field of one, with what its declaration says.
 */
final readonly class Field
{
    /**
     * @param int                $flags      the flags word, of `FieldFlags` bits
     * @param list<Field>        $fields     an `OBJECT`'s nested fields
     * @param list<Subtype>      $subtypes   a polymorphic value's subtypes
     * @param list<ObjectCheck>  $checks     the checks an `OBJECT` carries from its named type
     */
    public function __construct(
        public string $name,
        public MqlType $type,
        public int $flags,
        /** The CreatedBy marker: the field holds a row's CreatedBy attribution bytes. */
        public bool $createdBy = false,
        /** A `VECTOR`'s dimension. */
        public ?int $dimensions = null,
        public array $fields = [],
        /** An `ARRAY`'s element field. */
        public ?Field $element = null,
        public ?Reference $reference = null,
        public ?Uuid $enumId = null,
        public ?Uuid $typeId = null,
        public ?string $discriminator = null,
        public array $subtypes = [],
        public ?string $default = null,
        public ?Computed $computed = null,
        public array $checks = [],
    ) {}

    /** Whether every bit of `$flags` is set. */
    public function has(int $flags): bool
    {
        return ($this->flags & $flags) === $flags;
    }

    public function isNullable(): bool
    {
        return $this->has(FieldFlags::NULLABLE);
    }

    public function isPrimaryKey(): bool
    {
        return $this->has(FieldFlags::PRIMARY_KEY);
    }

    public function isPolymorphic(): bool
    {
        return $this->has(FieldFlags::POLYMORPHIC);
    }

    public function isPinned(): bool
    {
        return $this->has(FieldFlags::PINNED);
    }

    public function isEngineManaged(): bool
    {
        return $this->has(FieldFlags::ENGINE_MANAGED);
    }

    /** Whether the field is a polymorphic collection's row envelope: the engine-managed `BYTES` field `Envelope`. */
    public function isEnvelope(): bool
    {
        return $this->name === 'Envelope' && $this->isEngineManaged() && $this->type === MqlType::BYTES;
    }
}
