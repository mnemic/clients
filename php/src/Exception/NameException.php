<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Exception;

/**
 * A name MQL text cannot hold, or a text that is not one bracketed name; `$rule` names the rule it breaks.
 */
final class NameException extends \InvalidArgumentException implements MnemicException
{
    public function __construct(
        public readonly NameRule $rule,
        string $message,
    ) {
        parent::__construct($message);
    }
}
