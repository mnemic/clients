<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Codegen;

use Mnemic\Codegen\Internal\Members;

/**
 * One member of an enum: its value as canonical text of the enum's underlying type, which a row carries, and its label.
 */
final readonly class CatalogEnumValue
{
    public const array KEYS = ['Value', 'Description'];

    public function __construct(
        public string $value,
        public string $description,
    ) {}

    /**
     * @param array<array-key, mixed> $entry
     */
    public static function fromArray(array $entry, string $enum, bool $saved): self
    {
        $read = new Members($entry, $enum . ': a member', $saved ? self::KEYS : null);
        return new self($read->string('Value'), $read->string('Description'));
    }

    /** @return array<string, mixed> */
    public function toArray(): array
    {
        return ['Value' => $this->value, 'Description' => $this->description];
    }
}
