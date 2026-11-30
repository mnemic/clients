<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Protocol\Schema;

/**
 * A result's columns, with the polymorphic mapping and the read sources when the server sent them.
 */
final readonly class ResultSchema
{
    /**
     * @param list<Field> $fields the top-level columns, in the order the rows lay them out
     */
    public function __construct(
        /** The version of the collection schema the rows were read under; informative only. */
        public int $version,
        public int $collectionFlags,
        public array $fields,
        public ?PolymorphicMapping $polymorphic = null,
        public ?ReadSources $readSources = null,
    ) {}

    /**
     * The top-level column names, in row order.
     *
     * @return list<string>
     */
    public function names(): array
    {
        return array_map(static fn(Field $field): string => $field->name, $this->fields);
    }
}
