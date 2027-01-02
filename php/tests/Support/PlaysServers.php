<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support;

use Mnemic\ConnectionOptions;
use Mnemic\Internal\Group\Timers;
use Mnemic\PoolOptions;
use Mnemic\ServerInfo;
use Mnemic\TlsOptions;
use Mnemic\Transport\Waiter;
use Revolt\EventLoop;

/** Plays a test against scripted servers of one group, on an event loop or blocking. */
trait PlaysServers
{
    private const array WRITES = ['epoch' => 7, 'flags' => ['writes', 'reads', 'staleReads', 'outcomes']];
    private const array READS = ['epoch' => 7, 'flags' => ['reads', 'staleReads'], 'writable' => 'a'];
    private const array NOBODY = ['epoch' => 7, 'flags' => ['reads']];

    /** @return array<string, array{bool}> */
    public static function waiters(): array
    {
        return ['on an event loop' => [true], 'blocking' => [false]];
    }

    /**
     * @param array<string, array<string, mixed>>        $servers
     * @param \Closure(ScriptedGroup, Waiter): void $body
     */
    private static function play(array $servers, bool $loop, \Closure $body): void
    {
        ScriptedGroup::play(new ScriptedGroup(Kit::load('groups.json'), ['servers' => $servers], !$loop), $loop, $body);
    }

    private static function url(ScriptedGroup $group, string ...$given): string
    {
        return 'tcp://app:kit-hush@' . implode(',', array_map(static fn(string $id): string => '127.0.0.1:' . $group->servers[$id]->port, $given)) . '/shop';
    }

    private static function options(Waiter $waiter, float $selectTimeout = 2.0, ?TlsOptions $tls = null, float $cancelGrace = ConnectionOptions::DEFAULT_CANCEL_GRACE): ConnectionOptions
    {
        return new ConnectionOptions(tls: $tls, heartbeatInterval: 0.0, waiter: $waiter, cancelGrace: $cancelGrace, selectTimeout: $selectTimeout);
    }

    /** @param ?\Closure(list<ServerInfo>): void $onServersChanged */
    private static function poolOptions(Waiter $waiter, int $maxConnections = 16, float $acquireTimeout = 5.0, float $selectTimeout = 2.0, ?TlsOptions $tls = null, ?\Closure $onServersChanged = null, float $cancelGrace = ConnectionOptions::DEFAULT_CANCEL_GRACE, float $closeTimeout = 30.0, float $settleTimeout = 1.0, ?Timers $timers = null): PoolOptions
    {
        return new PoolOptions(
            self::options($waiter, $selectTimeout, $tls, $cancelGrace),
            maxConnections: $maxConnections,
            acquireTimeout: $acquireTimeout,
            closeTimeout: $closeTimeout,
            settleTimeout: $settleTimeout,
            onServersChanged: $onServersChanged,
            timers: $timers ?? ScriptedGroup::timers(),
        );
    }

    private static function failureOrNull(\Closure $call): ?\Throwable
    {
        try {
            $call();
            return null;
        } catch (\Throwable $error) {
            return $error;
        }
    }

    private static function failure(\Closure $call): \Throwable
    {
        try {
            $call();
        } catch (\Throwable $error) {
            return $error;
        }
        self::fail('The call succeeded.');
    }

    private static function settle(Waiter $waiter): void
    {
        $waiter->wait(null, 0, $waiter->now() + 0.05);
    }

    /** @param \Closure(): bool $holds */
    private static function until(Waiter $waiter, \Closure $holds, string $what): void
    {
        $until = $waiter->now() + 2.0;
        while (!$holds()) {
            self::assertLessThan($until, $waiter->now(), $what);
            $waiter->wait(null, 0, $waiter->now() + 0.005);
        }
    }

    private static function later(Waiter $waiter, float $seconds, \Closure $task): void
    {
        if ($waiter instanceof GroupWaiter) {
            $at = $waiter->now() + $seconds;
            $waiter->onWait = static function () use ($waiter, $at, $task): void {
                if ($waiter->now() >= $at) {
                    $task();
                }
            };
            return;
        }
        EventLoop::delay($seconds, $task);
    }
}
