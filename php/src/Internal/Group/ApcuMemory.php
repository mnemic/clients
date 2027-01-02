<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal\Group;

use Mnemic\ServerMemory;

/**
 * The memory the processes of one PHP server share through the APCu extension.
 *
 * @internal
 */
final readonly class ApcuMemory implements ServerMemory
{
    private const int SECONDS = 3_600;

    /** Whether the extension is there and on for this process, as it is off by default in a script. */
    public static function isOn(): bool
    {
        return \function_exists('apcu_enabled') && apcu_enabled();
    }

    public function recall(string $key): ?string
    {
        $value = apcu_fetch($key);
        return \is_string($value) ? $value : null;
    }

    public function remember(string $key, string $value): void
    {
        apcu_store($key, $value, self::SECONDS);
    }
}
