<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Exception;

/**
 * A connection URL the grammar refuses, before any connection opens; `$rule` names the rule it breaks.
 */
final class UrlException extends \InvalidArgumentException implements MnemicException
{
    public function __construct(
        public readonly UrlRule $rule,
        string $message,
    ) {
        parent::__construct($message);
    }
}
