<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Codegen\Internal;

/**
 * A command line the generator refuses before it connects: a missing, unknown or malformed option, with whether the
 * usage text follows its message.
 *
 * @internal
 */
final class Usage extends \RuntimeException
{
    public function __construct(
        string $message,
        public readonly bool $help,
    ) {
        parent::__construct($message);
    }
}
