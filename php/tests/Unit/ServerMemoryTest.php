<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\ConnectionOptions;
use Mnemic\Exception\NoServerException;
use Mnemic\Internal\Group\ApcuMemory;
use Mnemic\Pool;
use Mnemic\PoolOptions;
use Mnemic\ServerMemory;
use Mnemic\Tests\Support\ArrayMemory;
use Mnemic\Tests\Support\Kit;
use Mnemic\Tests\Support\ScriptedGroup;
use Mnemic\Transport\Waiter;
use PHPUnit\Framework\Attributes\RequiresPhpExtension;
use PHPUnit\Framework\TestCase;

/**
 * What one process leaves for the next: which of the addresses given to ask first, and nothing that could send a call or a
 * password anywhere else.
 */
final class ServerMemoryTest extends TestCase
{
    private const array WRITES = ['tells' => ['epoch' => 7, 'flags' => ['writes', 'reads', 'staleReads', 'outcomes']]];
    private const array READS = ['tells' => ['epoch' => 7, 'flags' => ['reads', 'staleReads'], 'writable' => 'a']];

    public function testTheNextProcessAsksTheServerThatServedTheOneBeforeFirst(): void
    {
        self::play(['c' => ['silent' => true], 'b' => self::READS, 'a' => self::WRITES], false, static function (ScriptedGroup $group, Waiter $waiter): void {
            $address = static fn(string $id): string => '127.0.0.1:' . $group->servers[$id]->port;
            $memory = new ArrayMemory();
            // The first server takes the connection and says nothing, for all the time of the call.
            try {
                self::process($group, $waiter, $memory);
                self::fail('The silent server answered.');
            } catch (NoServerException) {
            }
            self::assertSame([$address('b')], array_values($memory->holds));
            self::process($group, $waiter, $memory);
            self::assertSame([1, 1], [$group->servers['b']->connects, $group->servers['a']->connects]);
            self::assertSame([$address('a')], array_values($memory->holds));
            self::process($group, $waiter, $memory);
            self::assertSame([1, 2], [$group->servers['b']->connects, $group->servers['a']->connects]);
            self::assertSame(2, $memory->writes, 'it holds what it is to hold already');
        });
    }

    public function testItIsOnlyAnOrderSoAServerThatOnlyReadsNowNamesTheOtherOne(): void
    {
        self::play(['b' => self::READS, 'a' => self::WRITES], false, static function (ScriptedGroup $group, Waiter $waiter): void {
            $memory = new ArrayMemory();
            self::process($group, $waiter, $memory);
            $group->change(['a' => ['epoch' => 8, 'flags' => ['reads'], 'writable' => 'b'], 'b' => ['epoch' => 8, 'flags' => ['writes', 'reads']]]);
            self::process($group, $waiter, $memory);
            self::assertSame([['WORK'], ['WORK']], [$group->servers['a']->received, $group->servers['b']->received]);
            self::assertSame(['127.0.0.1:' . $group->servers['b']->port], array_values($memory->holds));
        });
    }

    public function testWhatSomebodyElseWroteThereLeadsNowhereElse(): void
    {
        self::play(['a' => self::WRITES, 'b' => self::READS, 'c' => self::READS], false, static function (ScriptedGroup $group, Waiter $waiter): void {
            $memory = new ArrayMemory();
            self::process($group, $waiter, $memory, ['a', 'b']);
            foreach (['127.0.0.1:' . $group->servers['c']->port, '', "\0", '127.0.0.1'] as $written) {
                $memory->holds = array_map(static fn(string $_): string => $written, $memory->holds);
                self::process($group, $waiter, $memory, ['a', 'b']);
            }
            self::assertSame([5, 0, 0], [$group->servers['a']->connects, $group->servers['b']->connects, $group->servers['c']->connects]);
        });
    }

    public function testItIsAskedForNothingWhereThereIsNothingToOrder(): void
    {
        foreach ([[['a'], false], [['a', 'b'], true]] as [$given, $loop]) {
            self::play(['a' => self::WRITES, 'b' => self::READS], $loop, static function (ScriptedGroup $group, Waiter $waiter) use ($given): void {
                $memory = new ArrayMemory();
                self::process($group, $waiter, $memory, $given);
                self::assertSame([0, 0], [$memory->recalls, $memory->writes]);
            });
        }
    }

    public function testACacheThatFailsFailsNoCall(): void
    {
        self::play(['b' => self::READS, 'a' => self::WRITES], false, static function (ScriptedGroup $group, Waiter $waiter): void {
            $memory = new ArrayMemory();
            $memory->broken = true;
            self::process($group, $waiter, $memory);
            self::process($group, $waiter, false);
            self::process($group, $waiter, true);
            self::assertSame([1, 1], [$memory->recalls, $memory->writes]);
            self::assertSame(['WORK', 'WORK', 'WORK'], $group->servers['a']->received);
        });
    }

    #[RequiresPhpExtension('apcu')]
    public function testApcuHoldsItForTheOtherProcesses(): void
    {
        if (!ApcuMemory::isOn()) {
            self::markTestSkipped('APCu is off for this process: apc.enable_cli turns it on.');
        }
        $memory = new ApcuMemory();
        self::assertNull($memory->recall('mnemic.test'));
        $memory->remember('mnemic.test', 'db1.example.com:5150');
        self::assertSame('db1.example.com:5150', $memory->recall('mnemic.test'));
        apcu_delete('mnemic.test');
        self::play(['b' => self::READS, 'a' => self::WRITES], false, static function (ScriptedGroup $group, Waiter $waiter): void {
            self::process($group, $waiter, true);
            self::process($group, $waiter, true);
            self::assertSame([1, 2], [$group->servers['b']->connects, $group->servers['a']->connects]);
        });
    }

    /**
     * A request that runs one statement and ends.
     *
     * @param list<string> $given
     */
    private static function process(ScriptedGroup $group, Waiter $waiter, ServerMemory|bool $memory, array $given = []): void
    {
        $servers = array_map(static fn(string $id): string => '127.0.0.1:' . $group->servers[$id]->port, $given === [] ? array_keys($group->servers) : $given);
        $pool = new Pool('tcp://app:secret@' . implode(',', $servers) . '/shop', new PoolOptions(
            new ConnectionOptions(heartbeatInterval: 0.0, waiter: $waiter, selectTimeout: 2.0, serverMemory: $memory),
            timers: ScriptedGroup::timers(),
        ));
        $pool->execute('WORK');
        $pool->close();
        if ($memory instanceof ArrayMemory) {
            self::assertSame([], array_filter(array_keys($memory->holds), static fn(string $key): bool => preg_match('/\A[a-z0-9.]{1,40}\z/', $key) !== 1));
        }
    }

    /**
     * @param array<string, array<string, mixed>>  $servers
     * @param \Closure(ScriptedGroup, Waiter): void $body
     */
    private static function play(array $servers, bool $loop, \Closure $body): void
    {
        ScriptedGroup::play(new ScriptedGroup(Kit::load('groups.json'), ['servers' => $servers], !$loop), $loop, $body);
    }
}
