<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal;

use Mnemic\Connection;
use Mnemic\Exception\MnemicException;

/**
 * An acquire waiting for a pool's connection: what it was handed, a connection, room to open one, or the pool's end.
 *
 * @internal
 */
final class PoolWait
{
    public bool $handed = false;
    public ?Connection $connection = null;
    public ?MnemicException $error = null;
}
