<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Exception;

/**
 * A row or an `OBJECT` value of another shape than the model it is decoded into: a column or field missing or extra,
 * a value of another type, NULL where the field is not nullable or in an array's element, an enum value no member
 * names, or a discriminator that names no subtype of the model. `$path` says where, such as `KitOrders.Lines[0].Qty`.
 */
final class ShapeException extends \UnexpectedValueException implements MnemicException
{
    public function __construct(
        public readonly string $path,
        string $problem,
    ) {
        parent::__construct($path . ' ' . $problem);
    }
}
