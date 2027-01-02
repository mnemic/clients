<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Kit;

use Mnemic\CancelHandle;
use Mnemic\ConnectionOptions;
use Mnemic\Exception\CancelledException;
use Mnemic\Exception\ConnectionException;
use Mnemic\Exception\NoServerException;
use Mnemic\Exception\RollbackFailedException;
use Mnemic\Exception\ServerException;
use Mnemic\Exception\TransactionOutcomeUnknownException;
use Mnemic\Exception\ValueException;
use Mnemic\Pool;
use Mnemic\PoolOptions;
use Mnemic\Protocol\RequestOptions;
use Mnemic\Tests\Support\GroupWaiter;
use Mnemic\Tests\Support\Kit;
use Mnemic\Tests\Support\ScriptedGroup;
use Mnemic\Transaction;
use Mnemic\Transport\Waiter;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;
use Revolt\EventLoop;

/**
 * Every scenario of `groups.json`: up to three scripted servers on the loopback, one pool, and what each server received.
 * Each is played on an event loop, where the pool keeps a watch on every server, and without one, where it learns only
 * from its answers and its own checks.
 */
final class GroupsKitTest extends TestCase
{
    /** Without an event loop a client runs one call at a time, keeps no watch and asks no server that another took over from. */
    private const array NEED_LOOP = [
        'an address that leads to another server',
        'a transaction at a server that falls silent as another takes over',
        'a write at a server that falls silent as another takes over',
        'a read at a server that falls silent as another takes over',
        'a Ping that waits already as another server takes over',
    ];

    /** What a step may say, so that one the player does not know fails rather than passes unplayed. */
    private const array MEMBERS = [
        'execute', 'query', 'transaction', 'batch', 'lease', 'transactionOutcome', 'change', 'leads', 'together', 'parameterBytes', 'read',
        'during', 'cancelAfterMs', 'pauseMs', 'leaveAfterRows', 'atLeastMs', 'withinMs', 'then',
    ];

    private ?\Throwable $last = null;

    /**
     * @return iterable<string, array{array<string, mixed>, bool}>
     */
    public static function scenarios(): iterable
    {
        foreach (Kit::list(Kit::load('groups.json')['scenarios']) as $scenario) {
            $scenario = Kit::object($scenario);
            $name = Kit::string($scenario['name']);
            if (\in_array('function', array_merge(...array_map(static fn(mixed $step): array => array_keys(Kit::object($step)), Kit::list($scenario['run']))), true)) {
                // The client offers no function whose statements commit one by one.
                continue;
            }
            yield $name . ', on an event loop' => [$scenario, true];
            if (!\in_array($name, self::NEED_LOOP, true)) {
                yield $name . ', blocking' => [$scenario, false];
            }
        }
    }

    /**
     * @param array<string, mixed> $scenario
     */
    #[DataProvider('scenarios')]
    public function testScenario(array $scenario, bool $loop): void
    {
        ScriptedGroup::play(new ScriptedGroup(Kit::load('groups.json'), $scenario, !$loop), $loop, fn(ScriptedGroup $group, Waiter $waiter) => $this->play($group, $scenario, $waiter));
    }

    /**
     * @param array<string, mixed> $scenario
     */
    private function play(ScriptedGroup $group, array $scenario, Waiter $waiter): void
    {
        $url = preg_replace_callback('/\{([a-z])\}/', static fn(array $match): string => '127.0.0.1:' . $group->servers[$match[1]]->port, Kit::string($scenario['url']));
        $timers = ScriptedGroup::timers(others: $scenario['times'] ?? []);
        $pool = new Pool((string) $url, new PoolOptions(
            new ConnectionOptions(heartbeatInterval: 0.0, cancelGrace: 0.5, waiter: $waiter, selectTimeout: $timers->selectMs / 1000),
            ownWrites: ($scenario['ownWrites'] ?? true) === true,
            settleTimeout: $timers->settleMs / 1000,
            timers: $timers,
        ));
        try {
            foreach (Kit::list($scenario['run']) as $place => $step) {
                $this->step($group, $pool, $waiter, Kit::object($step), \sprintf('step %d', $place + 1));
            }
        } finally {
            $pool->close();
        }
        $then = Kit::object($scenario['then']);
        $received = [];
        $declared = [];
        $expectedOf = Kit::object($then['received'] ?? []);
        foreach (Kit::object($then['atMost'] ?? []) as $who => $most) {
            $of = array_filter($group->order, static fn(array $statement): bool => $statement[0] === $who);
            self::assertLessThanOrEqual($most, \count($of), \sprintf('what %s received', $who));
        }
        foreach (array_keys($expectedOf) as $who) {
            $servers = explode(' or ', $who);
            $of = array_values(array_filter($group->order, static fn(array $statement): bool => \in_array($statement[0], $servers, true)));
            $received[$who] = array_column($of, 1);
            $declared[$who] = array_map(static fn(array $statement): ?array => $statement[2], $of);
        }
        self::assertSame($expectedOf, $received, 'what the servers received');
        if (isset($then['declared'])) {
            $expected = Kit::object($then['declared']);
            self::assertEquals($expected, array_intersect_key($declared, $expected), 'what the reads declared');
        }
        foreach ($group->servers as $server) {
            // One that fell silent sees only now that the client closed its connections.
            $server->frozen = false;
        }
        $until = $waiter->now() + 1.0;
        while ($group->open() > 0 && $waiter->now() < $until) {
            $waiter->wait(null, 0, $waiter->now() + 0.005);
        }
        self::assertSame(0, $group->open(), 'connections open after the pool closed');
    }

    /**
     * @param array<string, mixed> $step
     */
    private function step(ScriptedGroup $group, Pool $pool, Waiter $waiter, array $step, string $where): void
    {
        self::assertSame([], array_diff(array_keys($step), self::MEMBERS), 'what this player does not know');
        $then = Kit::object($step['then'] ?? []);
        if (isset($step['change'])) {
            $group->change(Kit::object($step['change']));
        }
        if (isset($step['during'])) {
            $during = Kit::object($step['during']);
            isset($during['standStillMs'])
                ? $group->standStillAfter(Kit::int($during['afterMs']), Kit::int($during['standStillMs']))
                : $group->changeAfter(Kit::int($during['afterMs']), Kit::object($during['change']));
        }
        foreach (Kit::object($step['leads'] ?? []) as $address => $to) {
            $group->servers[$address]->leadsTo = $group->servers[Kit::string($to)];
        }
        if (isset($step['together'])) {
            $this->together($group, $pool, $waiter, Kit::list($step['together']), $where);
            return;
        }
        $cancel = new CancelHandle();
        $began = $waiter->now();
        if (isset($step['cancelAfterMs'])) {
            $at = $began + Kit::int($step['cancelAfterMs']) / 1000;
            if ($waiter instanceof GroupWaiter) {
                $waiter->onWait = static function () use ($waiter, $at, $cancel): void {
                    if ($waiter->now() >= $at) {
                        $cancel->cancel();
                    }
                };
            } else {
                EventLoop::delay($at - $began, $cancel->cancel(...));
            }
        }
        $read = Kit::object($step['read'] ?? []);
        $options = $read === [] ? null : static fn(): RequestOptions => new RequestOptions(
            reads: isset($read['reads']) ? Kit::string($read['reads']) : null,
            staleness: isset($read['stalenessMs']) ? Kit::int($read['stalenessMs']) / 1000 : null,
            after: isset($read['after']) ? Kit::string($read['after']) : null,
        );
        $rows = 0;
        $runs = 0;
        $error = null;
        $answer = null;
        try {
            if (isset($step['execute'])) {
                $pool->execute(Kit::string($step['execute']), isset($step['parameterBytes']) ? ['Big' => str_repeat('x', Kit::int($step['parameterBytes']))] : [], options: $options === null ? null : $options(), cancel: $cancel);
            } elseif (isset($step['query'])) {
                foreach ($pool->query(Kit::string($step['query']), options: $options === null ? null : $options(), cancel: $cancel) as $_) {
                    if ($rows++ === 0 && isset($step['pauseMs'])) {
                        $waiter->wait(null, 0, $waiter->now() + Kit::int($step['pauseMs']) / 1000);
                    }
                    if ($rows === ($step['leaveAfterRows'] ?? null)) {
                        break;
                    }
                }
            } elseif (isset($step['transaction'])) {
                $pool->runTransaction(static function (Transaction $transaction) use ($step, &$runs): void {
                    $runs++;
                    foreach (Kit::list($step['transaction']) as $statement) {
                        $transaction->execute(Kit::string($statement));
                    }
                }, cancel: $cancel);
            } elseif (isset($step['batch'])) {
                $pool->batch(array_map(Kit::string(...), Kit::list($step['batch'])), cancel: $cancel);
            } elseif (isset($step['lease'])) {
                $lease = $pool->acquire();
                try {
                    foreach (Kit::list($step['lease']) as $statement) {
                        $lease->execute(Kit::string($statement));
                    }
                } finally {
                    $lease->release();
                }
            } elseif (isset($step['transactionOutcome'])) {
                self::assertInstanceOf(TransactionOutcomeUnknownException::class, $this->last, $where);
                $answer = $pool->transactionOutcome($this->last->transactionId, Kit::int(Kit::object($step['transactionOutcome'])['ageMs']) / 1000, 1.0)->state;
            }
        } catch (\Throwable $thrown) {
            $error = $thrown;
        }
        $took = $waiter->now() - $began;
        $this->last = $error;
        if ($waiter instanceof GroupWaiter) {
            $waiter->onWait = null;
        }
        $told = $where . ($error === null ? '' : ': ' . $error::class . ': ' . $error->getMessage());
        if (isset($then['outcome'])) {
            // Any error, where clients report the same end in different ways.
            self::assertSame($then['outcome'], $then['outcome'] === 'failed' && $error !== null ? 'failed' : self::outcome($error), $told);
        }
        if (isset($then['answer'])) {
            self::assertSame($then['answer'], $answer, $told);
        }
        if (isset($then['runs'])) {
            self::assertSame($then['runs'], $runs, $told);
        }
        if (isset($then['rows'])) {
            self::assertSame($then['rows'], $rows, $told);
        }
        if (isset($then['position'])) {
            self::assertSame($then['position'], $pool->position(), $told);
        }
        if (isset($then['writable']) && !$waiter instanceof GroupWaiter) {
            $until = $waiter->now() + 1.0;
            while ($then['writable'] !== self::writable($pool) && $waiter->now() < $until) {
                $waiter->wait(null, 0, $waiter->now() + 0.005);
            }
            self::assertSame($then['writable'], self::writable($pool), $told);
        }
        if (isset($step['atLeastMs'])) {
            self::assertGreaterThanOrEqual(Kit::int($step['atLeastMs']), (int) ceil($took * 1000), $told . ' was over too soon');
        }
        if (isset($step['withinMs'])) {
            self::assertLessThanOrEqual(Kit::int($step['withinMs']), (int) ($took * 1000), $told . ' took too long');
        }
    }

    /** @param list<mixed> $steps */
    private function together(ScriptedGroup $group, Pool $pool, Waiter $waiter, array $steps, string $where): void
    {
        [$ended, $failure] = [0, null];
        foreach ($steps as $step) {
            EventLoop::queue(function () use ($group, $pool, $waiter, $step, $where, &$ended, &$failure): void {
                try {
                    $this->step($group, $pool, $waiter, Kit::object($step), $where);
                } catch (\Throwable $error) {
                    $failure ??= $error;
                }
                $ended++;
            });
        }
        $until = $waiter->now() + 10.0;
        while ($ended < \count($steps) && $waiter->now() < $until) {
            $waiter->wait(null, 0, $waiter->now() + 0.005);
        }
        self::assertCount($ended, $steps, $where);
        if ($failure !== null) {
            throw $failure;
        }
    }

    private static function writable(Pool $pool): ?string
    {
        foreach ($pool->servers() as $server) {
            if ($server->takesWrites) {
                return $server->id;
            }
        }
        return null;
    }

    private static function outcome(?\Throwable $error): string
    {
        return match (true) {
            $error === null => 'success',
            $error instanceof CancelledException => 'cancelled',
            $error instanceof TransactionOutcomeUnknownException => 'unknown',
            $error instanceof NoServerException => $error->errorCode,
            $error instanceof ServerException => $error->errorClass->name . '/' . $error->errorCode,
            // One whose ROLLBACK failed too answers as the attempt's failure does.
            $error instanceof RollbackFailedException && $error->errorClass !== null => $error->errorClass->name . '/' . $error->errorCode,
            $error instanceof ConnectionException => 'connection',
            $error instanceof ValueException => 'refused',
            default => $error::class,
        };
    }
}
