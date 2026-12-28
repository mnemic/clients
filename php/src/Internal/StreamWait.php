<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Internal;

use Mnemic\CancelHandle;
use Mnemic\Transport\Waiter;

/**
 * What the opening of a connection waits for before it goes on: any of some streams, or a time on the waiter's clock.
 *
 * An opening is a generator of these, so that one can run by itself and several beside each other, over one wait for all of
 * them. It looks at its streams itself each time it goes on, so one woken for nothing only waits again.
 *
 * @internal
 */
final readonly class StreamWait
{
    /** How long one wait lasts where a waiter takes one stream and there are several, so each is looked at this often. */
    public const float SLICE = 0.02;

    /**
     * @param non-empty-list<resource> $streams
     * @param int                      $events  of `Waiter`, for each of them
     */
    public function __construct(
        public array $streams,
        public int $events,
        public float $until,
    ) {}

    /**
     * Run one opening to its end.
     *
     * @template T
     *
     * @param \Generator<int, self, void, T> $steps
     *
     * @return T
     */
    public static function run(\Generator $steps, Waiter $waiter, ?CancelHandle $cancel): mixed
    {
        while ($steps->valid()) {
            $wait = $steps->current();
            $several = \count($wait->streams) > 1;
            try {
                $waiter->wait($wait->streams[\count($wait->streams) - 1], $wait->events, $several ? min($wait->until, $waiter->now() + self::SLICE) : $wait->until, $cancel);
            } catch (\Throwable $error) {
                // The opening closes what it opened, and ends with the same error.
                $steps->throw($error);
                throw $error;
            }
            $steps->next();
        }
        return $steps->getReturn();
    }

    /**
     * Wait for the streams of several at once, for `$seconds` at most.
     *
     * @param array<int, self> $waits
     *
     * @return ?list<int> the keys of those with a stream that is ready, or null when a signal ended the wait
     */
    public static function select(array $waits, float $seconds): ?array
    {
        $read = $write = $except = $of = [];
        foreach ($waits as $key => $wait) {
            foreach ($wait->streams as $stream) {
                if (!\is_resource($stream)) {
                    // It was closed meanwhile, which its opening finds out.
                    return [$key];
                }
                $of[(int) $stream] = $key;
                if (($wait->events & Waiter::READ) !== 0) {
                    $read[] = $stream;
                }
                if (($wait->events & Waiter::WRITE) !== 0) {
                    $write[] = $stream;
                    if (\PHP_OS_FAMILY === 'Windows') {
                        // Windows reports a connection attempt that failed among the exceptions, never as writable.
                        $except[] = $stream;
                    }
                }
            }
        }
        $whole = (int) floor(max(0.0, $seconds));
        $rest = (int) ((max(0.0, $seconds) - $whole) * 1e6);
        [$ready] = Io::call(static function () use (&$read, &$write, &$except, $whole, $rest): int|false {
            return stream_select($read, $write, $except, $whole, $rest);
        });
        if ($ready === false) {
            return null;
        }
        $keys = [];
        foreach ($ready === 0 ? [] : [...$read, ...$write, ...$except] as $stream) {
            $keys[$of[(int) $stream]] = true;
        }
        return array_keys($keys);
    }
}
