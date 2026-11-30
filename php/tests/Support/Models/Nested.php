<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support\Models;

use Mnemic\Bytes;
use Mnemic\Model\Field;
use Mnemic\MqlType;
use Mnemic\Vector;

/**
 * A hand-written model of the kit's projection of `[Kit].[Nested]`: an object, arrays of scalars, of objects and of
 * arrays, and a vector.
 */
final readonly class Nested
{
    /**
     * @param list<int>|null       $scores
     * @param list<string>|null    $tags
     * @param list<Bytes>|null     $blobs
     * @param list<Line>|null      $lines
     * @param list<list<int>>|null $matrix
     */
    public function __construct(
        #[Field('Id', MqlType::INT32)]
        public int $id,
        public ?Address $address,
        #[Field('Scores', MqlType::INT32, array: 1)]
        public ?array $scores,
        #[Field('Tags', MqlType::STRING, array: 1)]
        public ?array $tags,
        #[Field('Blobs', MqlType::BYTES, array: 1)]
        public ?array $blobs,
        #[Field('Lines', of: Line::class, array: 1)]
        public ?array $lines,
        #[Field('Matrix', MqlType::INT32, array: 2)]
        public ?array $matrix,
        #[Field('Embedding', dimensions: 3)]
        public ?Vector $embedding,
    ) {}
}
