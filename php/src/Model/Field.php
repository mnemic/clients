<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Model;

use Mnemic\MqlType;

/**
 * The column of a row, or the field of an `OBJECT` value, that a model's constructor parameter holds, and what its
 * values are.
 *
 * Every constructor parameter of a model is a field, with or without this attribute, which only says what the
 * parameter's own type cannot: a name other than the parameter's, which is matched to the column's without regard to
 * case as MQL compares names; an integer or float type narrower than `INT64` or `FLOAT64`; and, for an `ARRAY`, the
 * levels of arrays around its innermost elements and their type. The parameter's type gives the rest: `?T` a field
 * that may be NULL, a backed enum an enum field whose values are its members', a model class or a polymorphic
 * interface an `OBJECT`.
 */
#[\Attribute(\Attribute::TARGET_PARAMETER)]
final readonly class Field
{
    /**
     * @param ?string      $name       the column's or field's name as the catalog spells it; the parameter's own when null
     * @param ?MqlType     $type       the value's MQL type, an `ARRAY`'s innermost elements' or an enum's underlying type
     * @param class-string|null $of     the model, polymorphic interface or backed enum the value, or each innermost element, is
     * @param int          $array      the levels of `ARRAY` around the innermost elements, none for a value that is no array
     * @param bool         $pinned     whether each value is a pinned reference, whose key is of `$type`
     * @param ?int         $dimensions a `VECTOR`'s dimensions, which every value has
     * @param bool         $extension  whether the field is its subtype's own: in a polymorphic collection's row it is read
     *                                 from the envelope, `Row::$extension`, rather than from the row's columns
     */
    public function __construct(
        public ?string $name = null,
        public ?MqlType $type = null,
        public ?string $of = null,
        public int $array = 0,
        public bool $pinned = false,
        public ?int $dimensions = null,
        public bool $extension = false,
    ) {}
}
