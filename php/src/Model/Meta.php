<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Model;

use Mnemic\Bytes;
use Mnemic\DateTime;
use Mnemic\MqlType;

/**
 * The engine-managed `Meta` column of a stored collection's row: the metadata of the row's version.
 */
final readonly class Meta
{
    public function __construct(
        /** The start of the version's validity; NULL on a collection that is not temporal. */
        #[Field('ValidFrom', MqlType::DATETIME)]
        public ?DateTime $validFrom,
        /** The end of the version's validity; NULL for the current version. */
        #[Field('ValidTo', MqlType::DATETIME)]
        public ?DateTime $validTo,
        /** The document's revision. */
        #[Field('Revision', MqlType::INT64)]
        public int $revision,
        /** The version's attribution, or NULL without one. */
        #[Field('CreatedBy', MqlType::BYTES)]
        public ?Bytes $createdBy,
        /** Whether the version is sealed. */
        #[Field('Sealed', MqlType::BOOL)]
        public bool $sealed,
        /** When the version was authored. */
        #[Field('CreatedAt', MqlType::DATETIME)]
        public DateTime $createdAt,
        /** The schema version the version was written under. */
        #[Field('SchemaVersion', MqlType::INT32)]
        public int $schemaVersion,
    ) {}
}
