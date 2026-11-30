<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

/**
 * The client's release, which `versions.json` holds as the package `php` and the release script writes here.
 */
final class Version
{
    public const string VERSION = '0.1.0';

    private function __construct() {}
}
