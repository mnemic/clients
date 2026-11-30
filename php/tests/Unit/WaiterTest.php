<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\CancelHandle;
use Mnemic\Exception\InvalidOperationException;
use Mnemic\Transport\RevoltWaiter;
use Mnemic\Transport\SelectWaiter;
use Mnemic\Transport\Waiter;
use PHPUnit\Framework\TestCase;
use Revolt\EventLoop;

/**
 * The two waiters: the select waiter blocks until its stream is ready or its deadline passes and refuses a wait
 * nothing could end; the Revolt waiter suspends its fiber until its stream, its deadline, its handle or a notify of
 * its key ends the wait.
 */
final class WaiterTest extends TestCase
{
    /**
     * @return array{resource, resource}
     */
    private static function pair(): array
    {
        $server = stream_socket_server('tcp://127.0.0.1:0');
        self::assertIsResource($server);
        $client = stream_socket_client('tcp://' . stream_socket_get_name($server, false));
        self::assertIsResource($client);
        $accepted = stream_socket_accept($server);
        self::assertIsResource($accepted);
        fclose($server);
        stream_set_blocking($client, false);
        return [$client, $accepted];
    }

    public function testTheSelectWaiterReturnsWhenItsStreamIsReadyOrItsDeadlinePassed(): void
    {
        [$client, $peer] = self::pair();
        $waiter = new SelectWaiter();
        self::assertFalse($waiter->isConcurrent());
        self::assertNull($waiter->repeat(1.0, static function (): void {}));
        self::assertSame(Waiter::WRITE, $waiter->wait($client, Waiter::WRITE, $waiter->now() + 1.0));
        $started = $waiter->now();
        self::assertSame(0, $waiter->wait($client, Waiter::READ, $started + 0.1));
        self::assertGreaterThanOrEqual(0.09, $waiter->now() - $started);
        fwrite($peer, 'x');
        self::assertSame(Waiter::READ, $waiter->wait($client, Waiter::READ, $waiter->now() + 1.0));
        $cancel = new CancelHandle();
        $cancel->cancel();
        self::assertSame(0, $waiter->wait($client, Waiter::READ, null, $cancel));
        fclose($client);
        fclose($peer);
    }

    public function testTheSelectWaiterSleepsWithoutAStreamAndRefusesAWaitNothingCouldEnd(): void
    {
        $waiter = new SelectWaiter();
        $started = $waiter->now();
        self::assertSame(0, $waiter->wait(null, 0, $started + 0.05));
        self::assertGreaterThanOrEqual(0.045, $waiter->now() - $started);
        $this->expectException(InvalidOperationException::class);
        $waiter->wait(null, 0, null);
    }

    public function testTheRevoltWaiterSuspendsAFiberUntilItsStreamItsHandleOrANotifyEndsTheWait(): void
    {
        [$client, $peer] = self::pair();
        $waiter = new RevoltWaiter();
        self::assertTrue($waiter->isConcurrent());
        $key = new \stdClass();
        $cancel = new CancelHandle();
        $results = [];
        EventLoop::queue(static function () use ($waiter, $client, $key, $cancel, &$results): void {
            $results['read'] = $waiter->wait($client, Waiter::READ, $waiter->now() + 2.0);
            fread($client, 1);
            $results['notified'] = $waiter->wait(null, 0, $waiter->now() + 2.0, null, $key);
            $results['cancelled'] = $waiter->wait($client, Waiter::READ, $waiter->now() + 2.0, $cancel);
            $started = $waiter->now();
            $results['deadline'] = $waiter->wait(null, 0, $started + 0.05);
            $results['slept'] = $waiter->now() - $started >= 0.045;
        });
        EventLoop::queue(static function () use ($waiter, $peer, $key, $cancel): void {
            fwrite($peer, 'x');
            $suspension = EventLoop::getSuspension();
            EventLoop::delay(0.05, static fn() => $suspension->resume());
            $suspension->suspend();
            $waiter->notify($key);
            EventLoop::delay(0.05, static fn() => $suspension->resume());
            $suspension->suspend();
            $cancel->cancel();
        });
        EventLoop::run();
        self::assertSame(['read' => Waiter::READ, 'notified' => 0, 'cancelled' => 0, 'deadline' => 0, 'slept' => true], $results);
        fclose($client);
        fclose($peer);
    }

    /**
     * PHP 8.3 lets no fiber switch while a destructor runs, a generator's cleanup as a loop left early destroys it
     * included: the Revolt waiter's wait there blocks as the select waiter does, for a stream and for a deadline alike,
     * and one only another fiber could end is refused.
     */
    public function testTheRevoltWaiterWaitsInADestructorAndInAGeneratorsCleanup(): void
    {
        [$client, $peer] = self::pair();
        $waiter = new RevoltWaiter();
        $results = [];
        $wait = static function (string $where) use ($waiter, $client, $peer, &$results): void {
            fwrite($peer, 'x');
            $results[$where . ' read'] = $waiter->wait($client, Waiter::READ, $waiter->now() + 2.0);
            fread($client, 1);
            $started = $waiter->now();
            $results[$where . ' deadline'] = $waiter->wait(null, 0, $started + 0.05);
            $results[$where . ' slept'] = $waiter->now() - $started >= 0.045;
        };
        $destructed = new class ($wait) {
            public function __construct(private readonly \Closure $wait) {}

            public function __destruct()
            {
                ($this->wait)('destructor');
            }
        };
        $generator = static function () use ($wait): \Generator {
            try {
                yield 1;
                yield 2;
            } finally {
                $wait('generator');
            }
        };
        EventLoop::queue(static function () use (&$destructed, $generator, &$results): void {
            $destructed = null;
            foreach ($generator() as $value) {
                $results['first'] = $value;
                break;
            }
        });
        EventLoop::run();
        self::assertSame([
            'destructor read' => Waiter::READ,
            'destructor deadline' => 0,
            'destructor slept' => true,
            'first' => 1,
            'generator read' => Waiter::READ,
            'generator deadline' => 0,
            'generator slept' => true,
        ], $results);
        fclose($client);
        fclose($peer);
    }
}
