<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support;

use Mnemic\Protocol\Row;
use Mnemic\Protocol\Schema\ResultSchema;
use Mnemic\Uuid;
use PHPUnit\Framework\Assert;

/**
 * The replay of the kit's `sessions.json` scenarios through the protocol core, one `ClientProtocol` per connection.
 *
 * Each `send` step issues the command its fields describe and checks the frame the core writes; each `receive` step
 * feeds the core the bytes; each `close` step ends a side. After every such step the outcomes the core's events amount
 * to are compared with the `expect` steps that follow it, in any order, and nothing else may be reached.
 */
final class KitSessions
{
    private function __construct() {}

    /**
     * The scenarios without a raw step, which a client replays, of both kinds.
     *
     * @return array<string, array{array<string, mixed>}>
     */
    public static function replayed(): array
    {
        $cases = [];
        foreach (Kit::entries('sessions.json', 'scenarios') as $scenario) {
            if (!self::hasRawStep($scenario)) {
                $cases[Kit::string($scenario['kind']) . ': ' . Kit::string($scenario['name'])] = [$scenario];
            }
        }
        return $cases;
    }

    /**
     * @param array<string, mixed> $scenario
     */
    public static function hasRawStep(array $scenario): bool
    {
        foreach (Kit::list($scenario['steps']) as $step) {
            if ((Kit::object($step)['raw'] ?? false) === true) {
                return true;
            }
        }
        return false;
    }

    /**
     * Replay one scenario without raw steps through the core, asserting every frame written and every outcome.
     *
     * @param array<string, mixed> $scenario
     */
    public static function replay(array $scenario): void
    {
        $name = Kit::string($scenario['name']);
        /** @var array<int, KitConnection> $connections */
        $connections = [];
        $steps = array_map(Kit::object(...), Kit::list($scenario['steps']));
        $index = 0;
        while ($index < \count($steps)) {
            $step = $steps[$index];
            $number = isset($step['connection']) ? Kit::int($step['connection']) : 1;
            $connection = $connections[$number] ??= new KitConnection();
            $events = [];
            if (isset($step['send'])) {
                $send = Kit::object($step['send']);
                $issued = $connection->send(Kit::object($send['fields']), Kit::int($send['opcode']));
                $written = $connection->core->dataToSend();
                Assert::assertSame($issued ? Kit::string($send['frame']) : '', bin2hex($written), \sprintf('%s, step %d: the frame written', $name, $index));
            } elseif (isset($step['receive'])) {
                $receive = Kit::object($step['receive']);
                $events = $connection->core->receiveData(Kit::bytes($receive['frame'] ?? $receive['bytes']));
            } elseif (isset($step['close'])) {
                if ($step['close'] === 'client') {
                    $connection->closedHere = true;
                    $events = $connection->core->close();
                } else {
                    $events = $connection->core->receiveEof();
                }
            } else {
                Assert::fail(\sprintf('%s, step %d: an expect step without a step before it', $name, $index));
            }
            $reached = $connection->outcomes($events);
            $stepIndex = $index;
            $expected = [];
            $index++;
            while ($index < \count($steps) && isset($steps[$index]['expect'])) {
                $expected[] = Kit::object($steps[$index]['expect']);
                $index++;
            }
            self::compare($name, $stepIndex, $expected, $reached);
        }
    }

    /**
     * Every expected outcome is reached, and nothing else is, in any order.
     *
     * @param list<array<string, mixed>> $expected
     * @param list<array<string, mixed>> $reached
     */
    private static function compare(string $name, int $step, array $expected, array $reached): void
    {
        $remaining = $reached;
        foreach ($expected as $want) {
            $found = null;
            foreach ($remaining as $position => $got) {
                if (self::matches($want, $got)) {
                    $found = $position;
                    break;
                }
            }
            Assert::assertNotNull($found, \sprintf('%s, step %d: %s was not reached; reached %s.', $name, $step, json_encode($want, \JSON_THROW_ON_ERROR), Kit::show($reached)));
            unset($remaining[$found]);
        }
        Assert::assertSame([], array_values($remaining), \sprintf('%s, step %d: reached more than expected.', $name, $step));
    }

    /**
     * @param array<string, mixed> $expected
     * @param array<string, mixed> $actual
     */
    private static function matches(array $expected, array $actual): bool
    {
        if (isset($expected['fault'])) {
            return isset($actual['fault']);
        }
        $keys = array_keys($expected);
        $actualKeys = array_keys($actual);
        sort($keys);
        sort($actualKeys);
        if ($keys !== $actualKeys) {
            return false;
        }
        foreach ($expected as $key => $want) {
            $got = $actual[$key];
            $same = match ($key) {
                'rows' => self::rowsMatch($want, $got),
                'key', 'sourceKey' => self::keyMatches($want, $got),
                'txId' => \is_string($want) && \is_string($got) && Uuid::parse($want)->equals(Uuid::parse($got)),
                default => $want === $got,
            };
            if (!$same) {
                return false;
            }
        }
        return true;
    }

    private static function rowsMatch(mixed $want, mixed $got): bool
    {
        \assert(\is_array($got));
        [$schema, $rows] = $got;
        $wanted = Kit::list($want);
        if (!$schema instanceof ResultSchema || !\is_array($rows) || \count($rows) !== \count($wanted)) {
            return false;
        }
        $expected = KitResults::expectedRows($schema, $wanted);
        foreach ($rows as $position => $row) {
            \assert($row instanceof Row);
            if (!Kit::same($expected[$position], $row->toArray())) {
                return false;
            }
        }
        return true;
    }

    private static function keyMatches(mixed $want, mixed $got): bool
    {
        if ($want === null || $got === null) {
            return $want === null && $got === null;
        }
        $key = Kit::object($want);
        \assert(\is_array($got));
        [$type, $value] = $got;
        return $type === $key['type'] && Kit::same(Kit::value(Kit::string($key['type']), $key['value']), $value);
    }
}
