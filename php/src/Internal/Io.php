<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal;

/**
 * Runs a stream function with its warnings and notices caught, so a failure of the socket becomes the client's own
 * exception, carrying the platform's message, rather than a PHP warning.
 *
 * @internal
 */
final class Io
{
    private function __construct() {}

    /**
     * @template T
     *
     * @param \Closure(): T $call
     *
     * @return array{T, ?string} what the call returned, and the last message it raised
     */
    public static function call(\Closure $call): array
    {
        $message = null;
        set_error_handler(static function (int $level, string $text) use (&$message): bool {
            $message = preg_replace('/\A\w+\(\): /', '', $text) ?? $text;
            return true;
        });
        try {
            $result = $call();
        } finally {
            restore_error_handler();
        }
        return [$result, $message];
    }
}
