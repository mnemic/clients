<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\Connection;
use Mnemic\ConnectionOptions;
use Mnemic\Exception\UserException;
use Mnemic\Exception\ValueException;
use Mnemic\Pool;
use Mnemic\PoolOptions;
use Mnemic\SessionParameter;
use Mnemic\Tests\Support\EngineTestCase;
use PHPUnit\Framework\Attributes\DataProvider;

/**
 * What a connection asks its server for and gives it, session parameters from the URL and the options, and what it makes
 * of the answers.
 */
final class SessionFeaturesTest extends EngineTestCase
{
    public function testSessionParametersComeFromTheUrlAndTheOptionsInTheOrderOfTheirNames(): void
    {
        $options = $this->options(sessionParameters: [
            new SessionParameter('Slow_Query_Threshold', '250ms'),
            new SessionParameter('kit.p', 'x', true),
        ]);
        $connection = Connection::connect($this->engine->url() . '?set.slow_query_threshold=250ms&set.a=1%20%2B+', $options);
        self::assertSame(
            ['a' => ['1 ++', false], 'kit.p' => ['x', true], 'Slow_Query_Threshold' => ['250ms', false]],
            $this->engine->asked[0]['parameters'],
        );
        $connection->close();
    }

    public function testEveryConnectionOfAPoolGivesThePoolsParameters(): void
    {
        $pool = $this->pool(new PoolOptions($this->options(sessionParameters: [new SessionParameter('kit.p', 'x')])));
        $leases = [$pool->acquire(), $pool->acquire()];
        self::assertSame([['kit.p' => ['x', false]], ['kit.p' => ['x', false]]], array_column($this->engine->asked, 'parameters'));
        foreach ($leases as $lease) {
            $lease->release();
        }
        $pool->close();
    }

    /**
     * @return array<string, array{list<SessionParameter>}>
     */
    public static function refusedWithTheUrls(): array
    {
        return [
            'another value' => [[new SessionParameter('SLOW_QUERY_THRESHOLD', '1s')]],
            'the same value as optional' => [[new SessionParameter('slow_query_threshold', '250ms', true)]],
            'more than fits the Connect' => [array_map(static fn(string $name): SessionParameter => new SessionParameter($name, str_repeat('v', 4096)), ['b', 'c', 'd', 'e'])],
        ];
    }

    /**
     * @param list<SessionParameter> $sessionParameters
     */
    #[DataProvider('refusedWithTheUrls')]
    public function testSessionParametersAreRefusedBeforeASocketOpens(array $sessionParameters): void
    {
        $url = 'tcp://app:secret@127.0.0.1:1/shop?set.slow_query_threshold=250ms';
        $options = $this->options(sessionParameters: $sessionParameters);
        foreach ([static fn(): object => Connection::connect($url, $options), static fn(): object => new Pool($url, new PoolOptions($options))] as $open) {
            try {
                $open();
                self::fail('The parameters were taken.');
            } catch (ValueException $error) {
                self::assertStringNotContainsString('250ms', $error->getMessage());
            }
        }
    }

    public function testAnOptionGivenTwiceIsRefused(): void
    {
        $this->expectException(ValueException::class);
        new ConnectionOptions(sessionParameters: [new SessionParameter('a', '1'), new SessionParameter('A', '1')]);
    }

    public function testAConnectThatFitsNoFrameIsRefusedBeforeASocketOpens(): void
    {
        $this->expectException(ValueException::class);
        Connection::connect('tcp://127.0.0.1:1/shop', new ConnectionOptions(user: 'app', password: str_repeat('p', 17_000)));
    }

    public function testASessionStartsWithoutOptionalParametersOnAServerThatPredatesThem(): void
    {
        $this->engine->predatesParameters = true;
        $connection = $this->connect($this->options(sessionParameters: [new SessionParameter('kit.p', 'x', true)]));
        self::assertSame([1, 0], array_map(static fn(array $asked): int => \count($asked['parameters']), $this->engine->asked));
        self::assertSame(1, $connection->execute('INSERT')->affectedCount);
        $connection->close();

        $this->expectException(UserException::class);
        $this->expectExceptionMessage('Refused.');
        $this->connect($this->options(sessionParameters: [new SessionParameter('kit.p', 'x')]));
    }
}
