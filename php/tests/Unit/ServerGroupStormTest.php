<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\ConnectionOptions;
use Mnemic\Exception\MnemicException;
use Mnemic\Exception\TransactionOutcomeUnknownException;
use Mnemic\Pool;
use Mnemic\PoolOptions;
use Mnemic\Protocol\RequestOptions;
use Mnemic\Tests\Support\GroupStorm;
use Mnemic\Tests\Support\ScriptedGroup;
use Mnemic\Transaction;
use Mnemic\Transport\Waiter;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;

/**
 * A pool amid servers that fail at random: no write takes effect twice, one that succeeded took effect once, one that
 * failed for certain did not, and once the servers rest every call succeeds and nothing stays open. A failure names its
 * seed; `MNEMIC_STORMS` plays that many seeds instead of the few of each run, from `MNEMIC_STORM_SEED` on.
 */
final class ServerGroupStormTest extends TestCase
{
    /** @return iterable<string, array{int, bool}> */
    public static function storms(): iterable
    {
        $given = getenv();
        $first = (int) ($given['MNEMIC_STORM_SEED'] ?? 1);
        $count = (int) ($given['MNEMIC_STORMS'] ?? 3);
        for ($seed = $first; $seed < $first + $count; $seed++) {
            yield \sprintf('seed %d, on an event loop', $seed) => [$seed, true];
            yield \sprintf('seed %d, blocking', $seed) => [$seed, false];
        }
    }

    #[DataProvider('storms')]
    public function testWhatTheClientSaysOfAWriteIsTrue(int $seed, bool $loop): void
    {
        $storm = new GroupStorm($seed);
        ScriptedGroup::play($storm->group, $loop, static function (ScriptedGroup $group, Waiter $waiter) use ($storm): void {
            $url = 'tcp://app:secret@' . implode(',', array_map(static fn(string $id): string => '127.0.0.1:' . $group->servers[$id]->port, ['a', 'b'])) . '/shop';
            $pool = new Pool($url, new PoolOptions(
                new ConnectionOptions(heartbeatInterval: 0.0, waiter: $waiter, selectTimeout: 1.0),
                settleTimeout: 1.0,
                timers: ScriptedGroup::timers(),
            ));
            $succeeded = 0;
            for ($number = 1; $number <= 150; $number++) {
                $error = self::call($pool, $kind = $storm->draw(0, 6), $number, $isWrite);
                self::assertSame([], $storm->wrong);
                $told = \sprintf('write %d: %s', $number, $error === null ? 'success' : $error::class . ': ' . $error->getMessage());
                if ($error !== null) {
                    self::assertInstanceOf(MnemicException::class, $error, $told);
                }
                // Of a batch that failed after a COMMIT of its own, what stands before that may be saved.
                if ($isWrite && !$error instanceof TransactionOutcomeUnknownException && ($kind !== 6 || $error === null)) {
                    self::assertSame($error === null ? 1 : 0, $storm->applied[$number] ?? 0, $told);
                }
                $succeeded += $error === null ? 1 : 0;
            }
            self::assertGreaterThan(75, $succeeded, 'calls that succeeded');
            self::assertGreaterThan(0, $storm->takeovers);
            $storm->calm();
            for ($number = 1000; $number < 1010; $number++) {
                self::assertNull(self::call($pool, $number % 6, $number, $isWrite));
            }
            $pool->close();
            $waiter->wait(null, 0, $waiter->now() + 0.05);
            self::assertSame(0, $group->open());
        });
    }

    /** @param-out bool $isWrite */
    private static function call(Pool $pool, int $kind, int $number, ?bool &$isWrite): ?\Throwable
    {
        $work = 'WORK ' . $number;
        $isWrite = $kind !== 5;
        try {
            match ($kind) {
                0, 1, 2 => $pool->execute($work),
                3 => $pool->runTransaction(static fn(Transaction $transaction) => $transaction->execute($work)),
                4 => $pool->batch(['INSERT ' . $number]),
                6 => $pool->batch(['INSERT ' . $number, 'COMMIT', 'ROWS']),
                default => $pool->query('ROWS', options: new RequestOptions(reads: $number % 2 === 0 ? 'nearest' : 'prefer-read-only', staleness: $number % 3 === 0 ? 5.0 : null))->toList(),
            };
        } catch (\Throwable $error) {
            return $error;
        }
        return null;
    }
}
